//! Deploys an app from a Git repository. The console clones the repository
//! into the Ino state directory on this machine, builds its Dockerfile with
//! the local Docker CLI, and pushes the image to the registry named by the
//! Dockerfile's `remote` label, as `ino release` does. The server then pulls
//! that image. Whether an app exists, and which version it runs, comes from
//! the server's app list, matched by image repository.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use actix_web::{HttpResponse, http::StatusCode, web};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{ConsoleState, service};
use crate::commands::{new, release};

const REPOS_DIR: &str = "repos";
const SHORT_HASH_LEN: usize = 12;
const ERROR_TAIL_LINES: usize = 12;

#[derive(Deserialize)]
struct InspectBody {
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeployBody {
    url: String,
    host: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default = "enabled")]
    tls: bool,
    #[serde(default)]
    auto_update: bool,
}

fn enabled() -> bool {
    true
}

/// The fields of a server app summary that the console reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSummary {
    name: String,
    host: String,
    image: String,
    running: bool,
}

/// What a clone holds: the image the Dockerfile names and the version a deploy
/// of its current commit would use.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Checkout {
    folder: PathBuf,
    branch: String,
    commit: String,
    subject: String,
    semver: Option<String>,
    image: String,
    version: String,
}

/// A server app that runs an image from this repository.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    name: String,
    host: String,
    version: String,
    running: bool,
    current: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RepoView {
    #[serde(flatten)]
    checkout: Checkout,
    deployments: Vec<Deployment>,
}

/// What a deploy does with the app list.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Create,
    Update { host: String, current: bool },
}

/// An error the page shows: the HTTP status, a stable code and a message.
#[derive(Debug)]
struct Failure {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn into_response(self) -> HttpResponse {
        HttpResponse::build(self.status).json(json!({
            "error": { "code": self.code, "message": self.message }
        }))
    }
}

impl From<reqwest::Error> for Failure {
    fn from(_: reqwest::Error) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "server_unreachable",
            "the Ino server could not be reached",
        )
    }
}

pub async fn inspect(state: web::Data<ConsoleState>, body: web::Bytes) -> HttpResponse {
    match run_inspect(&state, &body).await {
        Ok(view) => HttpResponse::Ok().json(view),
        Err(failure) => failure.into_response(),
    }
}

pub async fn deploy(state: web::Data<ConsoleState>, body: web::Bytes) -> HttpResponse {
    match run_deploy(&state, &body).await {
        Ok(outcome) => HttpResponse::Ok().json(outcome),
        Err(failure) => failure.into_response(),
    }
}

async fn run_inspect(state: &ConsoleState, body: &[u8]) -> Result<RepoView, Failure> {
    let request: InspectBody = parse(body)?;
    let url = validate_url(&request.url)?;
    let _guard = state.repo_lock.lock().await;
    let checkout = fetch_checkout(url).await?;
    let apps = list_apps(state).await?;
    let deployments = deployments_of(&apps, &checkout);
    Ok(RepoView {
        checkout,
        deployments,
    })
}

async fn run_deploy(state: &ConsoleState, body: &[u8]) -> Result<Value, Failure> {
    let request: DeployBody = parse(body)?;
    let url = validate_url(&request.url)?;
    let _guard = state.repo_lock.lock().await;
    let checkout = fetch_checkout(url).await?;
    let apps = list_apps(state).await?;
    let deployments = deployments_of(&apps, &checkout);
    let requested = request
        .host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty());
    let image = format!("{}:{}", checkout.image, checkout.version);

    match plan(&deployments, requested) {
        Plan::Update {
            host,
            current: true,
        } => Ok(json!({
            "action": "unchanged",
            "host": host,
            "version": checkout.version,
        })),
        Plan::Update {
            host,
            current: false,
        } => {
            build_and_push(&checkout, &image).await?;
            let app = update_app(state, &host, &image).await?;
            Ok(json!({
                "action": "updated",
                "version": checkout.version,
                "app": app_json(&app),
            }))
        }
        Plan::Create => {
            let host = requested.ok_or_else(|| {
                Failure::new(
                    StatusCode::BAD_REQUEST,
                    "host_required",
                    "enter the hostname for the new app",
                )
            })?;
            build_and_push(&checkout, &image).await?;
            let app = create_app(state, host, &image, &request).await?;
            Ok(json!({
                "action": "created",
                "version": checkout.version,
                "app": app_json(&app),
            }))
        }
    }
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body).map_err(|error| {
        Failure::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            format!("reading the request: {error}"),
        )
    })
}

/// Accepts the URL forms git clones over the network. Other transports, such
/// as `ext::` and `file://`, can run local commands, so they are refused, and
/// a leading dash would be read as a git option.
fn validate_url(raw: &str) -> Result<String, Failure> {
    let url = raw.trim();
    let invalid = |message: &str| Failure::new(StatusCode::BAD_REQUEST, "invalid_url", message);
    if url.is_empty() {
        return Err(invalid("enter the repository URL"));
    }
    if url.starts_with('-')
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid(
            "the repository URL must not contain spaces or start with a dash",
        ));
    }
    if ["https://", "http://", "ssh://"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
        || is_scp_like(url)
    {
        return Ok(url.to_owned());
    }
    Err(invalid(
        "use an https://, http://, ssh:// or user@host:path repository URL",
    ))
}

/// The `user@host:path` form git accepts for SSH.
fn is_scp_like(url: &str) -> bool {
    let Some((user_host, path)) = url.split_once(':') else {
        return false;
    };
    let Some((user, host)) = user_host.split_once('@') else {
        return false;
    };
    !user.is_empty() && !host.is_empty() && !path.is_empty()
}

/// A stable folder name per URL: its readable part, then a hash so that two
/// URLs never share a clone.
fn folder_name(url: &str) -> String {
    let mut readable = String::new();
    for character in url.chars() {
        if character.is_ascii_alphanumeric() {
            readable.push(character.to_ascii_lowercase());
        } else if !readable.ends_with('-') {
            readable.push('-');
        }
    }
    let readable: String = readable.trim_matches('-').chars().take(48).collect();
    format!("{readable}-{:016x}", fnv1a(url))
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Splits an image reference into its repository and tag. Digests are ignored,
/// and a missing tag means `latest`, as Docker reads it.
fn split_reference(reference: &str) -> (&str, &str) {
    let name = reference.split('@').next().unwrap_or(reference);
    let leaf_start = name.rfind('/').map_or(0, |slash| slash + 1);
    match name[leaf_start..].find(':') {
        Some(colon) => {
            let split = leaf_start + colon;
            (&name[..split], &name[split + 1..])
        }
        None => (name, "latest"),
    }
}

fn same_repository(image: &str, repository: &str) -> bool {
    let (name, _) = split_reference(image);
    strip_docker_hub(name) == strip_docker_hub(repository)
}

fn strip_docker_hub(name: &str) -> &str {
    name.strip_prefix("docker.io/")
        .or_else(|| name.strip_prefix("index.docker.io/"))
        .unwrap_or(name)
}

/// The image tag for a commit. A project with a manifest version uses it, then
/// the commit, so each commit gets its own tag. Projects without one use the
/// commit alone.
fn version_tag(semver: Option<&new::Semver>, commit: &str) -> String {
    let short = &commit[..SHORT_HASH_LEN.min(commit.len())];
    match semver {
        Some(semver) => format!("{semver}-{short}"),
        None => short.to_owned(),
    }
}

fn deployments_of(apps: &[AppSummary], checkout: &Checkout) -> Vec<Deployment> {
    apps.iter()
        .filter(|app| same_repository(&app.image, &checkout.image))
        .map(|app| {
            let (_, version) = split_reference(&app.image);
            Deployment {
                name: app.name.clone(),
                host: app.host.clone(),
                version: version.to_owned(),
                running: app.running,
                current: version == checkout.version,
            }
        })
        .collect()
}

/// Creates the app when no deployment runs this repository, or when the
/// requested host has none. Otherwise updates the requested deployment, or
/// the first one when no host is named.
fn plan(deployments: &[Deployment], requested: Option<&str>) -> Plan {
    let target = match requested {
        Some(host) => deployments
            .iter()
            .find(|deployment| deployment.host == host),
        None => deployments.first(),
    };
    match target {
        Some(deployment) => Plan::Update {
            host: deployment.host.clone(),
            current: deployment.current,
        },
        None => Plan::Create,
    }
}

fn app_json(app: &AppSummary) -> Value {
    json!({ "name": app.name, "host": app.host, "image": app.image, "running": app.running })
}

async fn fetch_checkout(url: String) -> Result<Checkout, Failure> {
    let root = repos_root()?;
    blocking(move || checkout_in(&root, &url)).await
}

fn repos_root() -> Result<PathBuf, Failure> {
    service::state_dir()
        .map(|state| state.join(REPOS_DIR))
        .map_err(|error| {
            Failure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "state_unavailable",
                error.to_string(),
            )
        })
}

/// Clones the repository into `root`, or brings an existing clone to the
/// default branch's latest commit.
fn checkout_in(root: &Path, url: &str) -> Result<Checkout, Failure> {
    let folder = root.join(folder_name(url));
    if folder.join(".git").is_dir() {
        run_git(
            git(Some(&folder)).args(["fetch", "--prune", "origin"]),
            "fetching the repository",
        )?;
        run_git(
            git(Some(&folder)).args(["remote", "set-head", "origin", "--auto"]),
            "finding the default branch",
        )?;
        run_git(
            git(Some(&folder)).args(["reset", "--hard", "origin/HEAD"]),
            "resetting the clone",
        )?;
        run_git(
            git(Some(&folder)).args(["clean", "-ffdx"]),
            "cleaning the clone",
        )?;
    } else {
        if folder.exists() {
            fs::remove_dir_all(&folder)
                .map_err(|error| io_failure("clearing an incomplete clone", &error))?;
        }
        fs::create_dir_all(root)
            .map_err(|error| io_failure("creating the repository folder", &error))?;
        let mut command = git(None);
        command.args(["clone", "--", url]).arg(&folder);
        run_git(&mut command, "cloning the repository")?;
    }
    inspect_folder(&folder)
}

/// Reads the Dockerfile's image name and the commit and version the clone holds.
fn inspect_folder(folder: &Path) -> Result<Checkout, Failure> {
    let dockerfile = fs::read_to_string(folder.join("Dockerfile")).map_err(|error| {
        Failure::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "missing_dockerfile",
            format!("the repository needs a Dockerfile at its root: {error}"),
        )
    })?;
    let metadata = release::parse_image_metadata(&dockerfile).map_err(|error| {
        Failure::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "missing_image_label",
            error.to_string(),
        )
    })?;

    let repository = git2::Repository::open(folder).map_err(|error| {
        Failure::new(
            StatusCode::BAD_GATEWAY,
            "git_failed",
            format!("reading the clone: {error}"),
        )
    })?;
    let head = repository.head().map_err(|error| {
        Failure::new(
            StatusCode::BAD_GATEWAY,
            "git_failed",
            format!("reading HEAD: {error}"),
        )
    })?;
    let branch = head.shorthand().unwrap_or("HEAD").to_owned();
    let commit = head.peel_to_commit().map_err(|error| {
        Failure::new(
            StatusCode::BAD_GATEWAY,
            "git_failed",
            format!("resolving HEAD: {error}"),
        )
    })?;
    let commit_id = commit.id().to_string();
    let subject = String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned();

    let semver = if new::ProjectKind::detect_in(folder).is_ok() {
        Some(new::current_version_in(folder).map_err(|error| {
            Failure::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_version",
                error.to_string(),
            )
        })?)
    } else {
        None
    };
    let version = version_tag(semver.as_ref(), &commit_id);

    Ok(Checkout {
        folder: folder.to_path_buf(),
        branch,
        commit: commit_id,
        subject,
        semver: semver.map(|semver| semver.to_string()),
        image: metadata.remote,
        version,
    })
}

async fn build_and_push(checkout: &Checkout, image: &str) -> Result<(), Failure> {
    let folder = checkout.folder.clone();
    let reference = image.to_owned();
    blocking(move || {
        let output = Command::new("docker")
            .current_dir(&folder)
            .args(["buildx", "build", "--provenance=false", "--push", "-t"])
            .arg(&reference)
            .arg(".")
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                Failure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "docker_unavailable",
                    format!("running docker buildx: {error}"),
                )
            })?;
        if output.status.success() {
            Ok(())
        } else {
            Err(Failure::new(
                StatusCode::BAD_GATEWAY,
                "build_failed",
                command_failure("docker could not build and push the image", &output),
            ))
        }
    })
    .await
}

async fn list_apps(state: &ConsoleState) -> Result<Vec<AppSummary>, Failure> {
    let response = state
        .client
        .get(format!("{}/api/v1/apps", state.origin()))
        .bearer_auth(&state.api_key)
        .send()
        .await?;
    server_json(response).await
}

async fn create_app(
    state: &ConsoleState,
    host: &str,
    image: &str,
    request: &DeployBody,
) -> Result<AppSummary, Failure> {
    let body = json!({
        "image": image,
        "settings": {
            "host": host,
            "disableTLS": !request.tls,
            "autoUpdate": request.auto_update,
            "env": request.env,
        },
    });
    let response = state
        .client
        .post(format!("{}/api/v1/apps", state.origin()))
        .bearer_auth(&state.api_key)
        .json(&body)
        .send()
        .await?;
    server_json(response).await
}

async fn update_app(state: &ConsoleState, host: &str, image: &str) -> Result<AppSummary, Failure> {
    let response = state
        .client
        .patch(format!("{}/api/v1/apps/{host}", state.origin()))
        .bearer_auth(&state.api_key)
        .json(&json!({ "image": image }))
        .send()
        .await?;
    server_json(response).await
}

/// Reads a server reply. Server errors keep their status, code and message.
async fn server_json<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, Failure> {
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = response.text().await?;
    if !status.is_success() {
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let code = value["error"]["code"].as_str().unwrap_or("server_error");
        let message = value["error"]["message"]
            .as_str()
            .unwrap_or("the Ino server rejected the request");
        return Err(Failure::new(status, server_code(code), message));
    }
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(
            StatusCode::BAD_GATEWAY,
            "server_response",
            format!("reading the server response: {error}"),
        )
    })
}

/// Server error codes are fixed strings; anything unknown is reported as a
/// generic server error.
fn server_code(code: &str) -> &'static str {
    match code {
        "host_conflict" => "host_conflict",
        "reserved_environment" => "reserved_environment",
        "application_state_conflict" => "application_state_conflict",
        "unauthorized" => "unauthorized",
        "not_found" => "not_found",
        _ => "server_error",
    }
}

fn git(folder: Option<&Path>) -> Command {
    let mut command = Command::new("git");
    if let Some(folder) = folder {
        command.arg("-C").arg(folder);
    }
    command.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    command
}

fn run_git(command: &mut Command, action: &str) -> Result<(), Failure> {
    let output = command.output().map_err(|error| {
        Failure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "git_unavailable",
            format!("running git: {error}"),
        )
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Failure::new(
            StatusCode::BAD_GATEWAY,
            "git_failed",
            command_failure(action, &output),
        ))
    }
}

fn io_failure(action: &str, error: &std::io::Error) -> Failure {
    Failure::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "io_failed",
        format!("{action}: {error}"),
    )
}

/// The error part of a failed command's output, for the page. Build progress
/// comes before the first error line, so the report starts there.
fn command_failure(action: &str, output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.contains("ERROR") || line.starts_with("fatal:"))
        .unwrap_or(lines.len().saturating_sub(ERROR_TAIL_LINES));
    let tail = lines[start..]
        .iter()
        .take(ERROR_TAIL_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if tail.trim().is_empty() {
        format!("{action} (exit status {})", output.status)
    } else {
        format!("{action}:\n{tail}")
    }
}

/// Runs blocking work (git, docker) off the async runtime.
async fn blocking<T, F>(work: F) -> Result<T, Failure>
where
    F: FnOnce() -> Result<T, Failure> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        Failure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "console_failed",
            format!("running a repository task: {error}"),
        )
    })?
}

#[cfg(test)]
mod tests {
    use std::{path::Path, process::Command};

    use super::{
        Checkout, Deployment, Plan, checkout_in, deployments_of, folder_name, plan,
        same_repository, split_reference, validate_url, version_tag,
    };
    use crate::commands::new::Semver;

    fn deployment(host: &str, version: &str, current: bool) -> Deployment {
        Deployment {
            name: host.to_owned(),
            host: host.to_owned(),
            version: version.to_owned(),
            running: true,
            current,
        }
    }

    fn git_in(folder: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    /// Writes a project and commits it. The note changes with each message so
    /// that every call makes a new commit.
    fn commit_project(folder: &Path, version: &str, message: &str) {
        std::fs::write(
            folder.join("Cargo.toml"),
            format!("[package]\nname = \"sample\"\nversion = \"{version}\"\n"),
        )
        .unwrap();
        std::fs::write(
            folder.join("Dockerfile"),
            "FROM scratch\nLABEL remote=\"example/sample\"\n",
        )
        .unwrap();
        std::fs::write(folder.join("NOTES.md"), format!("{message}\n")).unwrap();
        git_in(folder, &["add", "."]);
        git_in(folder, &["commit", "-q", "-m", message]);
    }

    #[test]
    fn accepts_network_git_urls_and_refuses_other_transports() {
        for url in [
            "https://git.example.com/team/app.git",
            "http://git.example.com/team/app",
            "ssh://git@git.example.com/team/app.git",
            "git@git.example.com:team/app.git",
            "  https://git.example.com/team/app  ",
        ] {
            assert!(validate_url(url).is_ok(), "{url} should be accepted");
        }
        for url in [
            "",
            "-oProxyCommand=evil",
            "file:///srv/git/app",
            "ext::sh -c touch",
            "ext::sh",
            "https://git.example.com/a b",
            "git@git.example.com",
        ] {
            assert!(validate_url(url).is_err(), "{url} should be refused");
        }
    }

    #[test]
    fn folder_names_are_stable_and_distinct_per_url() {
        let first = folder_name("https://git.example.com/team/app.git");
        assert_eq!(first, folder_name("https://git.example.com/team/app.git"));
        assert!(first.starts_with("https-git-example-com-team-app-git-"));
        assert_ne!(first, folder_name("https://git.example.com/team/app"));
        assert!(!first.contains('/'));
    }

    #[test]
    fn splits_repository_from_tag() {
        assert_eq!(
            split_reference("silenloc/ino:1.2.1"),
            ("silenloc/ino", "1.2.1")
        );
        assert_eq!(split_reference("silenloc/ino"), ("silenloc/ino", "latest"));
        assert_eq!(
            split_reference("registry.example.com:5000/team/app"),
            ("registry.example.com:5000/team/app", "latest")
        );
        assert_eq!(split_reference("team/app:2@sha256:abc"), ("team/app", "2"));
        assert_eq!(
            split_reference("team/app@sha256:abc"),
            ("team/app", "latest")
        );
    }

    #[test]
    fn matches_images_by_repository_across_docker_hub_prefixes() {
        assert!(same_repository("silenloc/ino:1.2.1", "silenloc/ino"));
        assert!(same_repository(
            "docker.io/silenloc/ino:1.2.1",
            "silenloc/ino"
        ));
        assert!(!same_repository("silenloc/ino-web:1.2.1", "silenloc/ino"));
    }

    #[test]
    fn version_tag_uses_manifest_version_and_commit() {
        let semver = Semver::parse("1.2.1").unwrap();
        assert_eq!(
            version_tag(Some(&semver), "0123456789abcdef0123"),
            "1.2.1-0123456789ab"
        );
        assert_eq!(version_tag(None, "0123456789abcdef0123"), "0123456789ab");
    }

    #[test]
    fn creates_when_no_deployment_runs_the_repository() {
        assert_eq!(plan(&[], None), Plan::Create);
        assert_eq!(
            plan(
                &[deployment("a.example.com", "1", true)],
                Some("b.example.com")
            ),
            Plan::Create
        );
    }

    #[test]
    fn updates_the_named_or_first_deployment() {
        let deployments = [
            deployment("a.example.com", "1", false),
            deployment("b.example.com", "2", true),
        ];
        assert_eq!(
            plan(&deployments, None),
            Plan::Update {
                host: "a.example.com".to_owned(),
                current: false,
            }
        );
        assert_eq!(
            plan(&deployments, Some("b.example.com")),
            Plan::Update {
                host: "b.example.com".to_owned(),
                current: true,
            }
        );
    }

    #[test]
    fn marks_deployments_running_the_current_version() {
        let checkout = Checkout {
            folder: Path::new("/tmp/clone").to_path_buf(),
            branch: "main".to_owned(),
            commit: "abc".to_owned(),
            subject: String::new(),
            semver: None,
            image: "example/sample".to_owned(),
            version: "1.0.0-abc".to_owned(),
        };
        let apps = [
            super::AppSummary {
                name: "sample".to_owned(),
                host: "sample.example.com".to_owned(),
                image: "example/sample:1.0.0-abc".to_owned(),
                running: true,
            },
            super::AppSummary {
                name: "other".to_owned(),
                host: "other.example.com".to_owned(),
                image: "example/other:1.0.0-abc".to_owned(),
                running: true,
            },
        ];
        let found = deployments_of(&apps, &checkout);
        assert_eq!(found.len(), 1);
        assert!(found[0].current);
        assert_eq!(found[0].host, "sample.example.com");
    }

    #[test]
    fn clones_then_updates_a_repository_to_its_latest_commit() {
        let source = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        git_in(source.path(), &["init", "-q"]);
        commit_project(source.path(), "0.3.0", "feat: first");

        let first = checkout_in(root.path(), source.path().to_str().unwrap()).unwrap();
        assert_eq!(first.image, "example/sample");
        assert_eq!(first.semver.as_deref(), Some("0.3.0"));
        assert!(first.version.starts_with("0.3.0-"));
        assert_eq!(first.subject, "feat: first");

        commit_project(source.path(), "0.3.0", "fix: second");
        let second = checkout_in(root.path(), source.path().to_str().unwrap()).unwrap();
        assert_eq!(second.folder, first.folder);
        assert_ne!(second.commit, first.commit);
        assert_ne!(second.version, first.version);
        assert_eq!(second.subject, "fix: second");
    }
}
