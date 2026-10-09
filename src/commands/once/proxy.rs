use std::{
    collections::HashMap,
    io::{Seek, SeekFrom},
};

use bollard::models::{
    ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
    NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};

use super::{
    error::OnceError,
    model::{ONCE_LABEL, OnceState, ProxySettings},
    namespace::{Application, Namespace},
};

const PROXY_IMAGE: &str = "basecamp/kamal-proxy:once-01";
const STATE_DIRECTORY: &str = "/home/kamal-proxy/.config/kamal-proxy";
const STATE_FILE: &str = "once-state.json";

pub async fn boot(namespace: &mut Namespace) -> Result<(), OnceError> {
    let proxy_name = format!("{}-proxy", namespace.name);
    if let Some(container) =
        namespace
            .engine
            .list_containers()
            .await?
            .into_iter()
            .find(|container| {
                container
                    .names
                    .iter()
                    .any(|name| name.trim_start_matches('/') == proxy_name)
            })
    {
        if container.state != "running" {
            namespace.engine.start_container(&container.id).await?;
        }
        namespace.proxy_settings = match container.labels.get(ONCE_LABEL) {
            Some(label) if !label.is_empty() => Some(serde_json::from_str(label)?),
            _ => Some(ProxySettings::once_defaults()),
        };
        return Ok(());
    }

    let settings = ProxySettings::once_defaults();
    namespace.engine.pull_image(PROXY_IMAGE).await?;
    namespace
        .engine
        .ensure_volume(&proxy_name, HashMap::new())
        .await?;

    let labels = HashMap::from([(ONCE_LABEL.to_owned(), serde_json::to_string(&settings)?)]);
    let exposed_ports = vec![
        "80/tcp".to_owned(),
        "443/tcp".to_owned(),
        format!("{}/tcp", settings.metrics_port),
    ];
    let mut port_bindings = HashMap::new();
    port_bindings.insert(
        "80/tcp".to_owned(),
        Some(vec![PortBinding {
            host_ip: None,
            host_port: Some(settings.http_port.to_string()),
        }]),
    );
    port_bindings.insert(
        "443/tcp".to_owned(),
        Some(vec![PortBinding {
            host_ip: None,
            host_port: Some(settings.https_port.to_string()),
        }]),
    );
    port_bindings.insert(
        format!("{}/tcp", settings.metrics_port),
        Some(vec![PortBinding {
            host_ip: Some("127.0.0.1".to_owned()),
            host_port: Some(settings.metrics_port.to_string()),
        }]),
    );

    let config = ContainerCreateBody {
        image: Some(PROXY_IMAGE.to_owned()),
        cmd: Some(vec![
            "kamal-proxy".to_owned(),
            "run".to_owned(),
            "--metrics-port".to_owned(),
            settings.metrics_port.to_string(),
        ]),
        labels: Some(labels),
        exposed_ports: Some(exposed_ports),
        host_config: Some(HostConfig {
            port_bindings: Some(port_bindings),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::ALWAYS),
                maximum_retry_count: None,
            }),
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".to_owned()),
                config: Some(HashMap::from([
                    ("max-size".to_owned(), "10m".to_owned()),
                    ("max-file".to_owned(), "1".to_owned()),
                ])),
            }),
            mounts: Some(vec![Mount {
                typ: Some(MountType::VOLUME),
                source: Some(proxy_name.clone()),
                target: Some("/home/kamal-proxy/.config/kamal-proxy".to_owned()),
                ..Default::default()
            }]),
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

    let id = namespace
        .engine
        .create_container(&proxy_name, config)
        .await?;
    if let Err(error) = namespace.engine.start_container(&id).await {
        let _ = namespace.engine.remove_container(&id).await;
        return Err(error);
    }
    namespace.proxy_settings = Some(settings);
    Ok(())
}

pub async fn deploy(
    namespace: &Namespace,
    app: &Application,
    target: &str,
) -> Result<(), OnceError> {
    let short_id = target.chars().take(12).collect::<String>();
    let port = if app.is_server {
        app.settings
            .env_vars
            .get("PORT")
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 80)
    } else {
        None
    };
    let proxy_target = port.map_or(short_id.clone(), |port| format!("{short_id}:{port}"));
    let mut command = vec![
        "kamal-proxy".to_owned(),
        "deploy".to_owned(),
        app.settings.name.clone(),
        "--target".to_owned(),
        proxy_target,
        "--deploy-timeout".to_owned(),
        "120s".to_owned(),
    ];
    if !app.settings.host.is_empty() {
        command.push("--host".to_owned());
        command.push(app.settings.host.clone());
    }
    if app.settings.tls_enabled() {
        command.push("--tls".to_owned());
    }

    let proxy_container = format!("{}-proxy", namespace.name);
    let (exit_code, output) = namespace
        .engine
        .exec_capture(&proxy_container, &command)
        .await?;
    if exit_code != 0 {
        return Err(OnceError::Docker(format!(
            "proxy deploy exited with status {exit_code}: {output}"
        )));
    }
    Ok(())
}

pub async fn remove(namespace: &Namespace, app_name: &str) -> Result<(), OnceError> {
    let proxy_container = format!("{}-proxy", namespace.name);
    let command = vec![
        "kamal-proxy".to_owned(),
        "remove".to_owned(),
        app_name.to_owned(),
    ];
    let (exit_code, output) = namespace
        .engine
        .exec_capture(&proxy_container, &command)
        .await?;
    if exit_code != 0 {
        return Err(OnceError::Docker(format!(
            "proxy remove exited with status {exit_code}: {output}"
        )));
    }
    Ok(())
}

pub async fn load_state(namespace: &Namespace) -> Result<OnceState, OnceError> {
    let proxy_container = format!("{}-proxy", namespace.name);
    let state_path = format!("{STATE_DIRECTORY}/{STATE_FILE}");
    if !namespace
        .engine
        .container_path_exists(&proxy_container, &state_path)
        .await?
    {
        return Ok(OnceState::default());
    }
    let mut archive_data = tempfile::tempfile()?;
    namespace
        .engine
        .download_container_path(&proxy_container, &state_path, &mut archive_data)
        .await?;
    archive_data.seek(SeekFrom::Start(0))?;
    let mut archive = tar::Archive::new(archive_data);
    let entry = archive
        .entries()?
        .next()
        .ok_or_else(|| OnceError::InvalidMetadata("proxy state archive is empty".into()))??;
    Ok(serde_json::from_reader(entry)?)
}

pub async fn save_state(namespace: &Namespace, state: &OnceState) -> Result<(), OnceError> {
    let mut archive_data = tempfile::tempfile()?;
    {
        let data = serde_json::to_vec_pretty(state)?;
        let mut archive = tar::Builder::new(&mut archive_data);
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append_data(&mut header, STATE_FILE, data.as_slice())?;
        archive.finish()?;
    }
    archive_data.seek(SeekFrom::Start(0))?;
    namespace
        .engine
        .upload_archive_to_container(
            &format!("{}-proxy", namespace.name),
            STATE_DIRECTORY,
            archive_data,
        )
        .await
}
