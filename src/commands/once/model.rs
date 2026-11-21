use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub const ONCE_LABEL: &str = "once";
pub const SERVER_LABEL: &str = "ino.server";
pub const SERVER_APP_NAME: &str = "ino-server";

/// Variables Once derives from app settings. The environment API never sets them.
const ONCE_MANAGED_ENV: &[&str] = &[
    "SECRET_KEY_BASE",
    "VAPID_PUBLIC_KEY",
    "VAPID_PRIVATE_KEY",
    "DISABLE_SSL",
    "NUM_CPUS",
    "BASE_URL",
    "SMTP_ADDRESS",
    "SMTP_PORT",
    "SMTP_USERNAME",
    "SMTP_PASSWORD",
    "MAILER_FROM_ADDRESS",
];

/// Variables the Ino server keeps for its own runtime, reserved on the server app only.
const SERVER_MANAGED_ENV: &[&str] = &["PORT"];

pub fn is_reserved_env(name: &str, is_server: bool) -> bool {
    ONCE_MANAGED_ENV.contains(&name) || (is_server && SERVER_MANAGED_ENV.contains(&name))
}

pub fn reserved_env_names(is_server: bool) -> Vec<&'static str> {
    let mut names = ONCE_MANAGED_ENV.to_vec();
    if is_server {
        names.extend_from_slice(SERVER_MANAGED_ENV);
    }
    names
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSummary {
    pub name: String,
    pub host: String,
    pub image: String,
    pub running: bool,
    pub url: Option<String>,
    pub is_server: bool,
}

/// Non-secret settings of one app. Passwords and Once keys are never included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppDetail {
    #[serde(flatten)]
    pub summary: AppSummary,
    #[serde(rename = "disableTLS")]
    pub disable_tls: bool,
    pub auto_update: bool,
    pub resources: ContainerResources,
    pub backup: BackupSettings,
    pub smtp: SmtpSummary,
    pub registry: RegistrySummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtpSummary {
    pub server: String,
    pub port: String,
    pub username: String,
    pub from: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySummary {
    pub host: String,
    pub username: String,
}

/// The user-owned environment of one app and the names Ino reserves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppEnvironment {
    pub env: BTreeMap<String, String>,
    pub reserved: Vec<&'static str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub host: String,
    #[serde(default, rename = "disableTLS")]
    pub disable_tls: bool,
    #[serde(default, rename = "env", deserialize_with = "null_default")]
    pub env_vars: HashMap<String, String>,
    #[serde(default, deserialize_with = "null_default")]
    pub smtp: SmtpSettings,
    #[serde(default, deserialize_with = "null_default")]
    pub resources: ContainerResources,
    #[serde(default, rename = "autoUpdate")]
    pub auto_update: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub backup: BackupSettings,
    #[serde(default, deserialize_with = "null_default")]
    pub keys: Keys,
    #[serde(default, deserialize_with = "null_default")]
    pub registry: RegistrySettings,
}

impl AppSettings {
    pub fn tls_enabled(&self) -> bool {
        !self.host.is_empty()
            && !self.disable_tls
            && self.host != "localhost"
            && !self.host.ends_with(".localhost")
    }

    pub fn url(&self, proxy: Option<&ProxySettings>) -> Option<String> {
        if self.host.is_empty() {
            return None;
        }
        let tls = self.tls_enabled();
        let scheme = if tls { "https" } else { "http" };
        let default_port = if tls { 443 } else { 80 };
        let configured_port = proxy.map_or(default_port, |settings| {
            if tls {
                settings.https_port
            } else {
                settings.http_port
            }
        });
        let mut url = format!("{scheme}://{}", self.host);
        if configured_port != 0 && configured_port != default_port {
            url = format!("{url}:{configured_port}");
        }
        Some(url)
    }

    pub fn build_env(&self, proxy: Option<&ProxySettings>) -> Vec<String> {
        let mut env = vec![
            format!("SECRET_KEY_BASE={}", self.keys.secret_key_base),
            format!("VAPID_PUBLIC_KEY={}", self.keys.vapid_public_key),
            format!("VAPID_PRIVATE_KEY={}", self.keys.vapid_private_key),
        ];
        if !self.tls_enabled() {
            env.push("DISABLE_SSL=true".to_owned());
        }
        if self.resources.cpus > 0 {
            env.push(format!("NUM_CPUS={}", self.resources.cpus));
        }
        if let Some(url) = self.url(proxy) {
            env.push(format!("BASE_URL={url}"));
        }
        if !self.smtp.server.is_empty() {
            env.extend([
                format!("SMTP_ADDRESS={}", self.smtp.server),
                format!("SMTP_PORT={}", self.smtp.port),
                format!("SMTP_USERNAME={}", self.smtp.username),
                format!("SMTP_PASSWORD={}", self.smtp.password),
                format!("MAILER_FROM_ADDRESS={}", self.smtp.from),
            ]);
        }
        env.extend(
            self.env_vars
                .iter()
                .map(|(key, value)| format!("{key}={value}")),
        );
        env
    }

    /// The user-owned variables, leaving out names reserved for this kind of app.
    pub fn custom_env(&self, is_server: bool) -> BTreeMap<String, String> {
        self.env_vars
            .iter()
            .filter(|(key, _)| !is_reserved_env(key, is_server))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Replaces the user-owned variables. Reserved entries are kept as they are.
    pub fn replace_custom_env(&mut self, env: &BTreeMap<String, String>, is_server: bool) {
        self.env_vars
            .retain(|key, _| is_reserved_env(key, is_server));
        self.env_vars.extend(env.clone());
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtpSettings {
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub port: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub from: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerResources {
    #[serde(default)]
    pub cpus: u32,
    #[serde(default, rename = "memoryMB")]
    pub memory_mb: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSettings {
    #[serde(default)]
    pub path: String,
    #[serde(default, rename = "autoBackup")]
    pub auto_backup: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Keys {
    #[serde(default)]
    pub secret_key_base: String,
    #[serde(default)]
    pub vapid_public_key: String,
    #[serde(default)]
    pub vapid_private_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySettings {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
// The field names mirror the persisted `httpPort`, `httpsPort` and `metricsPort` keys.
#[allow(clippy::struct_field_names)]
pub struct ProxySettings {
    #[serde(default)]
    pub http_port: u16,
    #[serde(default)]
    pub https_port: u16,
    #[serde(default)]
    pub metrics_port: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnceState {
    #[serde(default)]
    pub apps: HashMap<String, AppState>,
    #[serde(default)]
    pub last_self_update: OperationResult,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    #[serde(default)]
    pub last_backup: OperationResult,
    #[serde(default)]
    pub last_update: OperationResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationResult {
    #[serde(default = "zero_timestamp")]
    pub at: String,
    #[serde(default)]
    pub error: String,
}

impl Default for OperationResult {
    fn default() -> Self {
        Self {
            at: zero_timestamp(),
            error: String::new(),
        }
    }
}

fn zero_timestamp() -> String {
    "0001-01-01T00:00:00Z".to_owned()
}

impl OnceState {
    pub fn self_update_due(&self) -> bool {
        result_due(&self.last_self_update)
    }

    pub fn record_self_update(&mut self, error: Option<&str>) {
        self.last_self_update = OperationResult::now(error);
    }

    pub fn record_backup(&mut self, app_name: &str, error: Option<&str>) {
        self.apps
            .entry(app_name.to_owned())
            .or_default()
            .last_backup = OperationResult::now(error);
    }

    pub fn record_update(&mut self, app_name: &str, error: Option<&str>) {
        self.apps
            .entry(app_name.to_owned())
            .or_default()
            .last_update = OperationResult::now(error);
    }

    pub fn backup_due(&self, app_name: &str) -> bool {
        self.operation_due(app_name, |state| &state.last_backup)
    }

    pub fn update_due(&self, app_name: &str) -> bool {
        self.operation_due(app_name, |state| &state.last_update)
    }

    fn operation_due<'a>(
        &'a self,
        app_name: &str,
        get: impl FnOnce(&'a AppState) -> &'a OperationResult,
    ) -> bool {
        let Some(state) = self.apps.get(app_name) else {
            return true;
        };
        result_due(get(state))
    }
}

fn result_due(result: &OperationResult) -> bool {
    if !result.error.is_empty() {
        return true;
    }
    time::OffsetDateTime::parse(&result.at, &time::format_description::well_known::Rfc3339)
        .map_or(true, |at| {
            time::OffsetDateTime::now_utc() - at >= time::Duration::hours(24)
        })
}

impl OperationResult {
    fn now(error: Option<&str>) -> Self {
        Self {
            at: time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
            error: error.unwrap_or_default().to_owned(),
        }
    }
}

impl ProxySettings {
    pub fn once_defaults() -> Self {
        Self {
            http_port: 80,
            https_port: 443,
            metrics_port: 1318,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, OnceState, ProxySettings};

    #[test]
    fn app_settings_decode_and_encode_once_v034_json_names() {
        let settings: AppSettings = serde_json::from_str(include_str!(
            "../../../tests/fixtures/once-v0.3.4/application-settings.json"
        ))
        .unwrap();

        assert_eq!(settings.name, "writer");
        assert_eq!(settings.resources.memory_mb, 2048);
        assert_eq!(settings.smtp.server, "smtp.example.test");
        assert_eq!(settings.env_vars["APP_MODE"], "production");

        let value = serde_json::to_value(settings).unwrap();
        assert!(value.get("disableTLS").is_some());
        assert!(value.get("autoUpdate").is_some());
        assert_eq!(value["resources"]["memoryMB"], 2048);
        assert_eq!(value["env"]["APP_MODE"], "production");
    }

    #[test]
    fn app_settings_treat_null_once_metadata_objects_as_empty_defaults() {
        let settings: AppSettings = serde_json::from_str(
            r#"{"name":"writer","env":null,"smtp":null,"resources":null,"backup":null,"keys":null,"registry":null}"#,
        )
        .unwrap();

        assert_eq!(settings.name, "writer");
        assert!(settings.env_vars.is_empty());
        assert_eq!(settings.smtp, super::SmtpSettings::default());
        assert_eq!(settings.resources, super::ContainerResources::default());
        assert_eq!(settings.backup, super::BackupSettings::default());
        assert_eq!(settings.keys, super::Keys::default());
        assert_eq!(settings.registry, super::RegistrySettings::default());
    }

    #[test]
    fn proxy_settings_decode_once_v034_json_names() {
        let settings: ProxySettings = serde_json::from_str(include_str!(
            "../../../tests/fixtures/once-v0.3.4/proxy-settings.json"
        ))
        .unwrap();

        assert_eq!(settings.http_port, 80);
        assert_eq!(settings.https_port, 443);
        assert_eq!(settings.metrics_port, 1318);
    }

    #[test]
    fn application_environment_matches_once_deployment_contract() {
        let settings = AppSettings {
            host: "app.localhost".into(),
            env_vars: std::collections::HashMap::from([("CUSTOM".into(), "value".into())]),
            resources: super::ContainerResources {
                cpus: 3,
                memory_mb: 512,
            },
            smtp: super::SmtpSettings {
                server: "smtp.example.test".into(),
                port: "587".into(),
                username: "u".into(),
                password: "p".into(),
                from: "from@example.test".into(),
            },
            keys: super::Keys {
                secret_key_base: "secret".into(),
                vapid_public_key: "pub".into(),
                vapid_private_key: "priv".into(),
            },
            ..Default::default()
        };
        let env = settings.build_env(None);
        for value in [
            "SECRET_KEY_BASE=secret",
            "VAPID_PUBLIC_KEY=pub",
            "VAPID_PRIVATE_KEY=priv",
            "DISABLE_SSL=true",
            "NUM_CPUS=3",
            "BASE_URL=http://app.localhost",
            "SMTP_ADDRESS=smtp.example.test",
            "SMTP_PORT=587",
            "SMTP_USERNAME=u",
            "SMTP_PASSWORD=p",
            "MAILER_FROM_ADDRESS=from@example.test",
            "CUSTOM=value",
        ] {
            assert!(env.iter().any(|entry| entry == value), "missing {value}");
        }

        let public_settings = AppSettings {
            host: "books.example.test".into(),
            keys: settings.keys.clone(),
            ..Default::default()
        };
        let proxy = ProxySettings {
            http_port: 8080,
            https_port: 8443,
            metrics_port: 1318,
        };
        assert!(
            public_settings
                .build_env(Some(&proxy))
                .iter()
                .any(|entry| entry == "BASE_URL=https://books.example.test:8443")
        );
    }

    #[test]
    fn custom_environment_hides_reserved_names_and_replace_keeps_them() {
        let mut settings = super::AppSettings {
            env_vars: std::collections::HashMap::from([
                ("SECRET_KEY_BASE".into(), "once-secret".into()),
                ("PORT".into(), "8080".into()),
                ("MODE".into(), "old".into()),
            ]),
            ..Default::default()
        };

        let custom = settings.custom_env(true);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom["MODE"], "old");
        assert_eq!(settings.custom_env(false).len(), 2);

        let replacement = std::collections::BTreeMap::from([("NEW".into(), "1".into())]);
        settings.replace_custom_env(&replacement, true);
        assert_eq!(settings.env_vars.len(), 3);
        assert_eq!(settings.env_vars["SECRET_KEY_BASE"], "once-secret");
        assert_eq!(settings.env_vars["PORT"], "8080");
        assert_eq!(settings.env_vars["NEW"], "1");
        assert!(!settings.env_vars.contains_key("MODE"));
    }

    #[test]
    fn operation_state_uses_once_due_and_error_rules() {
        let mut state = OnceState::default();
        assert!(state.update_due("writer"));
        state.record_update("writer", None);
        assert!(!state.update_due("writer"));
        state.record_backup("writer", Some("backup failed"));
        assert!(state.backup_due("writer"));
        let value = serde_json::to_value(state).unwrap();
        assert!(value["apps"]["writer"]["lastUpdate"]["at"].is_string());
        assert_eq!(
            value["apps"]["writer"]["lastBackup"]["error"],
            "backup failed"
        );
        assert_eq!(value["lastSelfUpdate"]["at"], "0001-01-01T00:00:00Z");
    }

    #[test]
    fn operation_state_decodes_once_v034_fixture() {
        let state: OnceState = serde_json::from_str(include_str!(
            "../../../tests/fixtures/once-v0.3.4/state.json"
        ))
        .unwrap();
        assert_eq!(state.apps["writer"].last_backup.at, "2026-10-08T00:00:00Z");
        assert_eq!(state.last_self_update.at, "2026-10-08T00:00:00Z");
    }
}
