use std::io::IsTerminal;

use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use bollard::models::{
    ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
    NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
};
use rand::{Rng, distributions::Alphanumeric, thread_rng};

use crate::commands::progress::Spinner;

use super::{
    backup,
    cli::{KeysResetArgs, KeysSetArgs, SettingsFlags, UpdateArgs},
    error::OnceError,
    model::{
        AppDetail, AppEnvironment, AppSummary, Keys, ONCE_LABEL, RegistrySummary, SERVER_APP_NAME,
        SERVER_LABEL, SmtpSummary, is_reserved_env, reserved_env_names,
    },
    namespace::{Application, Namespace},
    proxy,
};

#[cfg(all(test, feature = "docker-tests"))]
mod docker_tests;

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
    if namespace.applications.is_empty() {
        println!("No applications installed in namespace {}", namespace.name);
        return;
    }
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

pub fn app_summaries(namespace: &Namespace) -> Vec<AppSummary> {
    namespace
        .applications
        .iter()
        .map(|app| app_summary(app, namespace.proxy_settings.as_ref()))
        .collect()
}

fn app_summary(
    app: &Application,
    proxy_settings: Option<&super::model::ProxySettings>,
) -> AppSummary {
    let url = app.url(proxy_settings);
    AppSummary {
        name: app.settings.name.clone(),
        host: app.settings.host.clone(),
        image: app.settings.image.clone(),
        running: app.running,
        url: (!url.is_empty()).then_some(url),
        is_server: app.is_server,
    }
}

pub fn app_detail(namespace: &Namespace, host: &str) -> Result<AppDetail, OnceError> {
    let app = application(namespace, host)?;
    let settings = &app.settings;
    Ok(AppDetail {
        summary: app_summary(app, namespace.proxy_settings.as_ref()),
        disable_tls: settings.disable_tls,
        auto_update: settings.auto_update,
        resources: settings.resources.clone(),
        backup: settings.backup.clone(),
        smtp: SmtpSummary {
            server: settings.smtp.server.clone(),
            port: settings.smtp.port.clone(),
            username: settings.smtp.username.clone(),
            from: settings.smtp.from.clone(),
        },
        registry: RegistrySummary {
            host: settings.registry.host.clone(),
            username: settings.registry.username.clone(),
        },
    })
}

pub fn app_environment(namespace: &Namespace, host: &str) -> Result<AppEnvironment, OnceError> {
    let app = application(namespace, host)?;
    Ok(AppEnvironment {
        env: app.settings.custom_env(app.is_server),
        reserved: reserved_env_names(app.is_server),
    })
}

pub async fn start(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    start_inner(namespace, host, true).await
}

pub async fn start_api(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    start_inner(namespace, host, false).await
}

async fn start_inner(
    namespace: &Namespace,
    host: &str,
    print_result: bool,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    let _spinner = print_result.then(|| Spinner::start(format!("Starting {host}")));
    namespace.engine.start_container(&app.container_id).await?;
    if print_result {
        println!("Started {host}");
    }
    Ok(())
}

pub async fn stop(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    stop_inner(namespace, host, true).await
}

pub async fn stop_api(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    stop_inner(namespace, host, false).await
}

async fn stop_inner(
    namespace: &Namespace,
    host: &str,
    print_result: bool,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    let _spinner = print_result.then(|| Spinner::start(format!("Stopping {host}")));
    namespace.engine.stop_container(&app.container_id).await?;
    if print_result {
        println!("Stopped {host}");
    }
    Ok(())
}

pub async fn restart_api(namespace: &Namespace, host: &str) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    if app.running {
        namespace.engine.stop_container(&app.container_id).await?;
    }
    namespace.engine.start_container(&app.container_id).await?;
    Ok(())
}

pub async fn backup(
    namespace: &Namespace,
    host: &str,
    filename: &std::path::Path,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?;
    let spinner = Spinner::start(format!("Backing up {host}"));
    let result = backup::create(namespace, app, filename).await;
    drop(spinner);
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
        settings.keys.regenerate(true, true);
    }
    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    {
        let _spinner = Spinner::start(format!("Pulling {}", settings.image));
        namespace
            .engine
            .pull_image_with_credentials(&settings.image, registry)
            .await?;
    }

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

    let spinner = Spinner::start(format!("Restoring data from {}", filename.display()));
    let populate = populate_volume(namespace, &settings, &volume_name, filename).await;
    drop(spinner);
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
        Some("Restored"),
        None,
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
    remove_inner(namespace, host, remove_data, true).await
}

pub async fn remove_api(
    namespace: &mut Namespace,
    host: &str,
    remove_data: bool,
) -> Result<(), OnceError> {
    remove_inner(namespace, host, remove_data, false).await
}

async fn remove_inner(
    namespace: &mut Namespace,
    host: &str,
    remove_data: bool,
    print_result: bool,
) -> Result<(), OnceError> {
    let app = application(namespace, host)?.clone();
    let _spinner = print_result.then(|| Spinner::start(format!("Removing {host}")));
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
    if print_result {
        println!("Removed {host}");
    }
    Ok(())
}

pub async fn teardown(namespace: &mut Namespace, remove_data: bool) -> Result<(), OnceError> {
    let app_names = namespace
        .applications
        .iter()
        .map(|app| app.settings.name.clone())
        .collect::<Vec<_>>();
    let _spinner = Spinner::start("Tearing down Ino namespace");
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

pub async fn exec_capture_api(
    namespace: &Namespace,
    host: &str,
    command: &[String],
    max_bytes: usize,
) -> Result<super::docker::CapturedExec, OnceError> {
    let app = application(namespace, host)?;
    if command.is_empty() || command[0].is_empty() {
        return Err(OnceError::Io("exec requires a command".into()));
    }
    namespace
        .engine
        .exec_capture_bounded(&app.container_id, command, max_bytes)
        .await
}

pub async fn logs_api(
    namespace: &Namespace,
    host: &str,
    tail: u16,
    timestamps: bool,
    max_bytes: usize,
) -> Result<super::docker::BoundedLogs, OnceError> {
    let app = application(namespace, host)?;
    namespace
        .engine
        .logs_bounded(&app.container_id, tail, timestamps, max_bytes)
        .await
}

pub async fn deploy(
    namespace: &mut Namespace,
    image: &str,
    flags: &SettingsFlags,
) -> Result<(), OnceError> {
    deploy_inner(namespace, image, flags, true).await
}

pub async fn deploy_api(
    namespace: &mut Namespace,
    image: &str,
    flags: &SettingsFlags,
) -> Result<(), OnceError> {
    deploy_inner(namespace, image, flags, false).await
}

async fn deploy_inner(
    namespace: &mut Namespace,
    image: &str,
    flags: &SettingsFlags,
    print_result: bool,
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
        return Err(OnceError::HostConflict(host));
    }

    let mut settings = flags.build_settings(name.clone(), image, host.clone())?;
    settings.keys.regenerate(true, true);
    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    {
        let _spinner = print_result.then(|| Spinner::start(format!("Pulling {image}")));
        namespace
            .engine
            .pull_image_with_credentials(image, registry)
            .await?;
    }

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
        print_result.then_some("Deployed"),
        None,
    )
    .await
}

pub async fn setup_server(
    namespace: &mut Namespace,
    image: &str,
    host: &str,
    port: u16,
    api_key: &str,
) -> Result<(), OnceError> {
    if image.is_empty() || host.is_empty() || port == 0 || api_key.is_empty() {
        return Err(OnceError::Io(
            "server image, host, port, and API key are required".into(),
        ));
    }
    let previous = namespace
        .applications
        .iter()
        .find(|app| app.is_server)
        .cloned();
    if namespace.applications.iter().any(|app| {
        (app.settings.name == SERVER_APP_NAME || app.settings.host == host) && !app.is_server
    }) {
        return Err(OnceError::HostConflict(host.to_owned()));
    }
    namespace.setup().await?;

    let mut settings = previous.as_ref().map_or_else(
        || super::model::AppSettings {
            name: SERVER_APP_NAME.to_owned(),
            ..Default::default()
        },
        |app| app.settings.clone(),
    );
    SERVER_APP_NAME.clone_into(&mut settings.name);
    settings.image = image.to_owned();
    settings.host = host.to_owned();
    settings.auto_update = false;
    settings.env_vars.remove("INO_API_KEY");
    settings
        .env_vars
        .insert("PORT".to_owned(), port.to_string());
    if settings.keys == Keys::default() {
        settings.keys.regenerate(true, true);
    }

    if !namespace.engine.image_exists(image).await? {
        namespace.engine.pull_image(image).await?;
    }
    let volume_name = format!("{}-app-{SERVER_APP_NAME}", namespace.name);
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
        previous,
        Some("Configured server"),
        Some(ServerRuntime {
            api_key: api_key.to_owned(),
        }),
    )
    .await
}

pub async fn update(
    namespace: &mut Namespace,
    current_host: &str,
    args: &UpdateArgs,
) -> Result<(), OnceError> {
    update_inner(namespace, current_host, args, true).await
}

pub async fn update_api(
    namespace: &mut Namespace,
    current_host: &str,
    args: &UpdateArgs,
) -> Result<(), OnceError> {
    update_inner(namespace, current_host, args, false).await
}

async fn update_inner(
    namespace: &mut Namespace,
    current_host: &str,
    args: &UpdateArgs,
    print_result: bool,
) -> Result<(), OnceError> {
    let previous = application(namespace, current_host)?.clone();
    namespace.setup().await?;
    let mut settings = args
        .settings
        .apply_changes(&previous.settings, args.image.as_deref())?;
    if previous.is_server {
        settings.auto_update = false;
    }
    let server_runtime = server_runtime_for(namespace, &previous).await?;
    if namespace.applications.iter().any(|app| {
        app.settings.host == settings.host && app.settings.name != previous.settings.name
    }) {
        return Err(OnceError::HostConflict(settings.host));
    }

    let registry = (!settings.registry.username.is_empty()).then_some(&settings.registry);
    {
        let _spinner = print_result.then(|| Spinner::start(format!("Pulling {}", settings.image)));
        namespace
            .engine
            .pull_image_with_credentials(&settings.image, registry)
            .await?;
    }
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
        print_result.then_some("Updated"),
        server_runtime,
    )
    .await;

    if let Ok(mut state) = proxy::load_state(namespace).await {
        let error = result.as_ref().err().map(ToString::to_string);
        state.record_update(&app_name, error.as_deref());
        let _ = proxy::save_state(namespace, &state).await;
    }
    result
}

/// Replaces the user-owned environment of a running app and redeploys it from its
/// current image. Reserved names are kept, and the image is not pulled again.
pub async fn set_env_api(
    namespace: &mut Namespace,
    host: &str,
    env: &BTreeMap<String, String>,
) -> Result<(), OnceError> {
    let previous = application(namespace, host)?.clone();
    if !previous.running {
        return Err(OnceError::ApplicationNotRunning(host.to_owned()));
    }
    if let Some(name) = env
        .keys()
        .find(|name| is_reserved_env(name, previous.is_server))
    {
        return Err(OnceError::ReservedEnvironment(name.clone()));
    }
    namespace.setup().await?;
    let mut settings = previous.settings.clone();
    settings.replace_custom_env(env, previous.is_server);
    let server_runtime = server_runtime_for(namespace, &previous).await?;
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
        None,
        server_runtime,
    )
    .await
}

pub async fn auto_update(namespace: &mut Namespace, app_name: &str) -> Result<bool, OnceError> {
    let previous = namespace
        .applications
        .iter()
        .find(|app| app.settings.name == app_name)
        .cloned()
        .ok_or_else(|| OnceError::ApplicationNotFound(app_name.to_owned()))?;
    if previous.is_server || !previous.running || !previous.settings.auto_update {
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
        Some("Updated"),
        None,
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
    settings.keys.regenerate(args.secret_key_base, args.vapid);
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
        Some(action),
        None,
    )
    .await
}

async fn deploy_with_volume(
    namespace: &mut Namespace,
    settings: super::model::AppSettings,
    volume_name: String,
    volume_created: bool,
    previous: Option<Application>,
    action: Option<&str>,
    server_runtime: Option<ServerRuntime>,
) -> Result<(), OnceError> {
    let name = settings.name.clone();
    let host = settings.host.clone();
    let container_name = format!("{}-app-{name}-{}", namespace.name, random_id());
    let config = app_container_config(namespace, &settings, &volume_name, server_runtime.as_ref())?;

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
        is_server: server_runtime.is_some(),
    };

    // Only the CLI passes an action. The API path must not write to the
    // server's output.
    let spinner =
        action.map(|_| Spinner::start(format!("Starting {host} and waiting for it to respond")));
    let deployment = async {
        namespace.engine.start_container(&container_id).await?;
        if app.is_server {
            // The public URL still routes to the current server, which is the
            // process running this update, so check the new container directly.
            let address = proxy::target_address(&app, &container_id);
            verify_readiness(&format!("http://{address}")).await?;
        }
        proxy::deploy(&*namespace, &app, &container_id).await?;
        verify_http(&app, namespace.proxy_settings.as_ref()).await
    }
    .await;
    drop(spinner);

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

    // A server app's previous container is the process handling this update, so
    // it cannot be removed from here without losing the response. The new
    // server removes superseded containers when it starts (see `server::serve`).
    if !app.is_server {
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
    }

    namespace.refresh().await?;
    if let Some(action) = action {
        println!("{action} {host}");
    }
    Ok(())
}

fn app_container_config(
    namespace: &Namespace,
    settings: &super::model::AppSettings,
    volume_name: &str,
    server_runtime: Option<&ServerRuntime>,
) -> Result<ContainerCreateBody, OnceError> {
    let mut log_config = HashMap::new();
    log_config.insert("max-size".to_owned(), "10m".to_owned());
    log_config.insert("max-file".to_owned(), "1".to_owned());
    let mut labels = HashMap::from([(ONCE_LABEL.to_owned(), serde_json::to_string(&settings)?)]);
    let mut env = settings.build_env(namespace.proxy_settings.as_ref());
    let mut mounts = vec![
        volume_mount(volume_name, "/storage"),
        volume_mount(volume_name, "/rails/storage"),
    ];
    if let Some(runtime) = server_runtime {
        labels.insert(SERVER_LABEL.to_owned(), "true".to_owned());
        env.push(format!("INO_API_KEY={}", runtime.api_key));
        mounts.push(Mount {
            typ: Some(MountType::BIND),
            source: Some("/var/run/docker.sock".to_owned()),
            target: Some("/var/run/docker.sock".to_owned()),
            ..Default::default()
        });
    }
    let cmd = server_runtime.map(|_| {
        vec![
            "ino".to_owned(),
            "once".to_owned(),
            "--namespace".to_owned(),
            namespace.name.clone(),
            "server".to_owned(),
            "serve".to_owned(),
        ]
    });

    Ok(ContainerCreateBody {
        image: Some(settings.image.clone()),
        cmd,
        env: Some(env),
        labels: Some(labels),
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
            mounts: Some(mounts),
            ..Default::default()
        }),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(
                namespace.name.clone(),
                EndpointSettings::default(),
            )])),
        }),
        ..Default::default()
    })
}

struct ServerRuntime {
    api_key: String,
}

/// The server app keeps its API key in the container environment rather than in
/// settings, so a replacement container must be given the key again.
async fn server_runtime_for(
    namespace: &Namespace,
    app: &Application,
) -> Result<Option<ServerRuntime>, OnceError> {
    if !app.is_server {
        return Ok(None);
    }
    let key = namespace
        .engine
        .container_environment(&app.container_id)
        .await?
        .into_iter()
        .find_map(|entry| entry.strip_prefix("INO_API_KEY=").map(str::to_owned))
        .filter(|key| !key.is_empty())
        .ok_or_else(|| OnceError::Io("server runtime API key is unavailable".into()))?;
    Ok(Some(ServerRuntime { api_key: key }))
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

/// Polls `{url}/up` until it succeeds or two minutes pass.
async fn verify_readiness(url: &str) -> Result<(), OnceError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| OnceError::Docker(error.to_string()))?;
    let deadline = Instant::now() + Duration::from_mins(2);

    loop {
        let last_failure = match client.get(format!("{url}/up")).send().await {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) => format!("unexpected HTTP status {}", response.status()),
            Err(error) => error.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(OnceError::Docker(format!(
                "server readiness verification failed for {url}: {last_failure}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{app_summary, image_name};
    use crate::commands::once::{
        model::{AppSettings, Keys, RegistrySettings, SmtpSettings},
        namespace::Application,
    };

    #[test]
    fn derives_once_app_base_name_from_image_reference() {
        assert_eq!(image_name("basecamp/writebook:latest"), "writebook");
        assert_eq!(image_name("registry.example.test/team/app:v1"), "app");
        assert_eq!(
            image_name("registry.example.test/team/my_app@sha256:abc"),
            "my-app"
        );
    }

    #[test]
    fn app_summaries_do_not_expose_application_secrets() {
        let app = Application {
            container_id: "container-id".into(),
            settings: AppSettings {
                name: "writer".into(),
                image: "example.test/writer:v1".into(),
                host: "writer.example.test".into(),
                env_vars: HashMap::from([("PRIVATE_TOKEN".into(), "env-secret".into())]),
                smtp: SmtpSettings {
                    password: "smtp-secret".into(),
                    ..Default::default()
                },
                keys: Keys {
                    secret_key_base: "once-key-secret".into(),
                    ..Default::default()
                },
                registry: RegistrySettings {
                    username: "registry-user".into(),
                    password: "registry-secret".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            running: true,
            created: 1,
            is_server: false,
        };

        let summary = app_summary(&app, None);
        let encoded = serde_json::to_string(&summary).unwrap();
        assert_eq!(summary.host, "writer.example.test");
        assert_eq!(summary.url.as_deref(), Some("https://writer.example.test"));
        for secret in [
            "env-secret",
            "smtp-secret",
            "once-key-secret",
            "registry-secret",
        ] {
            assert!(!encoded.contains(secret));
        }
    }
}
