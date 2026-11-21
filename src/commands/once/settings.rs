use std::io::Read;

use super::{
    cli::SettingsFlags,
    error::OnceError,
    model::{AppSettings, BackupSettings, ContainerResources, RegistrySettings, SmtpSettings},
};

impl SettingsFlags {
    pub fn build_settings(
        &self,
        name: String,
        image: &str,
        host: String,
    ) -> Result<AppSettings, OnceError> {
        let env_vars = parse_env_vars(self.env.as_deref().unwrap_or_default())?;
        if let Some(path) = &self.backup_path
            && !path.is_absolute()
        {
            return Err(OnceError::Io("backup path must be absolute".into()));
        }
        if self.auto_backup.unwrap_or(false) && self.backup_path.is_none() {
            return Err(OnceError::Io(
                "automatic backups require --backup-path".into(),
            ));
        }

        let registry_password = if self.registry_password_stdin {
            let mut password = String::new();
            std::io::stdin()
                .read_to_string(&mut password)
                .map_err(|error| OnceError::Io(format!("reading registry password: {error}")))?;
            Some(password.trim_end_matches(['\r', '\n']).to_owned())
        } else {
            self.registry_password.clone()
        };
        let has_registry_credentials =
            self.registry_username.is_some() || registry_password.is_some();
        if has_registry_credentials
            && (self
                .registry_username
                .as_deref()
                .unwrap_or_default()
                .is_empty()
                || registry_password.as_deref().unwrap_or_default().is_empty())
        {
            return Err(OnceError::Io(
                "registry username and password must be provided together".into(),
            ));
        }

        let registry = if has_registry_credentials {
            RegistrySettings {
                host: registry_host(image),
                username: self.registry_username.clone().unwrap_or_default(),
                password: registry_password.unwrap_or_default(),
            }
        } else {
            RegistrySettings::default()
        };

        Ok(AppSettings {
            name,
            image: image.to_owned(),
            host,
            disable_tls: self.disable_tls.unwrap_or(false),
            env_vars,
            smtp: SmtpSettings {
                server: self.smtp_server.clone().unwrap_or_default(),
                port: self.smtp_port.clone().unwrap_or_default(),
                username: self.smtp_username.clone().unwrap_or_default(),
                password: self.smtp_password.clone().unwrap_or_default(),
                from: self.smtp_from.clone().unwrap_or_default(),
            },
            resources: ContainerResources {
                cpus: self.cpus.unwrap_or_default(),
                memory_mb: self.memory.unwrap_or_default(),
            },
            auto_update: self.auto_update.unwrap_or(true),
            backup: BackupSettings {
                path: self
                    .backup_path
                    .as_deref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                auto_backup: self.auto_backup.unwrap_or(false),
            },
            registry,
            ..Default::default()
        })
    }

    pub fn apply_changes(
        &self,
        existing: &AppSettings,
        new_image: Option<&str>,
    ) -> Result<AppSettings, OnceError> {
        let mut settings = existing.clone();
        if let Some(image) = new_image {
            image.clone_into(&mut settings.image);
        }
        if let Some(host) = &self.host {
            settings.host.clone_from(host);
        }
        if let Some(disable_tls) = self.disable_tls {
            settings.disable_tls = disable_tls;
        }
        if let Some(env) = &self.env {
            settings.env_vars = parse_env_vars(env)?;
        }
        if let Some(value) = &self.smtp_server {
            settings.smtp.server.clone_from(value);
        }
        if let Some(value) = &self.smtp_port {
            settings.smtp.port.clone_from(value);
        }
        if let Some(value) = &self.smtp_username {
            settings.smtp.username.clone_from(value);
        }
        if let Some(value) = &self.smtp_password {
            settings.smtp.password.clone_from(value);
        }
        if let Some(value) = &self.smtp_from {
            settings.smtp.from.clone_from(value);
        }
        if let Some(value) = self.cpus {
            settings.resources.cpus = value;
        }
        if let Some(value) = self.memory {
            settings.resources.memory_mb = value;
        }
        if let Some(value) = self.auto_update {
            settings.auto_update = value;
        }
        if let Some(path) = &self.backup_path {
            if !path.as_os_str().is_empty() && !path.is_absolute() {
                return Err(OnceError::Io("backup path must be absolute".into()));
            }
            settings.backup.path = path.to_string_lossy().into_owned();
        }
        if let Some(value) = self.auto_backup {
            settings.backup.auto_backup = value;
        }

        let registry_changed = self.registry_username.is_some()
            || self.registry_password.is_some()
            || self.registry_password_stdin;
        if registry_changed {
            let password = if self.registry_password_stdin {
                let mut password = String::new();
                std::io::stdin()
                    .read_to_string(&mut password)
                    .map_err(|error| {
                        OnceError::Io(format!("reading registry password: {error}"))
                    })?;
                password.trim_end_matches(['\r', '\n']).to_owned()
            } else {
                self.registry_password.clone().unwrap_or_default()
            };
            let username = self.registry_username.clone().unwrap_or_default();
            if username.is_empty() != password.is_empty() {
                return Err(OnceError::Io(
                    "registry username and password must be provided together".into(),
                ));
            }
            if username.is_empty() {
                settings.registry = RegistrySettings::default();
            } else {
                settings.registry = RegistrySettings {
                    host: registry_host(&settings.image),
                    username,
                    password,
                };
            }
        }

        if settings.backup.auto_backup && settings.backup.path.is_empty() {
            return Err(OnceError::Io(
                "automatic backups require --backup-path".into(),
            ));
        }
        Ok(settings)
    }
}

pub fn parse_env_vars(
    values: &[String],
) -> Result<std::collections::HashMap<String, String>, OnceError> {
    let mut env = std::collections::HashMap::with_capacity(values.len());
    for value in values {
        let Some((key, value)) = value.split_once('=') else {
            return Err(OnceError::Io(format!(
                "invalid environment variable {value:?}: expected KEY=VALUE"
            )));
        };
        if key.is_empty() {
            return Err(OnceError::Io(
                "environment variable key must not be empty".into(),
            ));
        }
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}

pub fn registry_host(image: &str) -> String {
    let image = image.split('@').next().unwrap_or(image);
    let first = image.split('/').next().unwrap_or(image);
    if image.contains('/') && (first.contains('.') || first.contains(':') || first == "localhost") {
        first.to_owned()
    } else {
        "docker.io".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{parse_env_vars, registry_host};
    use crate::commands::once::cli::SettingsFlags;

    #[test]
    fn parses_repeatable_environment_values_with_equals() {
        let vars = parse_env_vars(&["A=1".into(), "B=x=y".into()]).unwrap();
        assert_eq!(vars["A"], "1");
        assert_eq!(vars["B"], "x=y");
    }

    #[test]
    fn rejects_invalid_environment_values() {
        assert!(parse_env_vars(&["missing-equals".into()]).is_err());
        assert!(parse_env_vars(&["=empty-key".into()]).is_err());
    }

    #[test]
    fn derives_registry_host_using_docker_image_reference_rules() {
        assert_eq!(
            registry_host("ghcr.io/basecamp/writebook:latest"),
            "ghcr.io"
        );
        assert_eq!(registry_host("localhost:5000/team/app"), "localhost:5000");
        assert_eq!(registry_host("basecamp/writebook:latest"), "docker.io");
    }

    #[test]
    fn builds_once_compatible_settings_from_cli_flags() {
        let flags = SettingsFlags {
            host: Some("books.example.test".into()),
            env: Some(vec!["MODE=prod".into()]),
            smtp_server: Some("smtp.example.test".into()),
            smtp_port: Some("587".into()),
            cpus: Some(2),
            memory: Some(1024),
            backup_path: Some(PathBuf::from("/var/backups")),
            auto_backup: Some(true),
            registry_username: Some("robot".into()),
            registry_password: Some("token".into()),
            ..Default::default()
        };
        let settings = flags
            .build_settings(
                "writer.a1b2c3".into(),
                "ghcr.io/basecamp/writebook:latest",
                "books.example.test".into(),
            )
            .unwrap();

        assert_eq!(settings.name, "writer.a1b2c3");
        assert_eq!(settings.env_vars["MODE"], "prod");
        assert_eq!(settings.resources.cpus, 2);
        assert_eq!(settings.resources.memory_mb, 1024);
        assert!(settings.auto_update);
        assert!(settings.backup.auto_backup);
        assert_eq!(settings.registry.host, "ghcr.io");
        assert_eq!(settings.registry.username, "robot");
        assert_eq!(settings.registry.password, "token");
    }

    #[test]
    fn rejects_relative_and_incomplete_backup_settings() {
        let relative = SettingsFlags {
            backup_path: Some(PathBuf::from("backups")),
            ..Default::default()
        };
        assert!(
            relative
                .build_settings("app.a1b2c3".into(), "org/app", "app.localhost".into())
                .is_err()
        );

        let no_path = SettingsFlags {
            auto_backup: Some(true),
            ..Default::default()
        };
        assert!(
            no_path
                .build_settings("app.a1b2c3".into(), "org/app", "app.localhost".into())
                .is_err()
        );
    }

    #[test]
    fn rejects_unpaired_registry_credentials() {
        let flags = SettingsFlags {
            registry_username: Some("robot".into()),
            ..Default::default()
        };
        assert!(
            flags
                .build_settings(
                    "app.a1b2c3".into(),
                    "ghcr.io/org/app",
                    "app.localhost".into()
                )
                .is_err()
        );
    }

    #[test]
    fn applying_partial_update_settings_preserves_omitted_fields() {
        let existing = SettingsFlags {
            host: Some("old.example.test".into()),
            env: Some(vec!["OLD=value".into()]),
            disable_tls: Some(true),
            cpus: Some(2),
            auto_update: Some(false),
            ..Default::default()
        }
        .build_settings(
            "writer.a1b2c3".into(),
            "basecamp/writebook:latest",
            "old.example.test".into(),
        )
        .unwrap();
        let updated = SettingsFlags {
            host: Some("new.example.test".into()),
            ..Default::default()
        }
        .apply_changes(&existing, None)
        .unwrap();

        assert_eq!(updated.image, existing.image);
        assert_eq!(updated.host, "new.example.test");
        assert!(updated.disable_tls);
        assert_eq!(updated.env_vars, existing.env_vars);
        assert_eq!(updated.resources.cpus, 2);
        assert!(!updated.auto_update);
    }
}
