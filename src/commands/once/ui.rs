//! Local console for managing apps on a remote Ino server.
//!
//! The console serves one page on 127.0.0.1 and forwards `/up` and `/api/v1`
//! requests to the server. The bearer key is added here, so it never reaches
//! the browser. Git deploys under `/_console/jobs` run on this machine: they
//! clone the repository and run the `ino` release in the clone, with progress
//! events the page polls for. Requests must use a loopback Host header and, when a browser sends
//! an Origin, the console's own origin. That keeps other local origins, DNS
//! rebinding and other websites out without a per-run token.

mod jobs;
mod repos;
mod service;

use std::{
    net::SocketAddr,
    process::{Command, Stdio},
    time::Duration,
};

use super::{
    cli::{ServerUiArgs, UiCommand},
    error::OnceError,
    remote,
};
use crate::commands::release;
use actix_web::{
    App, Error, HttpRequest, HttpResponse, HttpServer,
    body::{EitherBody, MessageBody},
    dev::{ServiceRequest, ServiceResponse},
    http::header,
    middleware::{self, Next},
    web,
};

const INDEX_HTML: &str = include_str!("ui/index.html");
const STYLESHEET: &str = include_str!("ui/app.css");
const SCRIPT: &str = include_str!("ui/app.js");
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
     frame-ancestors 'none'";
/// Long enough for `exec` commands; the server bounds their output itself.
const UPSTREAM_TIMEOUT: Duration = Duration::from_mins(3);

pub fn run(command: UiCommand) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        UiCommand::Start(args) => service::start(&args),
        UiCommand::Stop => service::stop(),
        UiCommand::Run(args) => run_foreground(&args),
    }
}

fn run_foreground(args: &ServerUiArgs) -> Result<(), Box<dyn std::error::Error>> {
    let open = !args.no_open;
    let (server, api_key) = prepare(args)?;
    actix_web::rt::System::new().block_on(serve(server, api_key, args.port, open))?;
    Ok(())
}

/// Checks the console settings and reads the server and key it manages.
fn prepare(args: &ServerUiArgs) -> Result<(reqwest::Url, String), Box<dyn std::error::Error>> {
    if args.port == 0 {
        return Err("console port must be between 1 and 65535".into());
    }
    let server = resolve_server(args.server.clone(), std::env::var("INO_SERVER_URL").ok())
        .ok_or("pass --server or set INO_SERVER_URL to the Ino server URL")?;
    let server = release::parse_deployment_server(&server)?;
    let api_key = remote::read_api_key()?;
    Ok((server, api_key))
}

/// The flag wins; `INO_SERVER_URL` is used when the flag is absent or blank.
fn resolve_server(flag: Option<String>, env: Option<String>) -> Option<String> {
    flag.filter(|value| !value.trim().is_empty())
        .or_else(|| env.filter(|value| !value.trim().is_empty()))
}

struct ConsoleState {
    server: reqwest::Url,
    api_key: String,
    port: u16,
    client: reqwest::Client,
    /// The Deploy tab's background job. Clones and releases share folders and
    /// the Docker build cache, so only one runs at a time.
    jobs: std::sync::Mutex<jobs::Jobs>,
}

impl ConsoleState {
    fn origin(&self) -> &str {
        self.server.as_str().trim_end_matches('/')
    }

    fn is_local_host(&self, host: &str) -> bool {
        host == format!("127.0.0.1:{}", self.port) || host == format!("localhost:{}", self.port)
    }

    fn is_local_origin(&self, origin: &str) -> bool {
        origin
            .strip_prefix("http://")
            .is_some_and(|authority| self.is_local_host(authority))
    }

    /// Accepts requests addressed to this console. A browser sends `Origin` on
    /// cross-site requests, so pages from other sites are refused.
    fn accepts(&self, request: &ServiceRequest) -> bool {
        let headers = request.headers();
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|host| self.is_local_host(host));
        let origin = headers.get(header::ORIGIN).is_none_or(|value| {
            value
                .to_str()
                .is_ok_and(|origin| self.is_local_origin(origin))
        });
        host && origin
    }
}

async fn serve(
    server: reqwest::Url,
    api_key: String,
    port: u16,
    open: bool,
) -> Result<(), OnceError> {
    let client = reqwest::Client::builder()
        .timeout(UPSTREAM_TIMEOUT)
        // A redirect could move the bearer key to another host.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| OnceError::Io(format!("preparing the HTTP client: {error}")))?;
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let url = format!("http://{address}/");
    let origin = server.as_str().trim_end_matches('/').to_owned();
    let state = web::Data::new(ConsoleState {
        server,
        api_key,
        port,
        client,
        jobs: std::sync::Mutex::new(jobs::Jobs::default()),
    });
    let http_server = HttpServer::new(move || {
        App::new()
            .app_data(state.clone())
            .wrap(middleware::from_fn(require_local_request))
            .configure(configure)
    })
    .bind(address)
    .map_err(|error| OnceError::Io(format!("binding the Ino console to {address}: {error}")))?
    .run();

    println!("Ino console at {url}");
    println!("Managing {origin}. Press Ctrl+C to stop.");
    if open {
        open_browser(&url);
    }
    http_server
        .await
        .map_err(|error| OnceError::Io(format!("running the Ino console: {error}")))
}

fn configure(config: &mut web::ServiceConfig) {
    config
        .route("/", web::get().to(index))
        .route("/assets/app.css", web::get().to(stylesheet))
        .route("/assets/app.js", web::get().to(script))
        .route("/_console/session", web::get().to(session))
        .route("/_console/jobs/check", web::post().to(repos::start_check))
        .route(
            "/_console/jobs/release",
            web::post().to(repos::start_release),
        )
        .route("/_console/jobs/{id}", web::get().to(repos::status))
        .route("/up", web::get().to(forward))
        .route("/api/v1/{tail:.*}", web::route().to(forward));
}

async fn index() -> HttpResponse {
    page("text/html; charset=utf-8", INDEX_HTML)
}

async fn stylesheet() -> HttpResponse {
    page("text/css; charset=utf-8", STYLESHEET)
}

async fn script() -> HttpResponse {
    page("text/javascript; charset=utf-8", SCRIPT)
}

async fn session(state: web::Data<ConsoleState>) -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({ "server": state.origin() }))
}

/// Relays one request to the server, adding the bearer key. Only `/up` and
/// `/api/v1` routes reach this function, so the console cannot be used as a
/// general proxy.
async fn forward(
    state: web::Data<ConsoleState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    let Ok(method) = reqwest::Method::from_bytes(request.method().as_str().as_bytes()) else {
        return HttpResponse::MethodNotAllowed().finish();
    };
    let path = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.path(), |value| value.as_str());
    let mut upstream = state
        .client
        .request(method, format!("{}{path}", state.origin()))
        .bearer_auth(&state.api_key);
    if let Some(content_type) = request.headers().get(header::CONTENT_TYPE) {
        upstream = upstream.header(reqwest::header::CONTENT_TYPE, content_type.as_bytes());
    }
    if !body.is_empty() {
        upstream = upstream.body(body);
    }
    match upstream.send().await {
        Ok(response) => relay(response).await,
        Err(_) => unreachable_server(),
    }
}

async fn relay(response: reqwest::Response) -> HttpResponse {
    let status = actix_web::http::StatusCode::from_u16(response.status().as_u16())
        .unwrap_or(actix_web::http::StatusCode::BAD_GATEWAY);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Ok(body) = response.bytes().await else {
        return unreachable_server();
    };
    let mut builder = HttpResponse::build(status);
    if let Some(content_type) = content_type {
        builder.content_type(content_type);
    }
    builder.body(body)
}

fn page(content_type: &'static str, body: &'static str) -> HttpResponse {
    HttpResponse::Ok()
        .content_type(content_type)
        .insert_header(("content-security-policy", CONTENT_SECURITY_POLICY))
        .insert_header(("x-content-type-options", "nosniff"))
        .insert_header(("referrer-policy", "no-referrer"))
        .insert_header(("cache-control", "no-store"))
        .body(body)
}

fn unreachable_server() -> HttpResponse {
    HttpResponse::BadGateway().json(serde_json::json!({
        "error": {
            "code": "server_unreachable",
            "message": "the Ino server could not be reached"
        }
    }))
}

async fn require_local_request<B>(
    request: ServiceRequest,
    next: Next<B>,
) -> Result<ServiceResponse<EitherBody<B>>, Error>
where
    B: MessageBody + 'static,
{
    let local = request
        .app_data::<web::Data<ConsoleState>>()
        .is_some_and(|state| state.accepts(&request));
    if local {
        return Ok(next.call(request).await?.map_into_left_body());
    }
    Ok(request
        .into_response(HttpResponse::Forbidden().finish())
        .map_into_right_body())
}

fn open_browser(url: &str) {
    for opener in ["xdg-open", "open"] {
        let opened = Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if opened {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_server;

    #[test]
    fn server_comes_from_the_flag_then_the_environment() {
        let url = |value: &str| Some(value.to_owned());
        assert_eq!(
            resolve_server(url("https://a"), url("https://b")),
            url("https://a")
        );
        assert_eq!(resolve_server(None, url("https://b")), url("https://b"));
        assert_eq!(resolve_server(url(" "), url("https://b")), url("https://b"));
        assert_eq!(resolve_server(None, url("")), None);
        assert_eq!(resolve_server(None, None), None);
    }
}
