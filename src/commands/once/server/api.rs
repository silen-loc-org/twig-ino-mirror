use std::{
    collections::BTreeMap, fmt::Display, future::Future, net::SocketAddr, pin::Pin, sync::Arc,
    time::Instant,
};

use actix_web::{
    App, Error, HttpResponse, HttpServer,
    body::{EitherBody, MessageBody},
    dev::{ServiceRequest, ServiceResponse},
    http::header::AUTHORIZATION,
    middleware::{self, Next},
    web,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

use super::super::{
    cli::SettingsFlags,
    error::OnceError,
    model::{
        AppDetail, AppEnvironment, AppSummary, BackupSettings, ContainerResources,
        RegistrySettings, SmtpSettings,
    },
    namespace::Namespace,
    operations,
    settings::registry_host,
};

type AppsFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<AppSummary>, OnceError>> + Send + 'a>>;
type DetailFuture<'a> = Pin<Box<dyn Future<Output = Result<AppDetail, OnceError>> + Send + 'a>>;
type DeployFuture<'a> = Pin<Box<dyn Future<Output = Result<AppSummary, OnceError>> + Send + 'a>>;
type UpdateFuture<'a> = Pin<Box<dyn Future<Output = Result<AppSummary, OnceError>> + Send + 'a>>;
type RemoveFuture<'a> = Pin<Box<dyn Future<Output = Result<(), OnceError>> + Send + 'a>>;
type EnvFuture<'a> = Pin<Box<dyn Future<Output = Result<AppEnvironment, OnceError>> + Send + 'a>>;
type ExecFuture<'a> = Pin<Box<dyn Future<Output = Result<ExecResponse, OnceError>> + Send + 'a>>;
type LogsFuture<'a> = Pin<Box<dyn Future<Output = Result<LogsResponse, OnceError>> + Send + 'a>>;

pub const MAX_API_OUTPUT_BYTES: usize = 1_048_576;
const MAX_API_REQUEST_BYTES: usize = 131_072;
const MAX_EXEC_ARGS: usize = 128;
const MAX_EXEC_COMMAND_BYTES: usize = 65_536;
const DEFAULT_LOG_TAIL: u16 = 100;
const MAX_LOG_TAIL: u16 = 500;

#[derive(Clone, Copy)]
enum LifecycleAction {
    Start,
    Stop,
    Restart,
}

pub trait AppManager: Send + Sync {
    fn list_apps(&self) -> AppsFuture<'_>;
    fn detail(&self, host: String) -> DetailFuture<'_>;
    fn environment(&self, host: String) -> EnvFuture<'_>;
    fn set_environment(&self, host: String, env: BTreeMap<String, String>) -> EnvFuture<'_>;
    fn deploy(&self, image: String, flags: SettingsFlags) -> DeployFuture<'_>;
    fn update(&self, host: String, request: UpdateRequest) -> UpdateFuture<'_>;
    fn start(&self, host: String) -> DeployFuture<'_>;
    fn stop(&self, host: String) -> DeployFuture<'_>;
    fn restart(&self, host: String) -> DeployFuture<'_>;
    fn remove(&self, host: String, remove_data: bool) -> RemoveFuture<'_>;
    fn exec(&self, host: String, command: Vec<String>) -> ExecFuture<'_>;
    fn logs(&self, host: String, tail: u16, timestamps: bool) -> LogsFuture<'_>;
}

pub struct NamespaceManager {
    namespace: Arc<Mutex<Namespace>>,
}

impl NamespaceManager {
    pub fn new(namespace: Arc<Mutex<Namespace>>) -> Self {
        Self { namespace }
    }
}

impl AppManager for NamespaceManager {
    fn list_apps(&self) -> AppsFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            Ok(operations::app_summaries(&namespace))
        })
    }

    fn detail(&self, host: String) -> DetailFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            operations::app_detail(&namespace, &host)
        })
    }

    fn environment(&self, host: String) -> EnvFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            operations::app_environment(&namespace, &host)
        })
    }

    fn set_environment(&self, host: String, env: BTreeMap<String, String>) -> EnvFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let result = operations::set_env_api(&mut namespace, &host, &env).await;
            refresh_after_mutation(&mut namespace, result).await?;
            operations::app_environment(&namespace, &host)
        })
    }

    fn deploy(&self, image: String, flags: SettingsFlags) -> DeployFuture<'_> {
        Box::pin(async move {
            let host = flags.host.clone().unwrap_or_default();
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let result = operations::deploy_api(&mut namespace, &image, &flags).await;
            refresh_after_mutation(&mut namespace, result).await?;
            operations::app_summaries(&namespace)
                .into_iter()
                .find(|app| app.host == host)
                .ok_or(OnceError::ApplicationNotFound(host))
        })
    }

    fn update(&self, host: String, request: UpdateRequest) -> UpdateFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let previous = namespace
                .applications
                .iter()
                .find(|app| app.settings.host == host)
                .ok_or_else(|| OnceError::ApplicationNotFound(host.clone()))?;
            let image = request
                .image
                .as_deref()
                .unwrap_or(&previous.settings.image)
                .to_owned();
            let flags = request
                .settings
                .into_flags(&image)
                .map_err(|message| OnceError::Io(message.into()))?;
            let result_host = flags.host.clone().unwrap_or_else(|| host.clone());
            let args = super::super::cli::UpdateArgs {
                host: host.clone(),
                image: request.image,
                settings: flags,
            };
            let result = operations::update_api(&mut namespace, &host, &args).await;
            refresh_after_mutation(&mut namespace, result).await?;
            operations::app_summaries(&namespace)
                .into_iter()
                .find(|app| app.host == result_host)
                .ok_or(OnceError::ApplicationNotFound(result_host))
        })
    }

    fn start(&self, host: String) -> DeployFuture<'_> {
        self.change_state(host, LifecycleAction::Start)
    }

    fn stop(&self, host: String) -> DeployFuture<'_> {
        self.change_state(host, LifecycleAction::Stop)
    }

    fn restart(&self, host: String) -> DeployFuture<'_> {
        self.change_state(host, LifecycleAction::Restart)
    }

    fn remove(&self, host: String, remove_data: bool) -> RemoveFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            if namespace
                .applications
                .iter()
                .any(|app| app.settings.host == host && app.is_server)
            {
                return Err(OnceError::ServerProtected);
            }
            let result = operations::remove_api(&mut namespace, &host, remove_data).await;
            refresh_after_mutation(&mut namespace, result).await
        })
    }

    fn exec(&self, host: String, command: Vec<String>) -> ExecFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let output =
                operations::exec_capture_api(&namespace, &host, &command, MAX_API_OUTPUT_BYTES)
                    .await;
            let output = refresh_after_mutation(&mut namespace, output).await?;
            Ok(ExecResponse {
                exit_code: output.exit_code,
                stdout: output.stdout,
                stderr: output.stderr,
                truncated: output.truncated,
            })
        })
    }

    fn logs(&self, host: String, tail: u16, timestamps: bool) -> LogsFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let output =
                operations::logs_api(&namespace, &host, tail, timestamps, MAX_API_OUTPUT_BYTES)
                    .await?;
            Ok(LogsResponse {
                output: output.output,
                truncated: output.truncated,
            })
        })
    }
}

impl NamespaceManager {
    fn change_state(&self, host: String, action: LifecycleAction) -> DeployFuture<'_> {
        Box::pin(async move {
            let mut namespace = self.namespace.lock().await;
            namespace.refresh().await?;
            let app = namespace
                .applications
                .iter()
                .find(|app| app.settings.host == host)
                .cloned()
                .ok_or_else(|| OnceError::ApplicationNotFound(host.clone()))?;
            if app.is_server {
                return Err(OnceError::ServerProtected);
            }
            let result = match action {
                LifecycleAction::Start => operations::start_api(&namespace, &host).await,
                LifecycleAction::Stop => operations::stop_api(&namespace, &host).await,
                LifecycleAction::Restart => operations::restart_api(&namespace, &host).await,
            };
            refresh_after_mutation(&mut namespace, result).await?;
            operations::app_summaries(&namespace)
                .into_iter()
                .find(|summary| summary.host == host)
                .ok_or(OnceError::ApplicationNotFound(host))
        })
    }
}

async fn refresh_after_mutation<T>(
    namespace: &mut Namespace,
    result: Result<T, OnceError>,
) -> Result<T, OnceError> {
    let refresh = namespace.refresh().await;
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            refresh?;
            Ok(value)
        }
    }
}

#[derive(Clone)]
pub struct ApiState {
    api_key: Arc<[u8]>,
    app_manager: Arc<dyn AppManager>,
}

impl ApiState {
    pub fn new(api_key: String, app_manager: Arc<dyn AppManager>) -> Self {
        Self {
            api_key: Arc::from(api_key.into_bytes()),
            app_manager,
        }
    }

    fn accepts(&self, supplied: &[u8]) -> bool {
        bool::from(self.api_key.as_ref().ct_eq(supplied))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployRequest {
    pub image: String,
    pub settings: DeploySettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploySettings {
    pub host: String,
    #[serde(rename = "disableTLS")]
    pub disable_tls: Option<bool>,
    pub env: Option<std::collections::HashMap<String, String>>,
    pub smtp: Option<SmtpSettings>,
    pub resources: Option<ContainerResources>,
    pub auto_update: Option<bool>,
    pub backup: Option<BackupSettings>,
    pub registry: Option<RegistrySettings>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRequest {
    pub image: Option<String>,
    #[serde(default)]
    pub settings: SettingsPatch,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub host: Option<String>,
    #[serde(rename = "disableTLS")]
    pub disable_tls: Option<bool>,
    pub env: Option<std::collections::HashMap<String, String>>,
    pub smtp: Option<SmtpSettings>,
    pub resources: Option<ContainerResources>,
    pub auto_update: Option<bool>,
    pub backup: Option<BackupSettings>,
    pub registry: Option<RegistrySettings>,
}

#[derive(Deserialize)]
pub struct ExecRequest {
    pub command: Vec<String>,
}

#[derive(Deserialize)]
pub struct EnvRequest {
    pub env: BTreeMap<String, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsResponse {
    pub output: String,
    pub truncated: bool,
}

#[derive(Deserialize, Default)]
struct LogsQuery {
    tail: Option<u16>,
    /// Prefixes each line of `output` with its RFC 3339 time.
    #[serde(default)]
    timestamps: bool,
}

impl DeploySettings {
    fn into_flags(self, image: &str) -> Result<SettingsFlags, &'static str> {
        if self.host.is_empty() || super::validate_host(&self.host).is_err() {
            return Err("invalid hostname");
        }
        if let Some(env) = &self.env
            && env.iter().any(|(key, value)| {
                key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0')
            })
        {
            return Err("invalid environment variable");
        }
        if let Some(registry) = &self.registry
            && !registry.host.is_empty()
            && registry.host != registry_host(image)
        {
            return Err("registry host must match the image reference");
        }

        let env = self.env.map(|vars| {
            vars.into_iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect()
        });
        let smtp = self.smtp;
        let resources = self.resources;
        let backup = self.backup;
        let (registry_username, registry_password) =
            self.registry.map_or((None, None), |registry| {
                if registry.username.is_empty() && registry.password.is_empty() {
                    (None, None)
                } else {
                    (Some(registry.username), Some(registry.password))
                }
            });

        Ok(SettingsFlags {
            host: Some(self.host),
            disable_tls: self.disable_tls,
            env,
            smtp_server: smtp.as_ref().map(|settings| settings.server.clone()),
            smtp_port: smtp.as_ref().map(|settings| settings.port.clone()),
            smtp_username: smtp.as_ref().map(|settings| settings.username.clone()),
            smtp_password: smtp.as_ref().map(|settings| settings.password.clone()),
            smtp_from: smtp.as_ref().map(|settings| settings.from.clone()),
            cpus: resources.as_ref().map(|settings| settings.cpus),
            memory: resources.as_ref().map(|settings| settings.memory_mb),
            auto_update: self.auto_update,
            backup_path: backup.as_ref().and_then(|settings| {
                (!settings.path.is_empty()).then(|| std::path::PathBuf::from(&settings.path))
            }),
            auto_backup: backup.map(|settings| settings.auto_backup),
            registry_username,
            registry_password,
            registry_password_stdin: false,
        })
    }
}

impl SettingsPatch {
    fn into_flags(self, image: &str) -> Result<SettingsFlags, &'static str> {
        if let Some(host) = &self.host
            && (host.is_empty() || super::validate_host(host).is_err())
        {
            return Err("invalid hostname");
        }
        if let Some(env) = &self.env
            && env.iter().any(|(key, value)| {
                key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0')
            })
        {
            return Err("invalid environment variable");
        }
        if let Some(registry) = &self.registry
            && !registry.host.is_empty()
            && registry.host != registry_host(image)
        {
            return Err("registry host must match the image reference");
        }

        let env = self.env.map(|vars| {
            vars.into_iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect()
        });
        let smtp = self.smtp;
        let resources = self.resources;
        let backup = self.backup;
        let (registry_username, registry_password) =
            self.registry.map_or((None, None), |registry| {
                (Some(registry.username), Some(registry.password))
            });

        Ok(SettingsFlags {
            host: self.host,
            disable_tls: self.disable_tls,
            env,
            smtp_server: smtp.as_ref().map(|settings| settings.server.clone()),
            smtp_port: smtp.as_ref().map(|settings| settings.port.clone()),
            smtp_username: smtp.as_ref().map(|settings| settings.username.clone()),
            smtp_password: smtp.as_ref().map(|settings| settings.password.clone()),
            smtp_from: smtp.as_ref().map(|settings| settings.from.clone()),
            cpus: resources.as_ref().map(|settings| settings.cpus),
            memory: resources.as_ref().map(|settings| settings.memory_mb),
            auto_update: self.auto_update,
            backup_path: backup
                .as_ref()
                .map(|settings| std::path::PathBuf::from(&settings.path)),
            auto_backup: backup.map(|settings| settings.auto_backup),
            registry_username,
            registry_password,
            registry_password_stdin: false,
        })
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: &'static str,
}

pub fn bind_http(
    address: SocketAddr,
    state: ApiState,
) -> Result<actix_web::dev::Server, std::io::Error> {
    Ok(HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(state.clone()))
            .route("/up", web::get().to(health))
            .configure(configure_app)
    })
    .bind(address)?
    .run())
}

fn configure_app(config: &mut web::ServiceConfig) {
    config
        .app_data(
            web::JsonConfig::default()
                .limit(MAX_API_REQUEST_BYTES)
                .error_handler(|error, _request| {
                    let response = match &error {
                        actix_web::error::JsonPayloadError::OverflowKnownLength { .. }
                        | actix_web::error::JsonPayloadError::Overflow { .. } => {
                            HttpResponse::PayloadTooLarge().json(ErrorResponse {
                                error: ErrorDetail {
                                    code: "payload_too_large",
                                    message: "request body exceeds the size limit",
                                },
                            })
                        }
                        _ => bad_request("invalid JSON request body"),
                    };
                    actix_web::error::InternalError::from_response(error, response).into()
                }),
        )
        .app_data(
            web::QueryConfig::default().error_handler(|error, _request| {
                actix_web::error::InternalError::from_response(
                    error,
                    bad_request("invalid query parameters"),
                )
                .into()
            }),
        )
        .app_data(web::PathConfig::default().error_handler(|error, _request| {
            actix_web::error::InternalError::from_response(
                error,
                bad_request("invalid path parameters"),
            )
            .into()
        }));
    configure_api(config);
}

fn configure_api(config: &mut web::ServiceConfig) {
    config.service(
        web::scope("/api/v1")
            .wrap(middleware::from_fn(authenticate))
            .route("/apps", web::get().to(list_apps))
            .route("/apps", web::post().to(deploy_app))
            .route("/apps/{host}", web::get().to(get_app))
            .route("/apps/{host}", web::patch().to(update_app))
            .route("/apps/{host}/env", web::get().to(get_env))
            .route("/apps/{host}/env", web::put().to(put_env))
            .route("/apps/{host}/start", web::post().to(start_app))
            .route("/apps/{host}/stop", web::post().to(stop_app))
            .route("/apps/{host}/restart", web::post().to(restart_app))
            .route("/apps/{host}", web::delete().to(remove_app))
            .route("/apps/{host}/exec", web::post().to(exec_app))
            .route("/apps/{host}/logs", web::get().to(logs_app)),
    );
}

async fn health() -> web::Json<HealthResponse> {
    web::Json(HealthResponse { status: "ok" })
}

async fn list_apps(state: web::Data<ApiState>) -> HttpResponse {
    match state.app_manager.list_apps().await {
        Ok(apps) => HttpResponse::Ok().json(apps),
        Err(_) => HttpResponse::BadGateway().json(ErrorResponse {
            error: ErrorDetail {
                code: "backend_unavailable",
                message: "unable to read applications from Docker",
            },
        }),
    }
}

async fn get_app(state: web::Data<ApiState>, host: web::Path<String>) -> HttpResponse {
    match state.app_manager.detail(host.into_inner()).await {
        Ok(app) => HttpResponse::Ok().json(app),
        Err(error) => error_response(&error),
    }
}

async fn get_env(state: web::Data<ApiState>, host: web::Path<String>) -> HttpResponse {
    match state.app_manager.environment(host.into_inner()).await {
        Ok(environment) => HttpResponse::Ok().json(environment),
        Err(error) => error_response(&error),
    }
}

async fn put_env(
    state: web::Data<ApiState>,
    host: web::Path<String>,
    request: web::Json<EnvRequest>,
) -> HttpResponse {
    let host = host.into_inner();
    let request = request.into_inner();
    let deployment = Deployment::start("environment update", &host, "(current)");
    if let Err(message) = validate_env(&request.env) {
        deployment.failed(message);
        return bad_request(message);
    }
    match state.app_manager.set_environment(host, request.env).await {
        Ok(environment) => {
            deployment.succeeded();
            HttpResponse::Ok().json(environment)
        }
        Err(error) => {
            deployment.failed(&error);
            error_response(&error)
        }
    }
}

async fn deploy_app(state: web::Data<ApiState>, request: web::Json<DeployRequest>) -> HttpResponse {
    let request = request.into_inner();
    let deployment = Deployment::start("deploy", &request.settings.host, &request.image);
    if request.image.trim().is_empty() {
        deployment.failed("image is required");
        return bad_request("image is required");
    }
    let flags = match request.settings.into_flags(&request.image) {
        Ok(flags) => flags,
        Err(message) => {
            deployment.failed(message);
            return bad_request(message);
        }
    };

    match state.app_manager.deploy(request.image, flags).await {
        Ok(app) => {
            deployment.succeeded();
            HttpResponse::Created().json(app)
        }
        Err(error) => {
            deployment.failed(&error);
            error_response(&error)
        }
    }
}

async fn update_app(
    state: web::Data<ApiState>,
    host: web::Path<String>,
    request: web::Json<UpdateRequest>,
) -> HttpResponse {
    let host = host.into_inner();
    let request = request.into_inner();
    let deployment = Deployment::start(
        "update",
        &host,
        request.image.as_deref().unwrap_or("(current)"),
    );
    if request
        .image
        .as_deref()
        .is_some_and(|image| image.trim().is_empty())
    {
        deployment.failed("image must not be empty");
        return bad_request("image must not be empty");
    }
    match state.app_manager.update(host, request).await {
        Ok(app) => {
            deployment.succeeded();
            HttpResponse::Ok().json(app)
        }
        Err(error) => {
            deployment.failed(&error);
            error_response(&error)
        }
    }
}

async fn start_app(state: web::Data<ApiState>, host: web::Path<String>) -> HttpResponse {
    match state.app_manager.start(host.into_inner()).await {
        Ok(app) => HttpResponse::Ok().json(app),
        Err(error) => error_response(&error),
    }
}

async fn stop_app(state: web::Data<ApiState>, host: web::Path<String>) -> HttpResponse {
    match state.app_manager.stop(host.into_inner()).await {
        Ok(app) => HttpResponse::Ok().json(app),
        Err(error) => error_response(&error),
    }
}

async fn restart_app(state: web::Data<ApiState>, host: web::Path<String>) -> HttpResponse {
    match state.app_manager.restart(host.into_inner()).await {
        Ok(app) => HttpResponse::Ok().json(app),
        Err(error) => error_response(&error),
    }
}

#[derive(Deserialize, Default)]
struct RemoveQuery {
    #[serde(default)]
    remove_data: bool,
}

async fn remove_app(
    state: web::Data<ApiState>,
    host: web::Path<String>,
    query: web::Query<RemoveQuery>,
) -> HttpResponse {
    match state
        .app_manager
        .remove(host.into_inner(), query.remove_data)
        .await
    {
        Ok(()) => HttpResponse::NoContent().finish(),
        Err(error) => error_response(&error),
    }
}

async fn exec_app(
    state: web::Data<ApiState>,
    host: web::Path<String>,
    request: web::Json<ExecRequest>,
) -> HttpResponse {
    let request = request.into_inner();
    let command_bytes = request.command.iter().map(String::len).sum::<usize>();
    if request.command.is_empty()
        || request.command[0].is_empty()
        || request.command.len() > MAX_EXEC_ARGS
        || command_bytes > MAX_EXEC_COMMAND_BYTES
        || request
            .command
            .iter()
            .any(|argument| argument.contains('\0'))
    {
        return bad_request("command is empty or exceeds the command limits");
    }
    match state
        .app_manager
        .exec(host.into_inner(), request.command)
        .await
    {
        Ok(output) => HttpResponse::Ok().json(output),
        Err(error) => error_response(&error),
    }
}

async fn logs_app(
    state: web::Data<ApiState>,
    host: web::Path<String>,
    query: web::Query<LogsQuery>,
) -> HttpResponse {
    let tail = query
        .tail
        .unwrap_or(DEFAULT_LOG_TAIL)
        .clamp(1, MAX_LOG_TAIL);
    match state
        .app_manager
        .logs(host.into_inner(), tail, query.timestamps)
        .await
    {
        Ok(logs) => HttpResponse::Ok().json(logs),
        Err(error) => error_response(&error),
    }
}

fn bad_request(message: &'static str) -> HttpResponse {
    HttpResponse::BadRequest().json(ErrorResponse {
        error: ErrorDetail {
            code: "invalid_request",
            message,
        },
    })
}

/// One request that changes what runs on the server. Its outcome is written to
/// the server's output, which Docker keeps, so `ino once logs` and the console
/// show whether each deployment worked and why a failed one did not.
struct Deployment {
    action: &'static str,
    host: String,
    image: String,
    started: Instant,
}

impl Deployment {
    fn start(action: &'static str, host: &str, image: &str) -> Self {
        Self {
            action,
            host: host.to_owned(),
            image: image.to_owned(),
            started: Instant::now(),
        }
    }

    fn succeeded(&self) {
        println!(
            "ino: {} succeeded: host={} image={} in {:.2?}",
            self.action,
            self.host,
            self.image,
            self.started.elapsed()
        );
    }

    fn failed(&self, reason: impl Display) {
        eprintln!(
            "ino: {} failed: host={} image={} in {:.2?}: {reason}",
            self.action,
            self.host,
            self.image,
            self.started.elapsed()
        );
    }
}

/// Checks names and values before they reach Docker. Names follow the portable
/// shell rule, so every saved variable can be exported by a process manager.
fn validate_env(env: &BTreeMap<String, String>) -> Result<(), &'static str> {
    if env.keys().any(|name| !valid_env_name(name)) {
        return Err(
            "environment variable names must start with a letter or underscore and contain only letters, digits, and underscores",
        );
    }
    if env.values().any(|value| value.contains('\0')) {
        return Err("environment variable values must not contain NUL bytes");
    }
    Ok(())
}

fn valid_env_name(name: &str) -> bool {
    name.len() <= 128
        && name
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn error_response(error: &OnceError) -> HttpResponse {
    match error {
        OnceError::HostConflict(_) => HttpResponse::Conflict().json(ErrorResponse {
            error: ErrorDetail {
                code: "host_conflict",
                message: "an application already uses this hostname",
            },
        }),
        OnceError::ApplicationNotRunning(_) => HttpResponse::Conflict().json(ErrorResponse {
            error: ErrorDetail {
                code: "application_state_conflict",
                message: "the application is not in a state for this operation",
            },
        }),
        OnceError::ReservedEnvironment(_) => HttpResponse::BadRequest().json(ErrorResponse {
            error: ErrorDetail {
                code: "reserved_environment",
                message: "this environment variable is managed by Ino",
            },
        }),
        OnceError::ServerProtected => HttpResponse::Conflict().json(ErrorResponse {
            error: ErrorDetail {
                code: "server_protected",
                message: "the server app cannot be controlled through its own API",
            },
        }),
        OnceError::ApplicationNotFound(_) => HttpResponse::NotFound().json(ErrorResponse {
            error: ErrorDetail {
                code: "application_not_found",
                message: "application was not found",
            },
        }),
        OnceError::Docker(_) => HttpResponse::BadGateway().json(ErrorResponse {
            error: ErrorDetail {
                code: "backend_unavailable",
                message: "the Docker deployment operation failed",
            },
        }),
        _ => HttpResponse::BadRequest().json(ErrorResponse {
            error: ErrorDetail {
                code: "invalid_request",
                message: "the deployment request could not be applied",
            },
        }),
    }
}

async fn authenticate<B>(
    request: ServiceRequest,
    next: Next<B>,
) -> Result<ServiceResponse<EitherBody<B>>, Error>
where
    B: MessageBody + 'static,
{
    let authorized = request
        .app_data::<web::Data<ApiState>>()
        .and_then(|state| {
            request
                .headers()
                .get(AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(|value| state.accepts(value.as_bytes()))
        })
        .unwrap_or(false);

    if authorized {
        return Ok(next.call(request).await?.map_into_left_body());
    }

    let response = HttpResponse::Unauthorized().json(ErrorResponse {
        error: ErrorDetail {
            code: "unauthorized",
            message: "a valid bearer token is required",
        },
    });
    Ok(request.into_response(response).map_into_right_body())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    use actix_web::{App, http::StatusCode, test as actix_test, web};

    use super::{
        ApiState, AppManager, AppsFuture, DeployFuture, DeploySettings, DetailFuture, EnvFuture,
        ExecFuture, ExecResponse, LogsFuture, LogsResponse, RemoveFuture, SettingsPatch,
        UpdateFuture, UpdateRequest, configure_app, error_response, health, valid_env_name,
        validate_env,
    };
    use crate::commands::once::{
        cli::SettingsFlags,
        error::OnceError,
        model::{
            AppDetail, AppEnvironment, AppSummary, BackupSettings, ContainerResources,
            RegistrySettings, RegistrySummary, SmtpSettings, SmtpSummary,
        },
    };

    type RemovedData = Arc<Mutex<Vec<bool>>>;
    type RequestedTails = Arc<Mutex<Vec<u16>>>;

    struct MockAppManager {
        apps: Vec<AppSummary>,
        removed_data: RemovedData,
        requested_tails: RequestedTails,
    }

    impl MockAppManager {
        fn summary(&self, host: &str, running: bool) -> AppSummary {
            self.apps
                .iter()
                .find(|app| app.host == host)
                .cloned()
                .map(|mut app| {
                    app.running = running;
                    app
                })
                .unwrap()
        }
    }

    impl AppManager for MockAppManager {
        fn list_apps(&self) -> AppsFuture<'_> {
            Box::pin(async move { Ok(self.apps.clone()) })
        }

        fn detail(&self, host: String) -> DetailFuture<'_> {
            let summary = self.summary(&host, true);
            Box::pin(async move {
                Ok(AppDetail {
                    summary,
                    disable_tls: false,
                    auto_update: true,
                    resources: ContainerResources {
                        cpus: 1,
                        memory_mb: 256,
                    },
                    backup: BackupSettings::default(),
                    smtp: SmtpSummary {
                        server: "smtp.example.test".into(),
                        port: "587".into(),
                        username: "mailer".into(),
                        from: "from@example.test".into(),
                    },
                    registry: RegistrySummary {
                        host: "docker.io".into(),
                        username: "registry-user".into(),
                    },
                })
            })
        }

        fn environment(&self, _host: String) -> EnvFuture<'_> {
            Box::pin(async {
                Ok(AppEnvironment {
                    env: BTreeMap::from([("MODE".into(), "test".into())]),
                    reserved: vec!["SECRET_KEY_BASE", "PORT"],
                })
            })
        }

        fn set_environment(&self, _host: String, env: BTreeMap<String, String>) -> EnvFuture<'_> {
            Box::pin(async move {
                if env.contains_key("PORT") {
                    return Err(OnceError::ReservedEnvironment("PORT".into()));
                }
                Ok(AppEnvironment {
                    env,
                    reserved: vec!["SECRET_KEY_BASE", "PORT"],
                })
            })
        }

        fn deploy(&self, image: String, flags: SettingsFlags) -> DeployFuture<'_> {
            Box::pin(async move {
                Ok(AppSummary {
                    name: "new-app".into(),
                    host: flags.host.unwrap_or_default(),
                    image,
                    running: true,
                    url: Some("http://new.example.test".into()),
                    is_server: false,
                })
            })
        }

        fn update(&self, host: String, request: UpdateRequest) -> UpdateFuture<'_> {
            Box::pin(async move {
                Ok(AppSummary {
                    name: "updated-app".into(),
                    host: request.settings.host.unwrap_or(host),
                    image: request
                        .image
                        .unwrap_or_else(|| "example.test/writer:v1".into()),
                    running: true,
                    url: Some("https://writer.example.test".into()),
                    is_server: false,
                })
            })
        }

        fn start(&self, host: String) -> DeployFuture<'_> {
            let app = self.summary(&host, true);
            Box::pin(async move { Ok(app) })
        }

        fn stop(&self, host: String) -> DeployFuture<'_> {
            let app = self.summary(&host, false);
            Box::pin(async move { Ok(app) })
        }

        fn restart(&self, host: String) -> DeployFuture<'_> {
            let app = self.summary(&host, true);
            Box::pin(async move { Ok(app) })
        }

        fn remove(&self, _host: String, remove_data: bool) -> RemoveFuture<'_> {
            self.removed_data.lock().unwrap().push(remove_data);
            Box::pin(async { Ok(()) })
        }

        fn exec(&self, _host: String, _command: Vec<String>) -> ExecFuture<'_> {
            Box::pin(async {
                Ok(ExecResponse {
                    exit_code: 7,
                    stdout: "stdout".into(),
                    stderr: "stderr".into(),
                    truncated: false,
                })
            })
        }

        fn logs(&self, _host: String, tail: u16, timestamps: bool) -> LogsFuture<'_> {
            self.requested_tails.lock().unwrap().push(tail);
            let output = if timestamps {
                "2026-11-21T14:03:04.123456789Z app log"
            } else {
                "app log"
            };
            Box::pin(async move {
                Ok(LogsResponse {
                    output: output.into(),
                    truncated: false,
                })
            })
        }
    }

    fn api_state() -> (ApiState, RemovedData, RequestedTails) {
        let removed_data = Arc::new(Mutex::new(Vec::new()));
        let requested_tails = Arc::new(Mutex::new(Vec::new()));
        let state = ApiState::new(
            "test-secret".to_owned(),
            Arc::new(MockAppManager {
                apps: vec![AppSummary {
                    name: "writer".into(),
                    host: "writer.example.test".into(),
                    image: "example.test/writer:v1".into(),
                    running: true,
                    url: Some("https://writer.example.test".into()),
                    is_server: false,
                }],
                removed_data: removed_data.clone(),
                requested_tails: requested_tails.clone(),
            }),
        );
        (state, removed_data, requested_tails)
    }

    #[test]
    fn deploy_settings_convert_to_once_flags_and_validate_registry_host() {
        let settings = DeploySettings {
            host: "writer.example.test".into(),
            disable_tls: Some(true),
            env: Some(std::collections::HashMap::from([(
                "MODE".into(),
                "test".into(),
            )])),
            smtp: Some(SmtpSettings {
                server: "smtp.example.test".into(),
                password: "smtp-secret".into(),
                ..Default::default()
            }),
            resources: Some(ContainerResources {
                cpus: 2,
                memory_mb: 512,
            }),
            auto_update: Some(false),
            backup: Some(BackupSettings {
                path: "/var/backups/writer".into(),
                auto_backup: true,
            }),
            registry: Some(RegistrySettings {
                host: "docker.io".into(),
                username: "registry-user".into(),
                password: "registry-secret".into(),
            }),
        };
        let flags = settings.into_flags("docker.io/team/writer:v1").unwrap();

        assert_eq!(flags.host.as_deref(), Some("writer.example.test"));
        assert_eq!(
            flags.env.as_deref(),
            Some(["MODE=test".to_owned()].as_slice())
        );
        assert_eq!(flags.smtp_password.as_deref(), Some("smtp-secret"));
        assert_eq!(flags.cpus, Some(2));
        assert_eq!(flags.memory, Some(512));
        assert_eq!(flags.auto_update, Some(false));
        assert_eq!(
            flags.backup_path.as_deref(),
            Some(std::path::Path::new("/var/backups/writer"))
        );
        assert_eq!(flags.registry_username.as_deref(), Some("registry-user"));

        let mismatched_registry = DeploySettings {
            registry: Some(RegistrySettings {
                host: "registry.attacker.test".into(),
                ..Default::default()
            }),
            ..serde_json::from_value(serde_json::json!({"host":"writer.example.test"})).unwrap()
        };
        assert!(
            mismatched_registry
                .into_flags("docker.io/team/writer:v1")
                .is_err()
        );
    }

    #[test]
    fn update_settings_keep_omitted_fields_absent_and_allow_explicit_empty_env() {
        let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
            "env": {},
            "autoUpdate": false
        }))
        .unwrap();
        let flags = patch.into_flags("docker.io/team/writer:v1").unwrap();
        assert_eq!(flags.env, Some(Vec::new()));
        assert_eq!(flags.auto_update, Some(false));
        assert!(flags.host.is_none());
        assert!(flags.smtp_server.is_none());
    }

    #[test]
    fn api_settings_decode_once_tls_and_memory_field_spellings() {
        let settings: DeploySettings = serde_json::from_value(serde_json::json!({
            "host": "writer.example.test",
            "disableTLS": true,
            "resources": {"cpus": 2, "memoryMB": 512}
        }))
        .unwrap();

        assert_eq!(settings.disable_tls, Some(true));
        assert_eq!(
            settings.resources.as_ref().map(|value| value.memory_mb),
            Some(512)
        );
    }

    #[actix_web::test]
    async fn conflict_errors_are_stable_and_do_not_echo_hostnames() {
        let response = error_response(&OnceError::HostConflict("secret.example.test".into()));
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = actix_web::body::to_bytes(response.into_body())
            .await
            .unwrap();
        assert!(
            !String::from_utf8(body.to_vec())
                .unwrap()
                .contains("secret.example.test")
        );
    }

    #[actix_web::test]
    async fn health_is_public_and_real_list_requires_a_valid_bearer_key() {
        let (state, removed_data, requested_tails) = api_state();
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .route("/up", web::get().to(health))
                .configure(configure_app),
        )
        .await;

        let response =
            actix_test::call_service(&app, actix_test::TestRequest::get().uri("/up").to_request())
                .await;
        assert_eq!(response.status(), StatusCode::OK);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = actix_test::read_body(response).await;
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("unauthorized"));
        assert!(!body.contains("test-secret"));

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps")
                .insert_header(("Authorization", "Bearer wrong-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(body[0]["host"], "writer.example.test");
        assert_eq!(body[0]["image"], "example.test/writer:v1");
        assert_eq!(body[0]["running"], true);
        assert_eq!(body[0]["isServer"], false);
        assert!(body[0].get("env").is_none());
        assert!(body[0].get("registry").is_none());
        assert!(!body.to_string().contains("test-secret"));

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::post()
                .uri("/api/v1/apps")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({
                    "image": "example.test/new:v2",
                    "settings": {
                        "host": "new.example.test",
                        "env": {"MODE": "test"}
                    }
                }))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let deployed: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(deployed["host"], "new.example.test");
        assert_eq!(deployed["image"], "example.test/new:v2");

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::patch()
                .uri("/api/v1/apps/writer.example.test")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({
                    "image": "example.test/writer:v2",
                    "settings": {"autoUpdate": false}
                }))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let updated: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(updated["host"], "writer.example.test");
        assert_eq!(updated["image"], "example.test/writer:v2");

        for (action, expected_running) in [("start", true), ("stop", false), ("restart", true)] {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::post()
                    .uri(&format!("/api/v1/apps/writer.example.test/{action}"))
                    .insert_header(("Authorization", "Bearer test-secret"))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value = actix_test::read_body_json(response).await;
            assert_eq!(body["running"], expected_running);
        }

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::delete()
                .uri("/api/v1/apps/writer.example.test")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::delete()
                .uri("/api/v1/apps/writer.example.test?remove_data=true")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(*removed_data.lock().unwrap(), [false, true]);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::post()
                .uri("/api/v1/apps/writer.example.test/exec")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({"command":["sh","-c","exit 7"]}))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let output: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(output["exitCode"], 7);
        assert_eq!(output["stdout"], "stdout");
        assert_eq!(output["stderr"], "stderr");
        assert_eq!(output["truncated"], false);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::post()
                .uri("/api/v1/apps/writer.example.test/exec")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({"command":[]}))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let oversized = serde_json::json!({
            "image": "example.test/writer:v1",
            "settings": {
                "host": "writer.example.test",
                "env": {"LARGE": "x".repeat(super::MAX_API_REQUEST_BYTES)}
            }
        })
        .to_string();
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::post()
                .uri("/api/v1/apps")
                .insert_header(("Authorization", "Bearer test-secret"))
                .insert_header(("Content-Type", "application/json"))
                .set_payload(oversized)
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = actix_test::read_body(response).await;
        assert!(
            String::from_utf8(body.to_vec())
                .unwrap()
                .contains("payload_too_large")
        );

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/logs?tail=not-a-number")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/logs?tail=999")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let logs: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(logs["output"], "app log");
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/logs")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*requested_tails.lock().unwrap(), [500, 100]);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/logs?timestamps=true")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let logs: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(logs["output"], "2026-11-21T14:03:04.123456789Z app log");

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/logs?timestamps=maybe")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn validates_environment_names_and_values_before_docker_sees_them() {
        assert!(valid_env_name("DATABASE_URL"));
        assert!(valid_env_name("_private2"));
        assert!(!valid_env_name("2FA_SECRET"));
        assert!(!valid_env_name("BAD-NAME"));
        assert!(!valid_env_name("KEY=VALUE"));
        assert!(!valid_env_name(""));

        let valid = BTreeMap::from([("MODE".to_owned(), "a value with spaces".to_owned())]);
        assert!(validate_env(&valid).is_ok());
        let nul_value = BTreeMap::from([("MODE".to_owned(), "a\0b".to_owned())]);
        assert!(validate_env(&nul_value).is_err());
        let bad_name = BTreeMap::from([("BAD NAME".to_owned(), "x".to_owned())]);
        assert!(validate_env(&bad_name).is_err());
    }

    #[actix_web::test]
    async fn environment_routes_replace_custom_variables_and_reject_bad_names() {
        let (state, _removed_data, _requested_tails) = api_state();
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .configure(configure_app),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/env")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test/env")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let environment: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(environment["env"]["MODE"], "test");
        assert!(
            environment["reserved"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("PORT"))
        );

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::put()
                .uri("/api/v1/apps/writer.example.test/env")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({
                    "env": {"MODE": "production", "API_TOKEN": "abc"}
                }))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let saved: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(saved["env"]["API_TOKEN"], "abc");

        for body in [
            serde_json::json!({"env": {"BAD-NAME": "x"}}),
            serde_json::json!({"env": {"MODE": "a\u{0}b"}}),
        ] {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::put()
                    .uri("/api/v1/apps/writer.example.test/env")
                    .insert_header(("Authorization", "Bearer test-secret"))
                    .set_json(body)
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = actix_test::read_body(response).await;
            assert!(
                String::from_utf8(body.to_vec())
                    .unwrap()
                    .contains("invalid_request")
            );
        }

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::put()
                .uri("/api/v1/apps/writer.example.test/env")
                .insert_header(("Authorization", "Bearer test-secret"))
                .set_json(serde_json::json!({"env": {"PORT": "8080"}}))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = actix_test::read_body(response).await;
        assert!(
            String::from_utf8(body.to_vec())
                .unwrap()
                .contains("reserved_environment")
        );

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps/writer.example.test")
                .insert_header(("Authorization", "Bearer test-secret"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let detail: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(detail["host"], "writer.example.test");
        assert_eq!(detail["isServer"], false);
        assert_eq!(detail["disableTLS"], false);
        assert_eq!(detail["resources"]["memoryMB"], 256);
        assert_eq!(detail["registry"]["username"], "registry-user");
        assert!(detail["registry"].get("password").is_none());
        assert!(detail["smtp"].get("password").is_none());
    }

    #[cfg(feature = "docker-tests")]
    #[actix_web::test]
    async fn namespace_manager_reads_a_fresh_real_docker_namespace() {
        use super::NamespaceManager;
        use crate::commands::once::{docker::DockerEngine, namespace::Namespace};

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let namespace_name = format!("ino-api-read-{}-{suffix}", std::process::id());
        let engine = Arc::new(DockerEngine::connect().unwrap());
        let namespace = Namespace::restore(engine, namespace_name).await.unwrap();
        let manager = Arc::new(NamespaceManager::new(Arc::new(tokio::sync::Mutex::new(
            namespace,
        ))));
        let state = ApiState::new("docker-test-key".into(), manager);
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .route("/up", web::get().to(health))
                .configure(configure_app),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/v1/apps")
                .insert_header(("Authorization", "Bearer docker-test-key"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let apps: serde_json::Value = actix_test::read_body_json(response).await;
        assert_eq!(apps, serde_json::json!([]));
    }
}
