//! The Deploy tab's Git flow. The console clones the repository on this
//! machine and runs `ino` in the clone, with `--events json`, to release and
//! deploy it. The release is the CLI's own code, so a terminal and the console
//! do the same steps. This module starts that process and turns its events
//! into job events the page shows.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::PoisonError,
    thread,
};

use actix_web::{HttpResponse, http::StatusCode, web};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    ConsoleState,
    jobs::{Busy, Job},
    service,
};
use crate::commands::{new, release};

const REPOS_DIR: &str = "repos";
const ERROR_TAIL_LINES: usize = 5;

#[derive(Deserialize)]
struct CheckBody {
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseBody {
    url: String,
    action: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct AfterQuery {
    #[serde(default)]
    after: usize,
}

/// The fields of a server app summary that the console reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSummary {
    host: String,
    image: String,
    running: bool,
}

/// The server and key the console manages, copied for a job thread.
#[derive(Clone)]
struct Server {
    origin: String,
    api_key: String,
    client: reqwest::Client,
}

/// A deploy target from the Dockerfile's ino.deploy labels, checked against the
/// server this console manages.
struct Target {
    server: String,
    host: String,
}

/// What a clone holds and what its Dockerfile declares.
struct Inspection {
    folder: PathBuf,
    branch: String,
    commit: String,
    subject: String,
    version: String,
    image: String,
    labels: Option<release::DeploymentTarget>,
}

/// An error the page shows for a request: the HTTP status, a stable code and a
/// message.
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

pub async fn start_check(state: web::Data<ConsoleState>, body: web::Bytes) -> HttpResponse {
    let request: CheckBody = match parse(&body) {
        Ok(request) => request,
        Err(failure) => return failure.into_response(),
    };
    let url = match validate_url(&request.url) {
        Ok(url) => url,
        Err(failure) => return failure.into_response(),
    };
    let server = server_of(&state);
    start(&state, "check", move |job| check_job(job, &url, &server))
}

pub async fn start_release(state: web::Data<ConsoleState>, body: web::Bytes) -> HttpResponse {
    let request: ReleaseBody = match parse(&body) {
        Ok(request) => request,
        Err(failure) => return failure.into_response(),
    };
    let url = match validate_url(&request.url) {
        Ok(url) => url,
        Err(failure) => return failure.into_response(),
    };
    if request.action != "create" && request.action != "update" {
        return Failure::new(
            StatusCode::BAD_REQUEST,
            "invalid_action",
            "the action must be create or update",
        )
        .into_response();
    }
    let environment = match environment_file(&request.env) {
        Ok(text) => text,
        Err(failure) => return failure.into_response(),
    };
    let action = request.action;
    let server = server_of(&state);
    start(&state, "release", move |job| {
        release_job(job, &url, &action, &environment, &server)
    })
}

/// The job's status and the events after the index the page already has.
pub async fn status(
    state: web::Data<ConsoleState>,
    path: web::Path<String>,
    query: web::Query<AfterQuery>,
) -> HttpResponse {
    let jobs = state.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    match jobs.find(&path) {
        Some(job) => HttpResponse::Ok().json(job.snapshot(query.after)),
        None => Failure::new(
            StatusCode::NOT_FOUND,
            "job_not_found",
            "that job is not known",
        )
        .into_response(),
    }
}

fn start<F>(state: &ConsoleState, kind: &'static str, work: F) -> HttpResponse
where
    F: FnOnce(&Job) -> Result<Value, String> + Send + 'static,
{
    let mut jobs = state.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    match jobs.start(kind, work) {
        Ok(id) => HttpResponse::Accepted().json(json!({ "id": id })),
        Err(Busy) => Failure::new(
            StatusCode::CONFLICT,
            "busy",
            "another deploy step is still running",
        )
        .into_response(),
    }
}

fn server_of(state: &ConsoleState) -> Server {
    Server {
        origin: state.origin().to_owned(),
        api_key: state.api_key.clone(),
        client: state.client.clone(),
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

/// Checks the environment the page sends and turns it into the `KEY=VALUE`
/// lines the release reads from its standard input.
fn environment_file(env: &BTreeMap<String, String>) -> Result<String, Failure> {
    let mut text = String::new();
    for (name, value) in env {
        let mut characters = name.chars();
        let valid_name = characters
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && characters.all(|character| character.is_ascii_alphanumeric() || character == '_');
        if !valid_name {
            return Err(Failure::new(
                StatusCode::BAD_REQUEST,
                "invalid_env",
                format!("{name:?} is not a valid variable name"),
            ));
        }
        if value.contains(['\n', '\r', '\0']) {
            return Err(Failure::new(
                StatusCode::BAD_REQUEST,
                "invalid_env",
                format!("the value of {name} must be on one line"),
            ));
        }
        text.push_str(name);
        text.push('=');
        text.push_str(value);
        text.push('\n');
    }
    Ok(text)
}

/// Folder name per URL: its readable part, then a hash so two URLs never share a clone.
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

/// The tag of an image reference. Digests are ignored, and a missing tag means
/// `latest`, as Docker reads it.
fn image_tag(reference: &str) -> &str {
    let name = reference.split('@').next().unwrap_or(reference);
    let leaf_start = name.rfind('/').map_or(0, |slash| slash + 1);
    match name[leaf_start..].find(':') {
        Some(colon) => &name[leaf_start + colon + 1..],
        None => "latest",
    }
}

fn check_job(job: &Job, url: &str, server: &Server) -> Result<Value, String> {
    let inspection = clone_and_inspect(job, url)?;
    let (target, problem) = match deploy_target(inspection.labels.as_ref(), &server.origin) {
        Ok(target) => (Some(target), None),
        Err(problem) => (None, Some(problem)),
    };
    let deployed = match &target {
        Some(target) => {
            job.step(&format!("Checking {} on {}", target.host, target.server));
            find_deployed(server, &target.host)?
        }
        None => None,
    };
    Ok(json!({
        "folder": inspection.folder,
        "branch": inspection.branch,
        "commit": inspection.commit,
        "subject": inspection.subject,
        "version": inspection.version,
        "image": inspection.image,
        "target": target.map(|target| json!({ "server": target.server, "host": target.host })),
        "problem": problem,
        "deployed": deployed,
    }))
}

fn release_job(
    job: &Job,
    url: &str,
    action: &str,
    environment: &str,
    server: &Server,
) -> Result<Value, String> {
    let inspection = clone_and_inspect(job, url)?;
    let target = deploy_target(inspection.labels.as_ref(), &server.origin)?;

    let mut command = Command::new(
        std::env::current_exe().map_err(|error| format!("finding the ino program: {error}"))?,
    );
    command
        .current_dir(&inspection.folder)
        .env("INO_API_KEY", &server.api_key)
        .args(["--events", "json"]);
    let stdin = if action == "create" {
        command.args(["once", "remote", "create", "--env-file", "-", "--yes"]);
        Stdio::piped()
    } else {
        command.arg("auto");
        Stdio::null()
    };
    job.step(&format!(
        "{} {} on {}",
        if action == "create" {
            "Creating"
        } else {
            "Releasing and deploying"
        },
        target.host,
        target.server
    ));
    run_ino(job, command.stdin(stdin), environment, action == "create")
}

/// Runs `ino` and turns its JSON events into job events. The job succeeds
/// only when the process exits cleanly after its `done` event.
fn run_ino(
    job: &Job,
    command: &mut Command,
    environment: &str,
    send_environment: bool,
) -> Result<Value, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("starting ino: {error}"))?;
    if send_environment && let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(environment.as_bytes());
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let mut done: Option<Value> = None;
    let mut failure: Option<String> = None;
    thread::scope(|scope| {
        if let Some(stderr) = stderr {
            scope.spawn(move || {
                read_lines(stderr, |line| job.output("stderr", line));
            });
        }
        if let Some(stdout) = stdout {
            read_lines(stdout, |line| match serde_json::from_str::<Value>(line) {
                Ok(event) if event["type"].is_string() => {
                    match event["type"].as_str() {
                        Some("done") => done = Some(event.clone()),
                        Some("error") => {
                            failure = event["message"].as_str().map(str::to_owned);
                        }
                        _ => {}
                    }
                    job.push(event);
                }
                _ => job.output("stdout", line),
            });
        }
    });

    let status = child
        .wait()
        .map_err(|error| format!("waiting for ino: {error}"))?;
    match done {
        Some(done) if status.success() => Ok(done),
        _ => Err(failure.unwrap_or_else(|| format!("ino stopped with {status}"))),
    }
}

/// Clones or updates the repository, then reads what the clone holds.
fn clone_and_inspect(job: &Job, url: &str) -> Result<Inspection, String> {
    job.step("Cloning or updating the repository");
    let root = service::state_dir()
        .map(|state| state.join(REPOS_DIR))
        .map_err(|error| error.to_string())?;
    let folder = root.join(folder_name(url));
    if folder.join(".git").is_dir() {
        run_git(
            job,
            git(Some(&folder)).args(["fetch", "--progress", "--prune", "origin"]),
            "fetching the repository",
        )?;
        run_git(
            job,
            git(Some(&folder)).args(["remote", "set-head", "origin", "--auto"]),
            "finding the default branch",
        )?;
        run_git(
            job,
            git(Some(&folder)).args(["reset", "--hard", "origin/HEAD"]),
            "resetting the clone",
        )?;
        run_git(
            job,
            git(Some(&folder)).args(["clean", "-ffdx"]),
            "cleaning the clone",
        )?;
    } else {
        if folder.exists() {
            fs::remove_dir_all(&folder)
                .map_err(|error| format!("clearing an incomplete clone: {error}"))?;
        }
        fs::create_dir_all(&root)
            .map_err(|error| format!("creating the repository folder: {error}"))?;
        let mut command = git(None);
        command
            .args(["clone", "--progress", "--", url])
            .arg(&folder);
        run_git(job, &mut command, "cloning the repository")?;
    }
    inspect_folder(&folder)
}

/// Reads the Dockerfile's labels and the commit and version of the clone.
fn inspect_folder(folder: &Path) -> Result<Inspection, String> {
    let dockerfile = fs::read_to_string(folder.join("Dockerfile"))
        .map_err(|error| format!("the repository needs a Dockerfile at its root: {error}"))?;
    let metadata = release::parse_image_metadata(&dockerfile).map_err(|error| error.to_string())?;

    let repository =
        git2::Repository::open(folder).map_err(|error| format!("reading the clone: {error}"))?;
    let head = repository
        .head()
        .map_err(|error| format!("reading HEAD: {error}"))?;
    let branch = head.shorthand().unwrap_or("HEAD").to_owned();
    let commit = head
        .peel_to_commit()
        .map_err(|error| format!("resolving HEAD: {error}"))?;
    let subject = String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned();
    let info = new::version_info_in(folder).map_err(|error| error.to_string())?;

    Ok(Inspection {
        folder: folder.to_path_buf(),
        branch,
        commit: info.commit_hash,
        subject,
        version: info.semver.to_string(),
        image: metadata.remote,
        labels: metadata.deployment,
    })
}

/// The labels' target, if it is on the server this console manages.
fn deploy_target(
    labels: Option<&release::DeploymentTarget>,
    origin: &str,
) -> Result<Target, String> {
    let Some(labels) = labels else {
        return Err(
            "the Dockerfile needs ino.deploy.server and ino.deploy.host labels to deploy this repository"
                .to_owned(),
        );
    };
    let server = labels.server.as_str().trim_end_matches('/').to_owned();
    if server != origin {
        return Err(format!(
            "the Dockerfile deploys to {server}, but this console manages {origin}"
        ));
    }
    Ok(Target {
        server,
        host: labels.host.clone(),
    })
}

/// The app on the server with this host: its tag and whether it runs.
fn find_deployed(server: &Server, host: &str) -> Result<Option<Value>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("starting a request: {error}"))?;
    let apps: Vec<AppSummary> = runtime.block_on(async {
        let response = server
            .client
            .get(format!("{}/api/v1/apps", server.origin))
            .bearer_auth(&server.api_key)
            .send()
            .await
            .map_err(|_| "the Ino server could not be reached".to_owned())?;
        if !response.status().is_success() {
            return Err(format!(
                "the Ino server rejected the app list ({})",
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|error| format!("reading the app list: {error}"))
    })?;
    Ok(apps
        .into_iter()
        .find(|app| app.host == host)
        .map(|app| json!({ "version": image_tag(&app.image), "running": app.running })))
}

fn git(folder: Option<&Path>) -> Command {
    let mut command = Command::new("git");
    if let Some(folder) = folder {
        command.arg("-C").arg(folder);
    }
    command.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    command
}

/// Runs git, sending its progress to the job as it arrives. A failure reports
/// git's last error lines.
fn run_git(job: &Job, command: &mut Command, action: &str) -> Result<(), String> {
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("running git: {error}"))?;
    let lines = match child.stderr.take() {
        Some(stderr) => read_lines(stderr, |line| job.output("stderr", line)),
        None => Vec::new(),
    };
    let status = child
        .wait()
        .map_err(|error| format!("waiting for git: {error}"))?;
    if status.success() {
        return Ok(());
    }
    let tail = lines[lines.len().saturating_sub(ERROR_TAIL_LINES)..].join("\n");
    Err(format!("{action}:\n{tail}"))
}

/// Calls `each` with every line of `source`. Carriage returns end a line too,
/// so progress that rewrites one line still arrives as it is written. Returns
/// all lines.
fn read_lines(source: impl Read, mut each: impl FnMut(&str)) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = Vec::new();
    for byte in BufReader::new(source).bytes() {
        let Ok(byte) = byte else { break };
        if byte == b'\n' || byte == b'\r' {
            if !current.is_empty() {
                let line = String::from_utf8_lossy(&current).into_owned();
                each(&line);
                lines.push(line);
                current.clear();
            }
        } else {
            current.push(byte);
        }
    }
    if !current.is_empty() {
        let line = String::from_utf8_lossy(&current).into_owned();
        each(&line);
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::Path, process::Command};

    use super::{
        deploy_target, environment_file, folder_name, image_tag, inspect_folder, validate_url,
    };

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

    /// Writes a project with its labels and commits it. The note changes with
    /// each message so every call makes a new commit.
    fn commit_project(folder: &Path, version: &str, message: &str) {
        std::fs::write(
            folder.join("Cargo.toml"),
            format!("[package]\nname = \"sample\"\nversion = \"{version}\"\n"),
        )
        .unwrap();
        std::fs::write(
            folder.join("Dockerfile"),
            "FROM scratch\nLABEL remote=\"example/sample\" \\\n      ino.deploy.server=\"http://127.0.0.1:9911\" \\\n      ino.deploy.host=\"sample.example.com\"\n",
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
    fn reads_the_tag_of_an_image_reference() {
        assert_eq!(image_tag("silenloc/ino:1.2.1"), "1.2.1");
        assert_eq!(image_tag("silenloc/ino"), "latest");
        assert_eq!(image_tag("registry.example.com:5000/team/app"), "latest");
        assert_eq!(image_tag("team/app:2@sha256:abc"), "2");
    }

    #[test]
    fn environment_lines_are_checked_before_they_reach_the_release() {
        let mut env = BTreeMap::new();
        env.insert("RAILS_ENV".to_owned(), "production".to_owned());
        env.insert("_TOKEN".to_owned(), "a=b".to_owned());
        assert_eq!(
            environment_file(&env).ok().unwrap(),
            "RAILS_ENV=production\n_TOKEN=a=b\n"
        );

        env.insert("1BAD".to_owned(), "x".to_owned());
        assert!(environment_file(&env).is_err());
        env.remove("1BAD");
        env.insert("OK".to_owned(), "line\nbreak".to_owned());
        assert!(environment_file(&env).is_err());
    }

    #[test]
    fn labels_must_name_this_console_server() {
        let labels = crate::commands::release::DeploymentTarget {
            server: reqwest::Url::parse("https://ino.example.com").unwrap(),
            host: "app.example.com".to_owned(),
        };
        assert!(deploy_target(Some(&labels), "https://ino.example.com").is_ok());
        assert!(deploy_target(Some(&labels), "https://other.example.com").is_err());
        assert!(deploy_target(None, "https://ino.example.com").is_err());
    }

    #[test]
    fn clones_then_updates_a_repository_and_reads_its_version() {
        let source = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        git_in(source.path(), &["init", "-q"]);
        commit_project(source.path(), "0.3.0", "feat: first");

        let url = source.path().to_str().unwrap();
        let folder = root.path().join(folder_name(url));
        std::fs::create_dir_all(root.path()).unwrap();
        let output = Command::new("git")
            .args(["clone", "-q", "--", url])
            .arg(&folder)
            .status()
            .unwrap();
        assert!(output.success());
        let first = inspect_folder(&folder).unwrap();
        assert_eq!(first.version, "0.3.0");
        assert_eq!(first.subject, "feat: first");
        assert_eq!(first.image, "example/sample");
        assert!(first.labels.is_some());

        // Without a version bump the version stays, as `ino release` leaves it.
        commit_project(source.path(), "0.3.0", "fix: second");
        git_in(&folder, &["fetch", "-q", "origin"]);
        git_in(&folder, &["reset", "-q", "--hard", "origin/HEAD"]);
        let second = inspect_folder(&folder).unwrap();
        assert_ne!(second.commit, first.commit);
        assert_eq!(second.version, "0.3.0");
    }
}
