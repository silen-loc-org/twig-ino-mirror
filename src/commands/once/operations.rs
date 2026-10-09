use std::io::IsTerminal;

use std::{collections::HashMap, time::Duration};

use bollard::models::{
    ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
    NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
};
use rand::{Rng, distributions::Alphanumeric, thread_rng};

use super::{
    backup,
    cli::{KeysResetArgs, KeysSetArgs, SettingsFlags, UpdateArgs},
    error::OnceError,
    model::{Keys, ONCE_LABEL},
    namespace::{Application, Namespace},
    proxy,
};

fn application<'a>(
    namespace: &'a Namespace,
    host: &str,
) -> Result<&'a super::namespace::Application, OnceError> {
    namespace
        .applications
        .iter()
        .find(|app| app.settings.host == host)
        .ok_or_else(|| OnceError::ApplicationNotFound(host.to_owned()))
}

pub fn list(namespace: &Namespace) {
    for app in &namespace.applications {
        let status = if app.running { "running" } else { "stopped" };
        let host = if std::io::stdout().is_terminal() {
            let url = app.url(namespace.proxy_settings.as_ref());
            if url.is_empty() {
                app.settings.host.clone()
            } else {
                format!("\x1b]8;;{url}\x1b\\{}\x1b]8;;\x1b\\", app.settings.host)
            }
        } else {
            app.settings.host.clone()
        };
        println!("{host} ({status})");
    }
}

pub async fn start(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    namespace.engine.start_container(&app.container_id).await?;
    println!("Started {host}");
    Ok(())
}

pub async fn stop(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    namespace.engine.stop_container(&app.container_id).await?;
    println!("Stopped {host}");
    Ok(())
}

pub async fn backup(
    namespace: &Namespace,
    host: &str,
    filename: &std::path::Path,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    let result = backup::create(namespace, app, filename).await;
    if let Ok(mut state) = proxy::load_state(namespace).await {
        let error = result.as_ref().err().map(ToString::to_string);
        state.record_backup(&app.settings.name, error.as_deref());
        let _ = proxy::save_state(namespace, &state).await;
    }
    let filename = result?;
    println!("Backed up {host} to {}", filename.display());
    Ok(())
}

pub async fn restore(
    namespace: &mut Namespace,
    filename: &std::path::Path,
) -> Result<(), OnceError> {
    let backup = backup::read_metadata(filename)?;
    if namespace
        .applications
        .iter()
        .any(|app| app.settings.host == backup.app.host)
    {
        return Err(OnceError::Io(format!(
            "hostname already in use: {}",
            backup.app.host
        )));
    }
    namespace.setup().await?;

    let mut settings = backup.app;
    settings.name = unique_app_name(namespace, &image_name(&settings.image));
    if settings.keys == Keys::default() {
        settings.keys = backup.volume_keys;
    }
    if settings.keys == Keys::default() {
        settings.keys.regenerate(true, true)?;
    }
    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    namespace
        .engine
        .pull_image_with_credentials(&settings.image, registry)
        .await?;

    let volume_name = format!("{}-app-{}", namespace.name, settings.name);
    let volume_created = namespace
        .engine
        .ensure_volume(
            &volume_name,
            HashMap::from([(
                ONCE_LABEL.to_owned(),
                serde_json::to_string(&settings.keys)?,
            )]),
        )
        .await?;

    let populate = populate_volume(namespace, &settings, &volume_name, filename).await;
    if let Err(error) = populate {
        if volume_created {
            let _ = namespace.engine.remove_volume(&volume_name).await;
        }
        return Err(error);
    }
    let restore_hook = run_post_restore_hook(namespace, &settings, &volume_name).await;
    if let Err(error) = restore_hook {
        if volume_created {
            let _ = namespace.engine.remove_volume(&volume_name).await;
        }
        return Err(error);
    }

    deploy_with_volume(
        namespace,
        settings,
        volume_name,
        volume_created,
        None,
        "Restored",
    )
    .await
}

async fn populate_volume(
    namespace: &Namespace,
    settings: &super::model::AppSettings,
    volume_name: &str,
    backup_path: &std::path::Path,
) -> Result<(), OnceError> {
    let container_name = format!("{}-restore-temp-{}", namespace.name, random_id());
    let config = ContainerCreateBody {
        image: Some(settings.image.clone()),
        host_config: Some(HostConfig {
            mounts: Some(vec![volume_mount(volume_name, "/data")]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let container_id = namespace
        .engine
        .create_container(&container_name, config)
        .await?;
    let result = async {
        let data_tar = backup::data_archive(backup_path)?;
        namespace
            .engine
            .upload_archive_to_container(&container_id, "/", data_tar)
            .await
    }
    .await;
    let removal = namespace.engine.remove_container(&container_id).await;
    result?;
    removal?;
    Ok(())
}

async fn run_post_restore_hook(
    namespace: &Namespace,
    settings: &super::model::AppSettings,
    volume_name: &str,
) -> Result<(), OnceError> {
    let container_name = format!("{}-restore-hook-temp-{}", namespace.name, random_id());
    let config = ContainerCreateBody {
        image: Some(settings.image.clone()),
        entrypoint: Some(Vec::new()),
        cmd: Some(vec!["sleep".to_owned(), "infinity".to_owned()]),
        env: Some(settings.build_env(namespace.proxy_settings.as_ref())),
        host_config: Some(HostConfig {
            mounts: Some(vec![
                volume_mount(volume_name, "/storage"),
                volume_mount(volume_name, "/rails/storage"),
            ]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let container_id = namespace
        .engine
        .create_container(&container_name, config)
        .await?;
    let result = async {
        namespace.engine.start_container(&container_id).await?;
        if namespace
            .engine
            .container_path_exists(&container_id, "/hooks/post-restore")
            .await?
        {
            let (code, output) = namespace
                .engine
                .exec_capture(&container_id, &["/hooks/post-restore".to_owned()])
                .await?;
            if code != 0 {
                return Err(OnceError::Docker(format!(
                    "post-restore hook failed with status {code}: {output}"
                )));
            }
        }
        Ok::<(), OnceError>(())
    }
    .await;
    let removal = namespace.engine.remove_container(&container_id).await;
    result?;
    removal?;
    Ok(())
}

pub async fn remove(
    namespace: &mut Namespace,
    host: &str,
    remove_data: bool,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?.clone();
    if namespace.proxy_settings.is_some() {
        proxy::remove(namespace, &app.settings.name).await?;
    }
    let prefix = format!("{}-app-{}-", namespace.name, app.settings.name);
    for container in namespace.engine.list_containers().await? {
        if container
            .names
            .iter()
            .any(|name| name.trim_start_matches('/').starts_with(&prefix))
        {
            namespace.engine.remove_container(&container.id).await?;
        }
    }
    if remove_data {
        let volume_name = format!("{}-app-{}", namespace.name, app.settings.name);
        if namespace
            .engine
            .list_volume_names()
            .await?
            .iter()
            .any(|name| name == &volume_name)
        {
            namespace.engine.remove_volume(&volume_name).await?;
        }
    }
    namespace.refresh().await?;
    println!("Removed {host}");
    Ok(())
}

pub async fn teardown(namespace: &mut Namespace, remove_data: bool) -> Result<(), OnceError> {
    let app_names = namespace
        .applications
        .iter()
        .map(|app| app.settings.name.clone())
        .collect::<Vec<_>>();
    let containers = namespace.engine.list_containers().await?;
    for app_name in &app_names {
        let prefix = format!("{}-app-{app_name}-", namespace.name);
        for container in &containers {
            if container
                .names
                .iter()
                .any(|name| name.trim_start_matches('/').starts_with(&prefix))
            {
                namespace.engine.remove_container(&container.id).await?;
            }
        }
    }

    let proxy_name = format!("{}-proxy", namespace.name);
    for container in &containers {
        if container
            .names
            .iter()
            .any(|name| name.trim_start_matches('/') == proxy_name)
        {
            namespace.engine.remove_container(&container.id).await?;
        }
    }

    let volumes = namespace.engine.list_volume_names().await?;
    for volume in volumes {
        let is_proxy_volume = volume == proxy_name;
        let is_app_data = remove_data
            && app_names
                .iter()
                .any(|app_name| volume == format!("{}-app-{app_name}", namespace.name));
        if is_proxy_volume || is_app_data {
            namespace.engine.remove_volume(&volume).await?;
        }
    }

    namespace.engine.remove_network(&namespace.name).await?;
    namespace.applications.clear();
    namespace.proxy_settings = None;
    println!("Teardown complete");
    Ok(())
}

pub async fn exec(
    namespace: &Namespace,
    host: &str,
    arguments: &[String],
) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    let command = if arguments.first().is_some_and(|arg| arg == "--") {
        &arguments[1..]
    } else {
        arguments
    };
    if command.is_empty() {
        return Err(OnceError::Io("exec requires a command".into()));
    }

    let exit_code = namespace.engine.exec(&app.container_id, command).await?;
    if exit_code != 0 {
        return Err(OnceError::CommandExit(exit_code));
    }
    Ok(())
}

pub async fn deploy(
    namespace: &mut Namespace,
    image: &str,
    flags: &SettingsFlags,
) -> Result<(), OnceError> {
    if image.is_empty() {
        return Err(OnceError::Io("image is required".into()));
    }
    namespace.setup().await?;

    let base_name = image_name(image);
    let name = unique_app_name(namespace, &base_name);
    let host = flags
        .host
        .clone()
        .unwrap_or_else(|| format!("{base_name}.localhost"));
    if namespace
        .applications
        .iter()
        .any(|app| app.settings.host == host)
    {
        return Err(OnceError::Io(format!("hostname already in use: {host}")));
    }

    let mut settings = flags.build_settings(name.clone(), image, host.clone())?;
    settings.keys.regenerate(true, true)?;
    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    namespace
        .engine
        .pull_image_with_credentials(image, registry)
        .await?;

    let volume_name = format!("{}-app-{name}", namespace.name);
    let legacy_volume_settings = serde_json::to_string(&settings.keys)?;
    let volume_created = namespace
        .engine
        .ensure_volume(
            &volume_name,
            HashMap::from([(ONCE_LABEL.to_owned(), legacy_volume_settings)]),
        )
        .await?;

    deploy_with_volume(
        namespace,
        settings,
        volume_name,
        volume_created,
        None,
        "Deployed",
    )
    .await
}

pub async fn update(
    namespace: &mut Namespace,
    current_host: &str,
    args: &UpdateArgs,
) -> Result<(), OnceError> {
    let previous = application(namespace, current_host)?.clone();
    namespace.setup().await?;
    let settings = args
        .settings
        .apply_changes(&previous.settings, args.image.as_deref())?;
    if namespace.applications.iter().any(|app| {
        app.settings.host == settings.host && app.settings.name != previous.settings.name
    }) {
        return Err(OnceError::Io(format!(
            "hostname already in use: {}",
            settings.host
        )));
    }

    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    namespace
        .engine
        .pull_image_with_credentials(&settings.image, registry)
        .await?;
    let volume_name = format!("{}-app-{}", namespace.name, settings.name);
    let volume_created = namespace
        .engine
        .ensure_volume(
            &volume_name,
            HashMap::from([(
                ONCE_LABEL.to_owned(),
                serde_json::to_string(&settings.keys)?,
            )]),
        )
        .await?;
    let app_name = settings.name.clone();
    let result = deploy_with_volume(
        namespace,
        settings,
        volume_name,
        volume_created,
        Some(previous),
        "Updated",
    )
    .await;

    if let Ok(mut state) = proxy::load_state(namespace).await {
        let error = result.as_ref().err().map(ToString::to_string);
        state.record_update(&app_name, error.as_deref());
        let _ = proxy::save_state(namespace, &state).await;
    }
    result
}

pub async fn auto_update(namespace: &mut Namespace, app_name: &str) -> Result<bool, OnceError> {
    let previous = namespace
        .applications
        .iter()
        .find(|app| app.settings.name == app_name)
        .cloned()
        .ok_or_else(|| OnceError::ApplicationNotFound(app_name.to_owned()))?;
    if !previous.running || !previous.settings.auto_update {
        return Ok(false);
    }
    namespace.setup().await?;
    let registry =
        (!previous.settings.registry.username.is_empty()).then_some(&previous.settings.registry);
    namespace
        .engine
        .pull_image_with_credentials(&previous.settings.image, registry)
        .await?;
    let new_image_id = namespace.engine.image_id(&previous.settings.image).await?;
    let running_image_id = namespace
        .engine
        .container_image_id(&previous.container_id)
        .await?;
    if new_image_id == running_image_id {
        return Ok(false);
    }

    let volume_name = format!("{}-app-{app_name}", namespace.name);
    let volume_created = namespace
        .engine
        .ensure_volume(
            &volume_name,
            HashMap::from([(
                ONCE_LABEL.to_owned(),
                serde_json::to_string(&previous.settings.keys)?,
            )]),
        )
        .await?;
    deploy_with_volume(
        namespace,
        previous.settings.clone(),
        volume_name,
        volume_created,
        Some(previous),
        "Updated",
    )
    .await?;
    Ok(true)
}

pub async fn reset_keys(namespace: &mut Namespace, args: &KeysResetArgs) -> Result<(), OnceError> {
    if !args.secret_key_base && !args.vapid {
        return Err(OnceError::Io(
            "at least one of --secret-key-base or --vapid is required".into(),
        ));
    }
    let app = application(namespace, &args.host)?.clone();
    if !app.running {
        return Err(OnceError::ApplicationNotRunning(args.host.clone()));
    }
    namespace.setup().await?;
    let mut settings = app.settings.clone();
    settings.keys.regenerate(args.secret_key_base, args.vapid)?;
    redeploy_keys(namespace, app, settings, "Reset keys for").await
}

pub async fn set_keys(namespace: &mut Namespace, args: &KeysSetArgs) -> Result<(), OnceError> {
    if args.secret_key_base.is_none() && args.vapid.is_none() {
        return Err(OnceError::Io(
            "at least one of --secret-key-base or --vapid is required".into(),
        ));
    }
    if args.secret_key_base.as_deref() == Some("") {
        return Err(OnceError::Io("secret key base must not be empty".into()));
    }
    let app = application(namespace, &args.host)?.clone();
    if !app.running {
        return Err(OnceError::ApplicationNotRunning(args.host.clone()));
    }
    namespace.setup().await?;
    let mut settings = app.settings.clone();
    if let Some(secret_key_base) = &args.secret_key_base {
        settings.keys.secret_key_base = secret_key_base.clone();
    }
    if let Some(vapid) = &args.vapid {
        settings.keys.set_vapid_key(vapid)?;
    }
    redeploy_keys(namespace, app, settings, "Set keys for").await
}

async fn redeploy_keys(
    namespace: &mut Namespace,
    previous: Application,
    settings: super::model::AppSettings,
    action: &str,
) -> Result<(), OnceError> {
    let volume_name = format!("{}-app-{}", namespace.name, settings.name);
    let volume_created = namespace
        .engine
        .ensure_volume(
            &volume_name,
            HashMap::from([(
                ONCE_LABEL.to_owned(),
                serde_json::to_string(&settings.keys)?,
            )]),
        )
        .await?;
    deploy_with_volume(
        namespace,
        settings,
        volume_name,
        volume_created,
        Some(previous),
        action,
    )
    .await
}

async fn deploy_with_volume(
    namespace: &mut Namespace,
    settings: super::model::AppSettings,
    volume_name: String,
    volume_created: bool,
    previous: Option<Application>,
    action: &str,
) -> Result<(), OnceError> {
    let name = settings.name.clone();
    let host = settings.host.clone();
    let container_name = format!("{}-app-{name}-{}", namespace.name, random_id());
    let mut log_config = HashMap::new();
    log_config.insert("max-size".to_owned(), "10m".to_owned());
    log_config.insert("max-file".to_owned(), "1".to_owned());
    let config = ContainerCreateBody {
        image: Some(settings.image.clone()),
        env: Some(settings.build_env(namespace.proxy_settings.as_ref())),
        labels: Some(HashMap::from([(
            ONCE_LABEL.to_owned(),
            serde_json::to_string(&settings)?,
        )])),
        host_config: Some(HostConfig {
            memory: (settings.resources.memory_mb > 0)
                .then_some(i64::from(settings.resources.memory_mb) * 1024 * 1024),
            nano_cpus: (settings.resources.cpus > 0)
                .then_some(i64::from(settings.resources.cpus) * 1_000_000_000),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::ALWAYS),
                maximum_retry_count: None,
            }),
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".to_owned()),
                config: Some(log_config),
            }),
            mounts: Some(vec![
                volume_mount(&volume_name, "/storage"),
                volume_mount(&volume_name, "/rails/storage"),
            ]),
            ..Default::default()
        }),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(
                namespace.name.clone(),
                EndpointSettings::default(),
            )])),
        }),
        ..Default::default()
    };

    let container_id = match namespace
        .engine
        .create_container(&container_name, config)
        .await
    {
        Ok(id) => id,
        Err(error) => {
            if volume_created {
                let _ = namespace.engine.remove_volume(&volume_name).await;
            }
            return Err(error);
        }
    };
    let app = Application {
        container_id: container_id.clone(),
        settings,
        running: false,
        created: 0,
    };

    let deployment = async {
        namespace.engine.start_container(&container_id).await?;
        proxy::deploy(&*namespace, &app, &container_id).await?;
        verify_http(&app, namespace.proxy_settings.as_ref()).await
    }
    .await;

    if let Err(error) = deployment {
        if let Some(previous) = &previous {
            let _ = proxy::deploy(namespace, previous, &previous.container_id).await;
        } else {
            let _ = proxy::remove(namespace, &name).await;
        }
        let _ = namespace.engine.remove_container(&container_id).await;
        if volume_created {
            let _ = namespace.engine.remove_volume(&volume_name).await;
        }
        return Err(error);
    }

    let app_prefix = format!("{}-app-{name}-", namespace.name);
    for old in namespace.engine.list_containers().await? {
        if old.id != container_id
            && old
                .names
                .iter()
                .any(|old_name| old_name.trim_start_matches('/').starts_with(&app_prefix))
        {
            namespace.engine.remove_container(&old.id).await?;
        }
    }

    namespace.refresh().await?;
    println!("{action} {host}");
    Ok(())
}

fn image_name(image: &str) -> String {
    let without_digest = image.split('@').next().unwrap_or(image);
    let leaf = without_digest.rsplit('/').next().unwrap_or(without_digest);
    let name = leaf.split(':').next().unwrap_or(leaf);
    let name = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    name.trim_matches('-').to_owned()
}

fn unique_app_name(namespace: &Namespace, base: &str) -> String {
    loop {
        let candidate = format!("{base}.{}", random_id());
        if !namespace
            .applications
            .iter()
            .any(|app| app.settings.name == candidate)
        {
            return candidate;
        }
    }
}

fn random_id() -> String {
    let mut rng = thread_rng();
    (0..6)
        .map(|_| rng.sample(Alphanumeric) as char)
        .collect::<String>()
        .to_lowercase()
}

fn volume_mount(source: &str, target: &str) -> Mount {
    Mount {
        typ: Some(MountType::VOLUME),
        source: Some(source.to_owned()),
        target: Some(target.to_owned()),
        ..Default::default()
    }
}

async fn verify_http(
    app: &Application,
    proxy_settings: Option<&super::model::ProxySettings>,
) -> Result<(), OnceError> {
    let url = app.url(proxy_settings);
    if url.is_empty() {
        return Ok(());
    }
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| OnceError::Docker(error.to_string()))?
        .get(format!("{url}/up"))
        .send()
        .await
        .map_err(|error| OnceError::Docker(format!("verification failed: {error}")))?;
    if !response.status().is_success() {
        return Err(OnceError::Docker(format!(
            "verification failed: unexpected HTTP status {} from {url}",
            response.status()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::image_name;

    #[test]
    fn derives_once_app_base_name_from_image_reference() {
        assert_eq!(image_name("basecamp/writebook:latest"), "writebook");
        assert_eq!(image_name("registry.example.test/team/app:v1"), "app");
        assert_eq!(
            image_name("registry.example.test/team/my_app@sha256:abc"),
            "my-app"
        );
    }
}
