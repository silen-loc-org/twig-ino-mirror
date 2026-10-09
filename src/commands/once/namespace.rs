use std::{collections::HashMap, sync::Arc};

use super::{
    docker::{ContainerRecord, DockerEngine},
    error::OnceError,
    model::{AppSettings, Keys, ONCE_LABEL, ProxySettings, SERVER_LABEL},
};

const DEFAULT_NAMESPACE: &str = "once";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub container_id: String,
    pub settings: AppSettings,
    pub running: bool,
    pub created: i64,
    pub is_server: bool,
}

impl Application {
    pub fn url(&self, proxy: Option<&ProxySettings>) -> String {
        self.settings.url(proxy).unwrap_or_default()
    }
}

pub struct Namespace {
    pub name: String,
    pub applications: Vec<Application>,
    pub proxy_settings: Option<ProxySettings>,
    pub engine: Arc<DockerEngine>,
}

impl Namespace {
    pub async fn restore(engine: Arc<DockerEngine>, name: String) -> Result<Self, OnceError> {
        let name = if name.is_empty() {
            DEFAULT_NAMESPACE.to_owned()
        } else {
            name
        };
        if !valid_namespace(&name) {
            return Err(OnceError::InvalidNamespace(name));
        }

        let containers = engine.list_containers().await?;
        let (mut applications, proxy_settings) = restore_records(&name, containers)?;
        for app in &mut applications {
            if app.settings.keys == Keys::default() {
                let volume_name = format!("{}-app-{}", name, app.settings.name);
                if let Ok(Some(label)) = engine.volume_label(&volume_name, ONCE_LABEL).await {
                    restore_legacy_keys(&mut app.settings, &label);
                }
            }
        }

        Ok(Self {
            name,
            applications,
            proxy_settings,
            engine,
        })
    }

    pub async fn setup(&mut self) -> Result<(), OnceError> {
        self.engine.ensure_network(&self.name).await?;
        super::proxy::boot(self).await
    }

    pub async fn refresh(&mut self) -> Result<(), OnceError> {
        let containers = self.engine.list_containers().await?;
        let (applications, proxy_settings) = restore_records(&self.name, containers)?;
        self.applications = applications;
        self.proxy_settings = proxy_settings;
        Ok(())
    }
}

fn restore_legacy_keys(settings: &mut AppSettings, label: &str) {
    if settings.keys == Keys::default()
        && let Ok(keys) = serde_json::from_str::<Keys>(label)
    {
        settings.keys = keys;
    }
}

fn restore_records(
    name: &str,
    containers: Vec<ContainerRecord>,
) -> Result<(Vec<Application>, Option<ProxySettings>), OnceError> {
    let proxy_name = format!("{name}-proxy");
    let app_prefix = format!("{name}-app-");
    let mut proxy_settings = None;
    let mut apps_by_name: HashMap<String, Application> = HashMap::new();

    for container in containers {
        for raw_name in &container.names {
            let container_name = raw_name.trim_start_matches('/');
            if container_name == proxy_name {
                if let Some(label) = container.labels.get(ONCE_LABEL).filter(|s| !s.is_empty()) {
                    proxy_settings = Some(serde_json::from_str(label)?);
                }
                break;
            }

            if !container_name.starts_with(&app_prefix) {
                continue;
            }
            let Some(label) = container.labels.get(ONCE_LABEL).filter(|s| !s.is_empty()) else {
                break;
            };
            let settings: AppSettings = serde_json::from_str(label)?;
            let app = Application {
                container_id: container.id.clone(),
                settings: settings.clone(),
                running: container.state == "running",
                created: container.created,
                is_server: container
                    .labels
                    .get(SERVER_LABEL)
                    .is_some_and(|value| value == "true"),
            };

            match apps_by_name.get(&settings.name) {
                Some(existing) if existing.created >= app.created => {}
                _ => {
                    apps_by_name.insert(settings.name, app);
                }
            }
            break;
        }
    }

    let mut applications = apps_by_name.into_values().collect::<Vec<_>>();
    applications.sort_by(|a, b| a.settings.host.cmp(&b.settings.host));

    Ok((applications, proxy_settings))
}

fn valid_namespace(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z' | '0'..='9'))
        && chars.all(|character| matches!(character, 'a'..='z' | '0'..='9' | '-'))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Application, restore_legacy_keys, restore_records, valid_namespace};
    use crate::commands::once::docker::ContainerRecord;
    use crate::commands::once::model::{AppSettings, Keys, ProxySettings};

    #[test]
    fn validates_once_namespace_names() {
        assert!(valid_namespace("once"));
        assert!(valid_namespace("my-app-2"));
        assert!(!valid_namespace("-bad"));
        assert!(!valid_namespace("Bad"));
        assert!(!valid_namespace("bad_name"));
    }

    #[test]
    fn application_url_matches_proxy_ports_and_local_tls_rules() {
        let app = Application {
            container_id: "id".into(),
            settings: AppSettings {
                host: "books.example.com".into(),
                ..Default::default()
            },
            running: true,
            created: 1,
            is_server: false,
        };
        let proxy = ProxySettings {
            http_port: 8080,
            https_port: 8443,
            metrics_port: 1318,
        };
        assert_eq!(app.url(Some(&proxy)), "https://books.example.com:8443");
    }

    #[test]
    fn does_not_enable_tls_for_local_hosts() {
        let app = Application {
            container_id: "id".into(),
            settings: AppSettings {
                host: "app.localhost".into(),
                ..Default::default()
            },
            running: true,
            created: 1,
            is_server: false,
        };
        assert_eq!(app.url(None), "http://app.localhost");
    }

    #[test]
    fn discovers_once_apps_deduplicates_old_containers_and_restores_proxy_settings() {
        let app_json =
            include_str!("../../../tests/fixtures/once-v0.3.4/application-settings.json");
        let proxy_json = include_str!("../../../tests/fixtures/once-v0.3.4/proxy-settings.json");
        let records = vec![
            ContainerRecord {
                id: "old-container".into(),
                names: vec!["/once-app-writer-old".into()],
                state: "exited".into(),
                created: 10,
                labels: HashMap::from([("once".into(), app_json.into())]),
            },
            ContainerRecord {
                id: "new-container".into(),
                names: vec!["/once-app-writer-new".into()],
                state: "running".into(),
                created: 20,
                labels: HashMap::from([("once".into(), app_json.into())]),
            },
            ContainerRecord {
                id: "proxy".into(),
                names: vec!["/once-proxy".into()],
                state: "running".into(),
                created: 5,
                labels: HashMap::from([("once".into(), proxy_json.into())]),
            },
            ContainerRecord {
                id: "foreign".into(),
                names: vec!["/other-app-writer-foreign".into()],
                state: "running".into(),
                created: 30,
                labels: HashMap::new(),
            },
        ];

        let (apps, proxy) = restore_records("once", records).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].container_id, "new-container");
        assert!(apps[0].running);
        assert_eq!(apps[0].settings.name, "writer");
        assert_eq!(proxy.unwrap().https_port, 443);
    }

    #[test]
    fn discovers_apps_with_null_once_settings_fields() {
        let (apps, _) = restore_records(
            "once",
            vec![ContainerRecord {
                id: "container".into(),
                names: vec!["/once-app-writer".into()],
                state: "running".into(),
                created: 1,
                labels: HashMap::from([(
                    "once".into(),
                    r#"{"name":"writer","host":"books.example.test","env":null,"smtp":null,"resources":null,"backup":null,"keys":null,"registry":null}"#.into(),
                )]),
            }],
        )
        .unwrap();

        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].settings.name, "writer");
        assert!(apps[0].settings.env_vars.is_empty());
        assert_eq!(apps[0].settings.host, "books.example.test");
    }

    #[test]
    fn restores_the_internal_server_marker_without_putting_it_in_app_settings() {
        let settings = serde_json::json!({
            "name": "ino-server",
            "image": "silenloc/ino:0.5.0",
            "host": "ino.example.test",
            "env": {"PORT": "80"}
        });
        let (apps, _) = restore_records(
            "once",
            vec![ContainerRecord {
                id: "server-container".into(),
                names: vec!["/once-app-ino-server-123456".into()],
                state: "running".into(),
                created: 1,
                labels: HashMap::from([
                    ("once".into(), settings.to_string()),
                    ("ino.server".into(), "true".into()),
                ]),
            }],
        )
        .unwrap();

        assert_eq!(apps.len(), 1);
        assert!(apps[0].is_server);
        assert_eq!(
            apps[0].settings.env_vars.get("PORT").map(String::as_str),
            Some("80")
        );
        let persisted_settings = serde_json::to_string(&apps[0].settings).unwrap();
        assert!(!persisted_settings.contains("INO_API_KEY"));
    }

    #[test]
    fn restores_legacy_keys_from_volume_label_only_when_app_label_is_empty() {
        let mut settings = AppSettings::default();
        restore_legacy_keys(
            &mut settings,
            r#"{"secretKeyBase":"legacy","vapidPublicKey":"pub","vapidPrivateKey":"priv"}"#,
        );
        assert_eq!(settings.keys.secret_key_base, "legacy");

        settings.keys = Keys {
            secret_key_base: "current".into(),
            ..Default::default()
        };
        restore_legacy_keys(&mut settings, r#"{"secretKeyBase":"legacy"}"#);
        assert_eq!(settings.keys.secret_key_base, "current");
    }
}
