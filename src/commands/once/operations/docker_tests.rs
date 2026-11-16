//! Real-Docker checks for the environment API. Each run gets its own namespace
//! and proxy on random host ports, and removes everything it created.

use std::{
    collections::{BTreeMap, HashMap},
    net::TcpListener,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use bollard::{
    Docker,
    models::{
        ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountType, NetworkingConfig,
        PortBinding, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, ListContainersOptionsBuilder, ListVolumesOptionsBuilder,
        RemoveContainerOptionsBuilder, RemoveVolumeOptionsBuilder,
    },
};

use super::{app_environment, deploy_api, set_env_api};
use crate::commands::once::{
    cli::SettingsFlags,
    docker::DockerEngine,
    error::OnceError,
    model::{ONCE_LABEL, ProxySettings},
    namespace::Namespace,
};

const APP_IMAGE: &str = "ghcr.io/basecamp/writebook:latest";
const APP_HOST: &str = "localhost";

#[tokio::test]
async fn environment_changes_redeploy_with_only_the_requested_variables() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let namespace = format!("ino-env-test-{}-{unique}", std::process::id());
    let docker = Docker::connect_with_local_defaults().unwrap();
    let engine = Arc::new(DockerEngine::connect().unwrap());

    let listeners = (0..3)
        .map(|_| TcpListener::bind(("127.0.0.1", 0)).unwrap())
        .collect::<Vec<_>>();
    let ports = listeners
        .iter()
        .map(|listener| listener.local_addr().unwrap().port())
        .collect::<Vec<_>>();
    drop(listeners);

    engine.ensure_network(&namespace).await.unwrap();
    create_isolated_proxy(&docker, &engine, &namespace, [ports[0], ports[1], ports[2]]).await;

    let outcome = exercise_environment(engine.clone(), namespace.clone()).await;
    cleanup(&docker, &engine, &namespace).await;
    outcome.expect("environment API should work against real Docker");
}

async fn exercise_environment(engine: Arc<DockerEngine>, namespace: String) -> Result<(), String> {
    let map_error = |error: OnceError| error.to_string();
    let mut namespace = Namespace::restore(engine.clone(), namespace)
        .await
        .map_err(map_error)?;
    namespace.setup().await.map_err(map_error)?;

    let flags = SettingsFlags {
        host: Some(APP_HOST.to_owned()),
        disable_tls: Some(true),
        env: Some(vec!["MODE=one".to_owned(), "NOTE=first".to_owned()]),
        ..Default::default()
    };
    deploy_api(&mut namespace, APP_IMAGE, &flags)
        .await
        .map_err(map_error)?;
    namespace.refresh().await.map_err(map_error)?;
    let deployed = app_environment(&namespace, APP_HOST).map_err(map_error)?;
    expect_eq(
        &deployed.env,
        &env_of(&[("MODE", "one"), ("NOTE", "first")]),
        "deployed variables",
    )?;
    let first_container = container_id(&namespace)?;

    let replacement = env_of(&[("MODE", "two"), ("API_TOKEN", "abc")]);
    set_env_api(&mut namespace, APP_HOST, &replacement)
        .await
        .map_err(map_error)?;
    namespace.refresh().await.map_err(map_error)?;
    let current = app_environment(&namespace, APP_HOST).map_err(map_error)?;
    expect_eq(&current.env, &replacement, "saved variables")?;
    let redeployed = container_id(&namespace)?;
    if redeployed == first_container {
        return Err("setting variables should redeploy the app in a new container".to_owned());
    }
    let runtime = engine
        .container_environment(&redeployed)
        .await
        .map_err(map_error)?;
    if !runtime.iter().any(|entry| entry == "MODE=two")
        || runtime.iter().any(|entry| entry == "NOTE=first")
    {
        return Err(format!(
            "container environment was not replaced: {runtime:?}"
        ));
    }
    if !runtime
        .iter()
        .any(|entry| entry.starts_with("SECRET_KEY_BASE="))
    {
        return Err("Once-managed SECRET_KEY_BASE should still be in the container".to_owned());
    }
    if !namespace
        .applications
        .iter()
        .any(|app| app.settings.host == APP_HOST && app.running)
    {
        return Err("the redeployed app should be running".to_owned());
    }

    let reserved = set_env_api(
        &mut namespace,
        APP_HOST,
        &env_of(&[("SECRET_KEY_BASE", "override")]),
    )
    .await;
    if !matches!(reserved, Err(OnceError::ReservedEnvironment(_))) {
        return Err(format!(
            "reserved names should be refused, got {reserved:?}"
        ));
    }
    namespace.refresh().await.map_err(map_error)?;
    if container_id(&namespace)? != redeployed {
        return Err("a refused change should leave the container alone".to_owned());
    }

    engine
        .stop_container(&redeployed)
        .await
        .map_err(map_error)?;
    namespace.refresh().await.map_err(map_error)?;
    let stopped = set_env_api(&mut namespace, APP_HOST, &env_of(&[("MODE", "three")])).await;
    if !matches!(stopped, Err(OnceError::ApplicationNotRunning(_))) {
        return Err(format!(
            "a stopped app should refuse changes, got {stopped:?}"
        ));
    }
    Ok(())
}

fn container_id(namespace: &Namespace) -> Result<String, String> {
    namespace
        .applications
        .iter()
        .find(|app| app.settings.host == APP_HOST)
        .map(|app| app.container_id.clone())
        .ok_or_else(|| "deployed app was not found".to_owned())
}

fn env_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn expect_eq(
    actual: &BTreeMap<String, String>,
    expected: &BTreeMap<String, String>,
    what: &str,
) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "unexpected {what}: {actual:?}, wanted {expected:?}"
        ))
    }
}

/// Starts a kamal-proxy whose labels point at the test ports, so `Namespace::setup`
/// reuses it instead of binding the host's ports 80 and 443.
#[allow(clippy::similar_names)]
async fn create_isolated_proxy(
    docker: &Docker,
    engine: &DockerEngine,
    namespace: &str,
    [http_port, https_port, metrics_port]: [u16; 3],
) {
    let proxy_name = format!("{namespace}-proxy");
    engine
        .ensure_volume(&proxy_name, HashMap::new())
        .await
        .unwrap();
    let settings = ProxySettings {
        http_port,
        https_port,
        metrics_port,
    };
    let binding = |host_port: u16, host_ip: Option<&str>| {
        Some(vec![PortBinding {
            host_ip: host_ip.map(str::to_owned),
            host_port: Some(host_port.to_string()),
        }])
    };
    let config = ContainerCreateBody {
        image: Some("basecamp/kamal-proxy:once-01".to_owned()),
        cmd: Some(vec![
            "kamal-proxy".to_owned(),
            "run".to_owned(),
            "--metrics-port".to_owned(),
            metrics_port.to_string(),
        ]),
        labels: Some(HashMap::from([(
            ONCE_LABEL.to_owned(),
            serde_json::to_string(&settings).unwrap(),
        )])),
        exposed_ports: Some(vec![
            "80/tcp".to_owned(),
            "443/tcp".to_owned(),
            format!("{metrics_port}/tcp"),
        ]),
        host_config: Some(HostConfig {
            port_bindings: Some(HashMap::from([
                ("80/tcp".to_owned(), binding(http_port, None)),
                ("443/tcp".to_owned(), binding(https_port, None)),
                (
                    format!("{metrics_port}/tcp"),
                    binding(metrics_port, Some("127.0.0.1")),
                ),
            ])),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::ALWAYS),
                maximum_retry_count: None,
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
                namespace.to_owned(),
                EndpointSettings::default(),
            )])),
        }),
        ..Default::default()
    };
    let options = CreateContainerOptionsBuilder::default()
        .name(&proxy_name)
        .build();
    let created = docker
        .create_container(Some(options), config)
        .await
        .expect("create isolated proxy");
    docker
        .start_container(&created.id, None)
        .await
        .expect("start isolated proxy");
}

async fn cleanup(docker: &Docker, engine: &DockerEngine, namespace: &str) {
    let containers = docker
        .list_containers(Some(
            ListContainersOptionsBuilder::default().all(true).build(),
        ))
        .await
        .unwrap_or_default();
    for container in containers {
        let belongs = container.names.unwrap_or_default().iter().any(|name| {
            name.trim_start_matches('/')
                .starts_with(&format!("{namespace}-"))
        });
        if let Some(id) = container.id.filter(|_| belongs) {
            let options = RemoveContainerOptionsBuilder::default().force(true).build();
            let _ = docker.remove_container(&id, Some(options)).await;
        }
    }
    // App volumes carry the random suffix Ino gives each app name, so match by prefix.
    if let Ok(response) = docker
        .list_volumes(Some(ListVolumesOptionsBuilder::default().build()))
        .await
    {
        for volume in response.volumes.unwrap_or_default() {
            if volume.name.starts_with(&format!("{namespace}-")) {
                let options = RemoveVolumeOptionsBuilder::default().force(true).build();
                let _ = docker.remove_volume(&volume.name, Some(options)).await;
            }
        }
    }
    let _ = engine.remove_network(namespace).await;
}
