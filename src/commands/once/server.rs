mod api;

use std::{net::SocketAddr, sync::Arc};

use super::{
    cli::ServerSetupArgs, docker::DockerEngine, error::OnceError, namespace::Namespace, operations,
    proxy,
};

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
    let server_app = namespace
        .applications
        .iter()
        .find(|app| app.is_server)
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

    let route = {
        let namespace = namespace.lock().await;
        proxy::deploy(&namespace, &server_app, &server_app.container_id).await
    };
    if let Err(error) = route {
        server_handle.stop(true).await;
        let _ = server_task.await;
        return Err(error);
    }

    server_task
        .await
        .map_err(|error| OnceError::Io(format!("Actix Web server task failed: {error}")))?
        .map_err(|error| OnceError::Io(format!("running Actix Web server: {error}")))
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
