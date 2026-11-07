mod api;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use super::{
    cli::ServerSetupArgs,
    docker::DockerEngine,
    error::OnceError,
    namespace::{Application, Namespace},
    operations, proxy,
};

/// How long a superseded server keeps running after its replacement is routed.
const SUPERSEDED_GRACE: Duration = Duration::from_secs(15);

pub async fn setup(namespace: &mut Namespace, args: ServerSetupArgs) -> Result<(), OnceError> {
    validate_host(&args.host)?;
    if args.port == 0 {
        return Err(OnceError::Io(
            "server port must be between 1 and 65535".into(),
        ));
    }
    let version = args
        .version
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    validate_image_tag(&version)?;
    let api_key = required_api_key()?;
    let image = format!("silenloc/ino:{version}");

    operations::setup_server(namespace, &image, &args.host, args.port, &api_key).await
}

pub async fn serve(namespace_name: String) -> Result<(), OnceError> {
    let api_key = required_api_key()?;
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "80".to_owned())
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| OnceError::Io("PORT must be an integer between 1 and 65535".into()))?;

    let engine = Arc::new(DockerEngine::connect()?);
    let mut namespace = Namespace::restore(engine, namespace_name).await?;
    namespace.setup().await?;
    // Docker sets the hostname to this container's short id. During an update
    // both the old and new server containers exist, so match on it rather than
    // taking the first server app.
    let hostname = std::env::var("HOSTNAME").unwrap_or_default();
    let server_apps = || namespace.applications.iter().filter(|app| app.is_server);
    let server_app = server_apps()
        .find(|app| !hostname.is_empty() && app.container_id.starts_with(&hostname))
        .or_else(|| server_apps().next())
        .ok_or_else(|| {
            OnceError::Io("no configured Ino server app found in this namespace".into())
        })?
        .clone();
    let namespace = Arc::new(tokio::sync::Mutex::new(namespace));
    let app_manager = Arc::new(api::NamespaceManager::new(namespace.clone()));
    let state = api::ApiState::new(api_key, app_manager);
    let address = SocketAddr::from(([0, 0, 0, 0], port));
    let http_server = api::bind_http(address, state)
        .map_err(|error| OnceError::Io(format!("binding Actix Web server: {error}")))?;
    let server_handle = http_server.handle();
    let server_task = actix_web::rt::spawn(http_server);

    let (route, engine, namespace_name) = {
        let namespace = namespace.lock().await;
        let route = proxy::deploy(&namespace, &server_app, &server_app.container_id).await;
        (route, namespace.engine.clone(), namespace.name.clone())
    };
    if let Err(error) = route {
        server_handle.stop(true).await;
        let _ = server_task.await;
        return Err(error);
    }
    // The previous server may still be answering the update request that
    // started this container. Give that response time to go out first.
    let superseded_app = server_app.clone();
    actix_web::rt::spawn(async move {
        tokio::time::sleep(SUPERSEDED_GRACE).await;
        remove_superseded_servers(&engine, &namespace_name, &superseded_app).await;
    });

    server_task
        .await
        .map_err(|error| OnceError::Io(format!("Actix Web server task failed: {error}")))?
        .map_err(|error| OnceError::Io(format!("running Actix Web server: {error}")))
}

/// Removes the previous server containers of this namespace once this one is
/// routed. Failures are logged rather than failing startup, because the new
/// server is already serving traffic.
async fn remove_superseded_servers(
    engine: &DockerEngine,
    namespace_name: &str,
    server_app: &Application,
) {
    let prefix = format!("{namespace_name}-app-{}-", server_app.settings.name);
    let containers = match engine.list_containers().await {
        Ok(containers) => containers,
        Err(error) => {
            eprintln!("ino: listing superseded server containers: {error}");
            return;
        }
    };
    for old in containers {
        let is_previous = old.id != server_app.container_id
            && old
                .names
                .iter()
                .any(|name| name.trim_start_matches('/').starts_with(&prefix));
        if is_previous && let Err(error) = engine.remove_container(&old.id).await {
            eprintln!(
                "ino: removing superseded server container {}: {error}",
                old.id
            );
        }
    }
}

fn required_api_key() -> Result<String, OnceError> {
    std::env::var("INO_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| OnceError::Io("INO_API_KEY must be set to a non-empty value".into()))
}

fn validate_host(host: &str) -> Result<(), OnceError> {
    let valid = host.len() <= 253
        && !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if !valid {
        return Err(OnceError::Io(format!("invalid server hostname {host:?}")));
    }
    Ok(())
}

fn validate_image_tag(tag: &str) -> Result<(), OnceError> {
    let valid = !tag.is_empty()
        && tag.len() <= 128
        && tag
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if !valid {
        return Err(OnceError::Io("invalid server image version tag".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_host, validate_image_tag};

    #[test]
    fn validates_public_hosts_and_image_tags() {
        assert!(validate_host("ino.example.com").is_ok());
        assert!(validate_host("ino.localhost").is_ok());
        assert!(validate_host("bad host").is_err());
        assert!(validate_host("-bad.example.com").is_err());
        assert!(validate_image_tag("0.5.0").is_ok());
        assert!(validate_image_tag("v1_2-test").is_ok());
        assert!(validate_image_tag("../../latest").is_err());
    }
}
