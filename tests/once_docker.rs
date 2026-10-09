use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
    net::TcpListener,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use bollard::{
    Docker,
    models::{
        ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
        NetworkCreateRequest, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
        VolumeCreateRequest,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder, RemoveVolumeOptionsBuilder,
    },
};
use flate2::read::GzDecoder;
use tar::Archive;

#[test]
fn existing_once_app_can_start_stop_and_exec_without_replacement() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let docker = Docker::connect_with_local_defaults().unwrap();
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let namespace = format!("ino-test-{}-{unique}", std::process::id());
        let container_name = format!("{namespace}-app-probe-123456");
        let background = ino(&[
            "once",
            "--namespace",
            &namespace,
            "background",
            "run",
            "--once",
            "--no-self-update",
        ])
        .expect("run one background check");
        assert!(
            background.status.success(),
            "{}",
            String::from_utf8_lossy(&background.stderr)
        );
        let app_volume = format!("{namespace}-app-probe");
        docker
            .create_volume(VolumeCreateRequest {
                name: Some(app_volume.clone()),
                labels: Some(HashMap::from([("once".to_owned(), "{}".to_owned())])),
                ..Default::default()
            })
            .await
            .expect("create app data volume");
        let settings = serde_json::json!({
            "name": "probe",
            "image": "alpine:latest",
            "host": "probe.localhost"
        });
        let labels = HashMap::from([("once".to_owned(), settings.to_string())]);
        let config = ContainerCreateBody {
            image: Some("alpine:latest".to_owned()),
            cmd: Some(vec!["sleep".to_owned(), "600".to_owned()]),
            labels: Some(labels),
            ..Default::default()
        };
        let options = CreateContainerOptionsBuilder::default()
            .name(&container_name)
            .build();
        docker
            .create_container(Some(options), config)
            .await
            .expect("create Once-shaped fixture container");

        let result: Result<(), String> = async {
            let start = ino(&[
                "once",
                "--namespace",
                &namespace,
                "start",
                "probe.localhost",
            ])?;
            if !start.status.success() {
                return Err(String::from_utf8_lossy(&start.stderr).into_owned());
            }
            let inspect = docker
                .inspect_container(&container_name, None)
                .await
                .map_err(|error| error.to_string())?;
            if inspect.state.and_then(|state| state.running) != Some(true) {
                return Err("app did not start".into());
            }

            let exec = Command::new(env!("CARGO_BIN_EXE_ino"))
                .args([
                    "once",
                    "--namespace",
                    &namespace,
                    "exec",
                    "probe.localhost",
                    "sh",
                    "-c",
                    "printf stdout-message; printf stderr-message >&2; exit 7",
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|error| error.to_string())?;
            if exec.status.code() != Some(7)
                || !String::from_utf8_lossy(&exec.stdout).contains("stdout-message")
                || !String::from_utf8_lossy(&exec.stderr).contains("stderr-message")
            {
                return Err(format!(
                    "exec result was {:?}, stdout={:?}, stderr={:?}",
                    exec.status.code(),
                    String::from_utf8_lossy(&exec.stdout),
                    String::from_utf8_lossy(&exec.stderr)
                ));
            }

            let stop = ino(&["once", "--namespace", &namespace, "stop", "probe.localhost"])?;
            if !stop.status.success() {
                return Err(String::from_utf8_lossy(&stop.stderr).into_owned());
            }
            let inspect = docker
                .inspect_container(&container_name, None)
                .await
                .map_err(|error| error.to_string())?;
            if inspect.state.and_then(|state| state.running) != Some(false) {
                return Err("app did not stop".into());
            }

            let remove = ino(&[
                "once",
                "--namespace",
                &namespace,
                "remove",
                "probe.localhost",
            ])?;
            if !remove.status.success() {
                return Err(String::from_utf8_lossy(&remove.stderr).into_owned());
            }
            if docker.inspect_volume(&app_volume).await.is_err() {
                return Err("default app removal deleted the persistent volume".into());
            }
            Ok(())
        }
        .await;

        cleanup_namespace(&docker, &namespace).await;
        assert!(result.is_ok(), "lifecycle integration failed: {result:?}");
    });
}

#[test]
fn deploys_once_compatible_image_through_isolated_proxy_and_cleans_up() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let docker = Docker::connect_with_local_defaults().unwrap();
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let namespace = format!("ino-deploy-test-{}-{unique}", std::process::id());
        let proxy_name = format!("{namespace}-proxy");
        let backup_path = std::env::temp_dir().join(format!(
            "ino-backup-test-{}-{unique}.tar.gz",
            std::process::id()
        ));
        let automatic_backup_directory = std::env::temp_dir().join(format!(
            "ino-auto-backup-test-{}-{unique}",
            std::process::id()
        ));
        let ports = (0..3)
            .map(|_| TcpListener::bind(("127.0.0.1", 0)).unwrap())
            .collect::<Vec<_>>();
        let http_port = ports[0].local_addr().unwrap().port();
        let https_port = ports[1].local_addr().unwrap().port();
        let metrics_port = ports[2].local_addr().unwrap().port();

        let result: Result<(), String> = async {
            docker
                .create_network(NetworkCreateRequest {
                    name: namespace.clone(),
                    driver: Some("bridge".to_owned()),
                    ..Default::default()
                })
                .await
                .map_err(|error| error.to_string())?;
            docker
                .create_volume(VolumeCreateRequest {
                    name: Some(proxy_name.clone()),
                    ..Default::default()
                })
                .await
                .map_err(|error| error.to_string())?;

            let settings = serde_json::json!({
                "httpPort": http_port,
                "httpsPort": https_port,
                "metricsPort": metrics_port
            });
            let labels = HashMap::from([("once".to_owned(), settings.to_string())]);
            let port_bindings = HashMap::from([
                (
                    "80/tcp".to_owned(),
                    Some(vec![PortBinding {
                        host_ip: None,
                        host_port: Some(http_port.to_string()),
                    }]),
                ),
                (
                    "443/tcp".to_owned(),
                    Some(vec![PortBinding {
                        host_ip: None,
                        host_port: Some(https_port.to_string()),
                    }]),
                ),
                (
                    format!("{metrics_port}/tcp"),
                    Some(vec![PortBinding {
                        host_ip: Some("127.0.0.1".to_owned()),
                        host_port: Some(metrics_port.to_string()),
                    }]),
                ),
            ]);
            let proxy_config = ContainerCreateBody {
                image: Some("basecamp/kamal-proxy:once-01".to_owned()),
                cmd: Some(vec![
                    "kamal-proxy".to_owned(),
                    "run".to_owned(),
                    "--metrics-port".to_owned(),
                    metrics_port.to_string(),
                ]),
                labels: Some(labels),
                exposed_ports: Some(vec![
                    "80/tcp".to_owned(),
                    "443/tcp".to_owned(),
                    format!("{metrics_port}/tcp"),
                ]),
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
                        namespace.clone(),
                        EndpointSettings::default(),
                    )])),
                }),
                ..Default::default()
            };
            let create_options = CreateContainerOptionsBuilder::default()
                .name(&proxy_name)
                .build();
            let proxy = docker
                .create_container(Some(create_options), proxy_config)
                .await
                .map_err(|error| error.to_string())?;
            drop(ports);
            docker
                .start_container(&proxy.id, None)
                .await
                .map_err(|error| error.to_string())?;

            let deploy = ino(&[
                "once",
                "--namespace",
                &namespace,
                "deploy",
                "ghcr.io/basecamp/writebook:latest",
                "--host",
                "localhost",
                "--disable-tls",
                "--env",
                "CUSTOM=port-test",
                "--smtp-server",
                "smtp.example.test",
                "--smtp-port",
                "587",
                "--smtp-username",
                "mailer",
                "--smtp-password",
                "test-password",
                "--smtp-from",
                "test@example.test",
                "--cpus",
                "1",
                "--memory",
                "2048",
                "--auto-update=false",
                "--backup-path",
                automatic_backup_directory.to_str().unwrap(),
                "--auto-backup",
            ])?;
            if !deploy.status.success() {
                return Err(format!(
                    "deploy failed: {}",
                    String::from_utf8_lossy(&deploy.stderr)
                ));
            }
            let list = ino(&["once", "--namespace", &namespace, "list"])?;
            if !list.status.success()
                || !String::from_utf8_lossy(&list.stdout).contains("localhost (running)")
            {
                return Err(format!(
                    "deployed app not listed: {}",
                    String::from_utf8_lossy(&list.stdout)
                ));
            }

            let containers = docker
                .list_containers(Some(
                    bollard::query_parameters::ListContainersOptionsBuilder::default()
                        .all(true)
                        .build(),
                ))
                .await
                .map_err(|error| error.to_string())?;
            let settings = containers
                .iter()
                .filter_map(|container| container.labels.as_ref())
                .find_map(|labels| {
                    labels
                        .get("once")
                        .and_then(|label| serde_json::from_str::<serde_json::Value>(label).ok())
                        .filter(|value| value["host"] == "localhost")
                })
                .ok_or_else(|| "deployed app settings label not found".to_owned())?;
            if settings["env"]["CUSTOM"] != "port-test"
                || settings["smtp"]["server"] != "smtp.example.test"
                || settings["smtp"]["port"] != "587"
                || settings["resources"]["cpus"] != 1
                || settings["resources"]["memoryMB"] != 2048
                || settings["autoUpdate"] != false
                || settings["backup"]["path"]
                    != automatic_backup_directory.to_string_lossy().as_ref()
                || settings["backup"]["autoBackup"] != true
            {
                return Err(format!(
                    "deployment settings were not preserved: {settings}"
                ));
            }
            let original_app_name = settings["name"]
                .as_str()
                .ok_or_else(|| "missing app name in settings".to_owned())?
                .to_owned();
            let backup = ino(&[
                "once",
                "--namespace",
                &namespace,
                "backup",
                "localhost",
                backup_path.to_str().unwrap(),
            ])?;
            if !backup.status.success() {
                return Err(format!(
                    "backup failed: {}",
                    String::from_utf8_lossy(&backup.stderr)
                ));
            }
            let archive_file = File::open(&backup_path).map_err(|error| error.to_string())?;
            let mut archive = Archive::new(GzDecoder::new(archive_file));
            let mut entries = Vec::new();
            let mut archived_app_settings = None;
            for entry in archive.entries().map_err(|error| error.to_string())? {
                let mut entry = entry.map_err(|error| error.to_string())?;
                let path = entry
                    .path()
                    .map_err(|error| error.to_string())?
                    .to_string_lossy()
                    .into_owned();
                if path == "once.application.json" {
                    let mut contents = String::new();
                    entry
                        .read_to_string(&mut contents)
                        .map_err(|error| error.to_string())?;
                    archived_app_settings =
                        serde_json::from_str::<serde_json::Value>(&contents).ok();
                }
                entries.push(path);
            }
            if !entries.iter().any(|path| path == "once.volume.json")
                || !entries.iter().any(|path| path == "data")
                || archived_app_settings
                    .as_ref()
                    .is_none_or(|value| value["host"] != "localhost")
            {
                return Err(format!(
                    "backup archive entries were incomplete: {entries:?}"
                ));
            }

            let remove = ino(&["once", "--namespace", &namespace, "remove", "localhost"])?;
            if !remove.status.success() {
                return Err(format!(
                    "remove before restore failed: {}",
                    String::from_utf8_lossy(&remove.stderr)
                ));
            }
            let old_volume = format!("{namespace}-app-{original_app_name}");
            if docker.inspect_volume(&old_volume).await.is_err() {
                return Err("removing app without --remove-data lost its volume".into());
            }
            docker
                .remove_volume(
                    &old_volume,
                    Some(RemoveVolumeOptionsBuilder::default().force(true).build()),
                )
                .await
                .map_err(|error| error.to_string())?;

            let restore = ino(&[
                "once",
                "--namespace",
                &namespace,
                "restore",
                backup_path.to_str().unwrap(),
            ])?;
            if !restore.status.success() {
                return Err(format!(
                    "restore failed: {}",
                    String::from_utf8_lossy(&restore.stderr)
                ));
            }
            let list = ino(&["once", "--namespace", &namespace, "list"])?;
            if !list.status.success()
                || !String::from_utf8_lossy(&list.stdout).contains("localhost (running)")
            {
                return Err(format!(
                    "restored app not listed: {}",
                    String::from_utf8_lossy(&list.stdout)
                ));
            }

            let update = ino(&[
                "once",
                "--namespace",
                &namespace,
                "update",
                "localhost",
                "--smtp-from",
                "updated@example.test",
                "--auto-update=true",
            ])?;
            if !update.status.success() {
                return Err(format!(
                    "update failed: {}",
                    String::from_utf8_lossy(&update.stderr)
                ));
            }
            let updated_list = ino(&["once", "--namespace", &namespace, "list"])?;
            if !updated_list.status.success()
                || !String::from_utf8_lossy(&updated_list.stdout).contains("localhost (running)")
            {
                return Err("updated app was not discoverable".into());
            }
            let updated_containers = docker
                .list_containers(Some(
                    bollard::query_parameters::ListContainersOptionsBuilder::default()
                        .all(true)
                        .build(),
                ))
                .await
                .map_err(|error| error.to_string())?;
            let updated_settings = updated_containers
                .iter()
                .filter_map(|container| container.labels.as_ref())
                .find_map(|labels| {
                    labels
                        .get("once")
                        .and_then(|label| serde_json::from_str::<serde_json::Value>(label).ok())
                        .filter(|value| value["host"] == "localhost")
                })
                .ok_or_else(|| "updated settings label not found".to_owned())?;
            if updated_settings["smtp"]["from"] != "updated@example.test"
                || updated_settings["autoUpdate"] != true
            {
                return Err(format!(
                    "update settings were not applied: {updated_settings}"
                ));
            }
            let updated_name = updated_settings["name"]
                .as_str()
                .ok_or_else(|| "updated app name missing".to_owned())?
                .to_owned();
            let app_prefix = format!("{namespace}-app-{updated_name}-");
            let app_containers = updated_containers
                .iter()
                .filter(|container| {
                    container.names.as_ref().is_some_and(|names| {
                        names
                            .iter()
                            .any(|name| name.trim_start_matches('/').starts_with(&app_prefix))
                    })
                })
                .count();
            if app_containers != 1 {
                return Err(format!("update left {app_containers} app containers"));
            }
            let updated_volume = format!("{namespace}-app-{updated_name}");
            if docker.inspect_volume(&updated_volume).await.is_err() {
                return Err("update did not preserve the app data volume".into());
            }

            let old_vapid_public = updated_settings["keys"]["vapidPublicKey"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let reset = ino(&[
                "once",
                "--namespace",
                &namespace,
                "keys",
                "reset",
                "localhost",
                "--vapid",
            ])?;
            if !reset.status.success() {
                return Err(format!(
                    "key reset failed: {}",
                    String::from_utf8_lossy(&reset.stderr)
                ));
            }
            let reset_settings = app_settings_for_host(&docker, "localhost").await?;
            if reset_settings["keys"]["vapidPublicKey"] == old_vapid_public {
                return Err("VAPID reset did not change the public key".into());
            }
            let vapid_private = reset_settings["keys"]["vapidPrivateKey"]
                .as_str()
                .ok_or_else(|| "reset VAPID private key missing".to_owned())?;
            let set_vapid_arg = format!("--vapid={vapid_private}");
            let set = ino(&[
                "once",
                "--namespace",
                &namespace,
                "keys",
                "set",
                "localhost",
                "--secret-key-base",
                "replacement-secret-key-base",
                &set_vapid_arg,
            ])?;
            if !set.status.success() {
                return Err(format!(
                    "key set failed: {}",
                    String::from_utf8_lossy(&set.stderr)
                ));
            }
            let set_settings = app_settings_for_host(&docker, "localhost").await?;
            if set_settings["keys"]["secretKeyBase"] != "replacement-secret-key-base"
                || set_settings["keys"]["vapidPrivateKey"] != vapid_private
            {
                return Err("key set did not persist the requested key values".into());
            }

            std::fs::create_dir_all(&automatic_backup_directory)
                .map_err(|error| error.to_string())?;
            let background = ino(&[
                "once",
                "--namespace",
                &namespace,
                "background",
                "run",
                "--once",
                "--no-self-update",
            ])?;
            if !background.status.success() {
                return Err(format!(
                    "background check failed: {}",
                    String::from_utf8_lossy(&background.stderr)
                ));
            }
            if std::fs::read_dir(&automatic_backup_directory)
                .map_err(|error| error.to_string())?
                .next()
                .is_none()
            {
                return Err("background check did not create an automatic backup".into());
            }

            let state_options =
                bollard::query_parameters::DownloadFromContainerOptionsBuilder::default()
                    .path("/home/kamal-proxy/.config/kamal-proxy/once-state.json")
                    .build();
            let mut state_stream = docker.download_from_container(&proxy_name, Some(state_options));
            let mut state_tar = Vec::new();
            use futures_util::StreamExt;
            while let Some(chunk) = state_stream.next().await {
                state_tar.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
            }
            let mut state_archive = tar::Archive::new(Cursor::new(state_tar));
            let mut state_json = String::new();
            for entry in state_archive.entries().map_err(|error| error.to_string())? {
                let mut entry = entry.map_err(|error| error.to_string())?;
                if entry
                    .path()
                    .map_err(|error| error.to_string())?
                    .to_string_lossy()
                    == "once-state.json"
                {
                    entry
                        .read_to_string(&mut state_json)
                        .map_err(|error| error.to_string())?;
                }
            }
            let state: serde_json::Value =
                serde_json::from_str(&state_json).map_err(|error| error.to_string())?;
            if state["apps"][updated_name.as_str()]["lastBackup"]["at"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
                || state["apps"][updated_name.as_str()]["lastUpdate"]["at"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
            {
                return Err(format!(
                    "operation history missing from Once state: {state}"
                ));
            }

            let teardown = ino(&[
                "once",
                "--namespace",
                &namespace,
                "teardown",
                "--remove-data",
            ])?;
            if !teardown.status.success() {
                return Err(format!(
                    "teardown failed: {}",
                    String::from_utf8_lossy(&teardown.stderr)
                ));
            }
            let containers = docker
                .list_containers(Some(
                    bollard::query_parameters::ListContainersOptionsBuilder::default()
                        .all(true)
                        .build(),
                ))
                .await
                .map_err(|error| error.to_string())?;
            if containers.iter().any(|container| {
                container.names.as_ref().is_some_and(|names| {
                    names.iter().any(|name| {
                        name.trim_start_matches('/')
                            .starts_with(&format!("{namespace}-"))
                    })
                })
            }) {
                return Err("teardown left namespace containers behind".into());
            }
            let volumes = docker
                .list_volumes(Some(
                    bollard::query_parameters::ListVolumesOptionsBuilder::default().build(),
                ))
                .await
                .map_err(|error| error.to_string())?;
            if volumes
                .volumes
                .unwrap_or_default()
                .iter()
                .any(|volume| volume.name.starts_with(&format!("{namespace}-")))
            {
                return Err("teardown with --remove-data left namespace volumes behind".into());
            }
            Ok(())
        }
        .await;

        cleanup_namespace(&docker, &namespace).await;
        let _ = std::fs::remove_file(&backup_path);
        let _ = std::fs::remove_dir_all(&automatic_backup_directory);
        assert!(result.is_ok(), "deployment integration failed: {result:?}");
    });
}

async fn cleanup_namespace(docker: &Docker, namespace: &str) {
    let containers = docker
        .list_containers(Some(
            bollard::query_parameters::ListContainersOptionsBuilder::default()
                .all(true)
                .build(),
        ))
        .await
        .unwrap_or_default();
    for container in containers {
        let Some(names) = container.names else {
            continue;
        };
        if names.iter().any(|name| {
            name.trim_start_matches('/')
                .starts_with(&format!("{namespace}-"))
        }) && let Some(id) = container.id
        {
            let _ = docker
                .remove_container(
                    &id,
                    Some(RemoveContainerOptionsBuilder::default().force(true).build()),
                )
                .await;
        }
    }

    if let Ok(volumes) = docker
        .list_volumes(Some(
            bollard::query_parameters::ListVolumesOptionsBuilder::default().build(),
        ))
        .await
    {
        for volume in volumes.volumes.unwrap_or_default() {
            if volume.name.starts_with(&format!("{namespace}-")) {
                let _ = docker
                    .remove_volume(
                        &volume.name,
                        Some(RemoveVolumeOptionsBuilder::default().force(true).build()),
                    )
                    .await;
            }
        }
    }
    let _ = docker.remove_network(namespace).await;
}

async fn app_settings_for_host(docker: &Docker, host: &str) -> Result<serde_json::Value, String> {
    let containers = docker
        .list_containers(Some(
            bollard::query_parameters::ListContainersOptionsBuilder::default()
                .all(true)
                .build(),
        ))
        .await
        .map_err(|error| error.to_string())?;
    containers
        .iter()
        .filter_map(|container| container.labels.as_ref())
        .find_map(|labels| {
            labels
                .get("once")
                .and_then(|label| serde_json::from_str::<serde_json::Value>(label).ok())
                .filter(|value| value["host"] == host)
        })
        .ok_or_else(|| format!("no app metadata found for host {host}"))
}

fn ino(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())
}
