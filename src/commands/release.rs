use std::{
    collections::HashMap, error::Error, fs, net::IpAddr, path::Path, process::Command,
    time::Duration,
};

use crate::error::ContextError;

use super::{
    binaries,
    new::{self, Bump, ProjectKind},
    progress::{self, Spinner},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Clone)]
pub struct ImageMetadata {
    pub remote: String,
    pub deployment: Option<DeploymentTarget>,
}

#[derive(Debug, Clone)]
pub struct DeploymentTarget {
    pub server: reqwest::Url,
    pub host: String,
}

#[derive(Debug, Clone)]
pub enum DeployAction {
    Update,
    Create {
        api_key: String,
        env: HashMap<String, String>,
    },
}

struct DeploymentContext {
    target: DeploymentTarget,
    api_key: String,
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl DeploymentContext {
    fn prepare(target: DeploymentTarget, action: &DeployAction) -> Result<Self, Box<dyn Error>> {
        let api_key = match action {
            DeployAction::Update => std::env::var("INO_API_KEY")
                .ok()
                .filter(|key| !key.is_empty())
                .ok_or("INO_API_KEY must be set for an opted-in deployment")?,
            DeployAction::Create { api_key, .. } => api_key.clone(),
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(150))
            .build()
            .map_err(|error| ContextError::new("configuring deployment HTTP client", error))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| ContextError::new("starting deployment runtime", error))?;
        Ok(Self {
            target,
            api_key,
            client,
            runtime,
        })
    }

    fn check_presence(&self, action: &DeployAction) -> Result<(), Box<dyn Error>> {
        self.runtime.block_on(check_app_presence(
            &self.client,
            &self.target,
            &self.api_key,
            action,
        ))
    }

    fn deploy(&self, action: &DeployAction, image: &str) -> Result<(), Box<dyn Error>> {
        match action {
            DeployAction::Update => self.runtime.block_on(update_deployment(
                &self.client,
                &self.target,
                &self.api_key,
                image,
            )),
            DeployAction::Create { env, .. } => self.runtime.block_on(create_app(
                &self.client,
                &self.target,
                &self.api_key,
                image,
                env,
            )),
        }
    }
}

pub fn run(requested_bump: Bump) -> Result<(), Box<dyn Error>> {
    run_release(requested_bump, &DeployAction::Update)
}

#[allow(clippy::too_many_lines)]
pub fn run_release(requested_bump: Bump, action: &DeployAction) -> Result<(), Box<dyn Error>> {
    let bump = match requested_bump {
        Bump::Auto => auto_bump()?,
        explicit => explicit,
    };
    let project = ProjectKind::detect()?;
    // Loaded before the version bump so a missing Twig token fails the release
    // before anything is built, pushed, or deployed.
    let upload = binaries::load()?;
    let old_version = new::current_version()?;
    let mut version = old_version;
    version.bump(bump);
    let version = version.to_string();
    let metadata = if std::path::Path::new("Dockerfile").is_file() {
        let dockerfile = fs::read_to_string("Dockerfile").map_err(|error| {
            ContextError::new("reading `Dockerfile` for release image metadata", error)
        })?;
        Some(parse_image_metadata(&dockerfile).map_err(|error| {
            ContextError::new(
                "parsing release image metadata from `Dockerfile`",
                std::io::Error::other(error.to_string()),
            )
        })?)
    } else {
        None
    };
    let docker_image = metadata.as_ref().map(|metadata| metadata.remote.clone());
    let target = metadata
        .as_ref()
        .and_then(|metadata| metadata.deployment.clone());
    if target.is_none() && matches!(action, DeployAction::Create { .. }) {
        return Err(
            "creating a remote app requires ino.deploy.server and ino.deploy.host labels in the Dockerfile"
                .into(),
        );
    }
    let deployment = target
        .map(|target| DeploymentContext::prepare(target, action))
        .transpose()?;
    // Checked before any version bump, image push, or commit, so a failed check
    // leaves nothing half-released.
    if let Some(deployment) = &deployment {
        deployment.check_presence(action).map_err(|error| {
            ContextError::new(
                format!("checking `{}` before releasing", deployment.target.host),
                std::io::Error::other(error.to_string()),
            )
        })?;
    }

    // Bump both package version records before building. Cargo.lock is part of
    // the release commit so the tree is clean when the release finishes. Zig
    // keeps its version only in build.zig.zon.
    update_manifest_version(project, &version)?;
    if project == ProjectKind::Rust {
        update_lockfile_package_version(&version)?;
    }
    if let Some(image) = &docker_image {
        progress::step(&format!("Building and pushing {image}:{version}"));
        build_and_push_image(Path::new("."), image, &version)?;
    }
    if let Some(upload) = &upload {
        upload.publish(&version)?;
    }
    stage_release_files()?;
    commit_release(&version)?;
    progress::step("Pushing release commit");
    run_command("git", &["push"])?;

    if let (Some(deployment), Some(remote)) = (&deployment, &docker_image) {
        let image = format!("{remote}:{version}");
        deployment.deploy(action, &image).map_err(|error| {
            ContextError::new(
                format!("deploying image `{image}` to `{}`", deployment.target.host),
                std::io::Error::other(error.to_string()),
            )
        })?;
        let outcome = match action {
            DeployAction::Update => "deployed",
            DeployAction::Create { .. } => "created",
        };
        progress::done(
            &format!(
                "bumped {} to {version}; released {image}; {outcome} {}",
                project.manifest_path(),
                deployment.target.host
            ),
            json!({
                "version": version,
                "image": image,
                "host": deployment.target.host,
                "action": outcome,
            }),
        );
        return Ok(());
    }

    if let Some(image) = docker_image {
        progress::done(
            &format!(
                "bumped {} to {version}; released {image}:{version}",
                project.manifest_path()
            ),
            json!({ "version": version, "image": format!("{image}:{version}"), "host": null, "action": null }),
        );
    } else {
        progress::done(
            &format!(
                "bumped {} to {version}; skipped Docker build (no Dockerfile found)",
                project.manifest_path()
            ),
            json!({ "version": version, "image": null, "host": null, "action": null }),
        );
    }
    Ok(())
}

fn stage_release_files() -> Result<(), Box<dyn Error>> {
    run_command("git", &["add", "-A"])
}

fn commit_release(version: &str) -> Result<(), Box<dyn Error>> {
    let message = format!("chore: release {version}");
    run_command("git", &["commit", "-m", message.as_str()])
}

pub fn parse_image_metadata(dockerfile: &str) -> Result<ImageMetadata, Box<dyn Error>> {
    let labels = dockerfile_labels(dockerfile);
    let remote = labels
        .get("remote")
        .filter(|image| !image.is_empty())
        .cloned()
        .ok_or("Dockerfile must define an image name with LABEL remote=<image>")?;
    let server = labels
        .get("ino.deploy.server")
        .filter(|value| !value.is_empty());
    let host = labels
        .get("ino.deploy.host")
        .filter(|value| !value.is_empty());
    let deployment =
        match (server, host) {
            (None, None) => None,
            (Some(server), Some(host)) => Some(DeploymentTarget {
                server: parse_deployment_server(server)?,
                host: validate_deployment_host(host)?,
            }),
            _ => return Err(
                "Dockerfile deployment opt-in requires both ino.deploy.server and ino.deploy.host"
                    .into(),
            ),
        };

    Ok(ImageMetadata { remote, deployment })
}

fn dockerfile_labels(dockerfile: &str) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    let mut instruction = String::new();

    for line in dockerfile.lines() {
        let line = line.trim();
        if instruction.is_empty() && (line.is_empty() || line.starts_with('#')) {
            continue;
        }

        let continued = line.ends_with('\\');
        instruction.push_str(line.trim_end_matches('\\'));
        instruction.push(' ');
        if continued {
            continue;
        }

        let mut tokens = instruction.split_whitespace();
        if tokens
            .next()
            .is_some_and(|directive| directive.eq_ignore_ascii_case("LABEL"))
        {
            for token in tokens {
                if let Some(("remote", value)) = token.split_once('=') {
                    labels.insert(
                        "remote".to_owned(),
                        value.trim_matches(['"', '\'']).to_owned(),
                    );
                } else if let Some((key @ ("ino.deploy.server" | "ino.deploy.host"), value)) =
                    token.split_once('=')
                {
                    labels.insert(key.to_owned(), value.trim_matches(['"', '\'']).to_owned());
                }
            }
        }
        instruction.clear();
    }

    labels
}

pub(crate) fn parse_deployment_server(value: &str) -> Result<reqwest::Url, Box<dyn Error>> {
    let mut url = reqwest::Url::parse(value)?;
    let host = url
        .host_str()
        .ok_or("deployment server URL requires a hostname")?;
    let local_http = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if url.scheme() != "https" && !(url.scheme() == "http" && local_http) {
        return Err(
            "deployment server URL must use HTTPS (HTTP is allowed only for loopback)".into(),
        );
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(
            "deployment server URL must be an origin without credentials, path, query, or fragment"
                .into(),
        );
    }
    url.set_path("");
    Ok(url)
}

fn validate_deployment_host(value: &str) -> Result<String, Box<dyn Error>> {
    let valid = value.len() <= 253
        && !value.is_empty()
        && value.split('.').all(|label| {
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
        return Err("deployment target host is invalid".into());
    }
    Ok(value.to_owned())
}

#[derive(Deserialize)]
struct DeploymentStatus {
    host: String,
    image: String,
    running: bool,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    code: String,
    message: String,
}

async fn rejection_detail(response: reqwest::Response) -> String {
    let status = response.status();
    match response.json::<ErrorBody>().await {
        Ok(body) => format!(
            "HTTP {status}: {} ({})",
            body.error.message, body.error.code
        ),
        Err(_) => format!("HTTP {status}"),
    }
}

pub async fn deployed_hosts(
    client: &reqwest::Client,
    target: &DeploymentTarget,
    api_key: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let response = client
        .get(application_collection_endpoint(&target.server)?)
        .bearer_auth(api_key)
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!(
            "deployment server rejected the app list ({})",
            rejection_detail(response).await
        )
        .into());
    }
    let apps: Vec<DeploymentStatus> = response.json().await?;
    Ok(apps.into_iter().map(|app| app.host).collect())
}

async fn check_app_presence(
    client: &reqwest::Client,
    target: &DeploymentTarget,
    api_key: &str,
    action: &DeployAction,
) -> Result<(), Box<dyn Error>> {
    let present = deployed_hosts(client, target, api_key)
        .await?
        .contains(&target.host);
    match (action, present) {
        (DeployAction::Update, false) => Err(format!(
            "app {} does not exist on {}; create it first with `ino once remote create`",
            target.host, target.server
        )
        .into()),
        (DeployAction::Create { .. }, true) => Err(format!(
            "app {} already exists on {}; release with `ino` to update it",
            target.host, target.server
        )
        .into()),
        _ => Ok(()),
    }
}

pub async fn create_app(
    client: &reqwest::Client,
    target: &DeploymentTarget,
    api_key: &str,
    image: &str,
    env: &HashMap<String, String>,
) -> Result<(), Box<dyn Error>> {
    let _spinner = Spinner::start(format!("Creating {} on {}", target.host, target.server));
    let response = client
        .post(application_collection_endpoint(&target.server)?)
        .bearer_auth(api_key)
        .timeout(Duration::from_secs(130))
        .json(&serde_json::json!({
            "image": image,
            "settings": {"host": target.host, "env": env},
        }))
        .send()
        .await?;
    if response.status().is_success() {
        return Ok(());
    }
    Err(format!(
        "deployment server could not create the app ({})",
        rejection_detail(response).await
    )
    .into())
}

pub async fn update_deployment(
    client: &reqwest::Client,
    target: &DeploymentTarget,
    api_key: &str,
    image: &str,
) -> Result<(), Box<dyn Error>> {
    let response = {
        let _spinner = Spinner::start(format!("Updating {}", target.host));
        client
            .patch(application_endpoint(&target.server, &target.host)?)
            .bearer_auth(api_key)
            .timeout(Duration::from_secs(130))
            .json(&serde_json::json!({"image": image}))
            .send()
            .await
    };

    match response {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) if response.status().is_client_error() => Err(format!(
            "deployment server rejected the update ({})",
            rejection_detail(response).await
        )
        .into()),
        Ok(_) | Err(_) => confirm_deployment(client, target, api_key, image).await,
    }
}

async fn confirm_deployment(
    client: &reqwest::Client,
    target: &DeploymentTarget,
    api_key: &str,
    image: &str,
) -> Result<(), Box<dyn Error>> {
    let endpoint = application_collection_endpoint(&target.server)?;
    let _spinner = Spinner::start(format!("Waiting for {} to run {image}", target.host));
    let deadline = tokio::time::Instant::now() + Duration::from_mins(2);
    loop {
        if let Ok(response) = client
            .get(endpoint.clone())
            .bearer_auth(api_key)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                || response.status() == reqwest::StatusCode::FORBIDDEN
            {
                return Err(
                    "deployment server rejected credentials while confirming the update".into(),
                );
            }
            if response.status().is_success()
                && let Ok(apps) = response.json::<Vec<DeploymentStatus>>().await
                && apps
                    .iter()
                    .any(|app| app.host == target.host && app.image == image && app.running)
            {
                return Ok(());
            }
        }

        if tokio::time::Instant::now() >= deadline {
            return Err("deployment server did not confirm the requested image is running".into());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub fn application_collection_endpoint(
    base: &reqwest::Url,
) -> Result<reqwest::Url, Box<dyn Error>> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| "deployment server URL cannot be used as a base URL")?
        .clear()
        .extend(["api", "v1", "apps"]);
    Ok(url)
}

fn application_endpoint(base: &reqwest::Url, host: &str) -> Result<reqwest::Url, Box<dyn Error>> {
    let mut url = application_collection_endpoint(base)?;
    url.path_segments_mut()
        .map_err(|()| "deployment server URL cannot be used as a base URL")?
        .push(host);
    Ok(url)
}

fn auto_bump() -> Result<Bump, Box<dyn Error>> {
    let repository = git2::Repository::discover(".").map_err(|error| {
        ContextError::new(
            "finding the project Git repository for automatic release",
            error,
        )
        .with_suggestion("run the release command from inside a Git working tree")
    })?;
    let commit = repository
        .head()
        .map_err(|error| {
            ContextError::new(
                "reading the current Git commit for automatic release",
                error,
            )
        })?
        .peel_to_commit()
        .map_err(|error| {
            ContextError::new(
                "resolving the current Git commit for automatic release",
                error,
            )
        })?;
    Ok(infer_bump(commit.message().unwrap_or_default()))
}

fn infer_bump(message: &str) -> Bump {
    let (header, body) = message.split_once('\n').unwrap_or((message, ""));
    let header = header.trim();
    let prefix = header.split_once(':').map_or(header, |(prefix, _)| prefix);
    if prefix.ends_with('!')
        || body
            .lines()
            .any(|line| line.starts_with("BREAKING CHANGE:"))
    {
        return Bump::Major;
    }

    let kind = prefix
        .trim_end_matches('!')
        .split_once('(')
        .map_or(prefix.trim_end_matches('!'), |(kind, _)| kind);
    match kind {
        "feat" | "perf" => Bump::Minor,
        // An automatic release always advances the version. Fixes, chores,
        // and unrecognized commit styles default to patch.
        _ => Bump::Patch,
    }
}

fn update_manifest_version(project: ProjectKind, version: &str) -> Result<(), Box<dyn Error>> {
    match project {
        ProjectKind::Rust => update_cargo_manifest_version(version),
        ProjectKind::Zig => update_zig_manifest_version(version),
    }
}

fn update_cargo_manifest_version(version: &str) -> Result<(), Box<dyn Error>> {
    let path = std::path::Path::new("Cargo.toml");
    let manifest = fs::read_to_string(path).map_err(|error| {
        ContextError::new(
            format!("reading project manifest `{}` for release", path.display()),
            error,
        )
    })?;
    let mut in_package = false;
    let mut updated = false;
    let mut lines = Vec::new();

    for line in manifest.lines() {
        if line.trim() == "[package]" {
            in_package = true;
        } else if line.trim_start().starts_with('[') {
            in_package = false;
        }

        if in_package && line.trim_start().starts_with("version =") && !updated {
            let indentation = &line[..line.len() - line.trim_start().len()];
            lines.push(format!("{indentation}version = \"{version}\""));
            updated = true;
        } else {
            lines.push(line.to_owned());
        }
    }

    if !updated {
        return Err("Cargo.toml has no [package].version".into());
    }

    let mut contents = lines.join("\n");
    if manifest.ends_with('\n') {
        contents.push('\n');
    }
    write_manifest(path, "toml.tmp", &contents)
}

fn update_zig_manifest_version(version: &str) -> Result<(), Box<dyn Error>> {
    let path = std::path::Path::new("build.zig.zon");
    let manifest = fs::read_to_string(path).map_err(|error| {
        ContextError::new(
            format!("reading project manifest `{}` for release", path.display()),
            error,
        )
    })?;
    let updated = zig_manifest_with_version(&manifest, version)?;
    write_manifest(path, "zon.tmp", &updated)
}

fn zig_manifest_with_version(manifest: &str, version: &str) -> Result<String, Box<dyn Error>> {
    let mut updated = false;
    let mut lines = Vec::new();

    for line in manifest.lines() {
        let trimmed = line.trim_start();
        let is_version = trimmed
            .strip_prefix(".version")
            .map(str::trim_start)
            .is_some_and(|value| value.starts_with('='));
        if is_version && !updated {
            let indentation = &line[..line.len() - trimmed.len()];
            let comma = if trimmed.ends_with(',') { "," } else { "" };
            lines.push(format!("{indentation}.version = \"{version}\"{comma}"));
            updated = true;
        } else {
            lines.push(line.to_owned());
        }
    }

    if !updated {
        return Err("build.zig.zon has no .version".into());
    }

    let mut contents = lines.join("\n");
    if manifest.ends_with('\n') {
        contents.push('\n');
    }
    Ok(contents)
}

fn write_manifest(
    path: &std::path::Path,
    temporary_extension: &str,
    contents: &str,
) -> Result<(), Box<dyn Error>> {
    let temporary_path = path.with_extension(temporary_extension);
    fs::write(&temporary_path, contents).map_err(|error| {
        ContextError::new(
            format!(
                "writing temporary release manifest `{}`",
                temporary_path.display()
            ),
            error,
        )
    })?;
    fs::rename(&temporary_path, path).map_err(|error| {
        ContextError::new(
            format!("replacing project manifest `{}`", path.display()),
            error,
        )
    })?;
    Ok(())
}

fn update_lockfile_package_version(version: &str) -> Result<(), Box<dyn Error>> {
    let manifest = fs::read_to_string("Cargo.toml").map_err(|error| {
        ContextError::new(
            "reading `Cargo.toml` to identify the release package",
            error,
        )
    })?;
    let package_name = manifest_package_name(&manifest)?;
    let path = std::path::Path::new("Cargo.lock");
    let contents = fs::read_to_string(path).map_err(|error| {
        ContextError::new(
            format!("reading lockfile `{}` for release", path.display()),
            error,
        )
    })?;
    let updated = lockfile_with_package_version(&contents, &package_name, version)?;
    let temporary_path = path.with_extension("lock.tmp");
    fs::write(&temporary_path, updated).map_err(|error| {
        ContextError::new(
            format!(
                "writing temporary release lockfile `{}`",
                temporary_path.display()
            ),
            error,
        )
    })?;
    fs::rename(&temporary_path, path).map_err(|error| {
        ContextError::new(format!("replacing lockfile `{}`", path.display()), error)
    })?;
    Ok(())
}

fn manifest_package_name(manifest: &str) -> Result<String, Box<dyn Error>> {
    let mut in_package = false;

    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }

        if in_package
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "name"
        {
            let name = value.trim().trim_matches(['"', '\'']);
            if !name.is_empty() {
                return Ok(name.to_owned());
            }
            return Err("Cargo.toml [package].name is empty".into());
        }
    }

    Err("Cargo.toml has no [package].name".into())
}

fn lockfile_with_package_version(
    contents: &str,
    target_package_name: &str,
    version: &str,
) -> Result<String, Box<dyn Error>> {
    let mut lines = contents.lines().map(str::to_owned).collect::<Vec<_>>();
    let mut package_name = None;
    let mut has_source = false;
    let mut version_line = None;
    let mut updated = false;

    for index in 0..=lines.len() {
        let next_package = index == lines.len() || lines[index].trim() == "[[package]]";
        if next_package {
            if package_name.as_deref() == Some(target_package_name) && !has_source {
                let Some(version_line) = version_line else {
                    return Err(format!(
                        "Cargo.lock package `{target_package_name}` has no version"
                    )
                    .into());
                };
                lines[version_line] = format!("version = \"{version}\"");
                updated = true;
                break;
            }
            package_name = None;
            has_source = false;
            version_line = None;
            continue;
        }

        let line = lines[index].trim();
        if package_name.is_none()
            && let Some(value) = line.strip_prefix("name = ")
        {
            package_name = Some(value.trim_matches('"').to_owned());
        } else if line.starts_with("source = ") {
            has_source = true;
        } else if line.starts_with("version = ") {
            version_line = Some(index);
        }
    }

    if !updated {
        return Err(
            format!("Cargo.lock has no workspace package named `{target_package_name}`").into(),
        );
    }

    let mut result = lines.join("\n");
    if contents.ends_with('\n') {
        result.push('\n');
    }
    Ok(result)
}

/// Builds the Dockerfile in `dir` and pushes it under the version and `latest` tags.
pub(crate) fn build_and_push_image(
    dir: &Path,
    image: &str,
    version: &str,
) -> Result<(), Box<dyn Error>> {
    run_command_in(
        dir,
        "docker",
        &[
            "buildx",
            "build",
            "--provenance=false",
            "--push",
            "-t",
            &format!("{image}:{version}"),
            "-t",
            &format!("{image}:latest"),
            ".",
        ],
    )
}

fn run_command(program: &str, args: &[&str]) -> Result<(), Box<dyn Error>> {
    run_command_in(Path::new("."), program, args)
}

fn run_command_in(dir: &Path, program: &str, args: &[&str]) -> Result<(), Box<dyn Error>> {
    let status = progress::run_command(Command::new(program).current_dir(dir).args(args))
        .map_err(|error| ContextError::new(format!("starting `{program}` for release"), error))?;
    if !status.success() {
        return Err(ContextError::new(
            format!("running `{program}` for release"),
            std::io::Error::other(format!("command exited with status {status}")),
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        net::TcpListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use crate::error::format_cli_error;
    use actix_web::{
        App, HttpRequest, HttpResponse, HttpServer, http::StatusCode, http::header::AUTHORIZATION,
        web,
    };
    use serde_json::{Value, json};

    use super::{
        Bump, DeployAction, DeploymentTarget, check_app_presence, create_app, infer_bump,
        lockfile_with_package_version, manifest_package_name, parse_image_metadata, run_command,
        update_deployment, zig_manifest_with_version,
    };

    #[cfg(unix)]
    #[test]
    fn missing_release_tool_reports_program_and_os_cause() {
        let error = run_command("ino-tool-that-does-not-exist", &[]).unwrap_err();
        let report = format_cli_error(error.as_ref());

        assert!(report.contains("starting `ino-tool-that-does-not-exist` for release"));
        assert!(report.contains("Caused by:"));
        assert!(report.contains("No such file or directory"));
    }

    #[test]
    fn automatic_bump_uses_conventional_commit_type() {
        assert_eq!(infer_bump("feat(ui): add a menu"), Bump::Minor);
        assert_eq!(infer_bump("perf: cache lookup"), Bump::Minor);
        assert_eq!(infer_bump("fix: correct parsing"), Bump::Patch);
        assert_eq!(infer_bump("chore: release 1.2.3"), Bump::Patch);
    }

    #[test]
    fn automatic_bump_detects_breaking_changes() {
        assert_eq!(infer_bump("feat!: remove old API"), Bump::Major);
        assert_eq!(
            infer_bump("feat: update API\n\nBREAKING CHANGE: callers must migrate"),
            Bump::Major
        );
    }

    #[test]
    fn docker_image_name_comes_from_remote_label() {
        assert_eq!(
            parse_image_metadata("FROM scratch\nLABEL remote=\"silenloc/fig\"\n")
                .unwrap()
                .remote,
            "silenloc/fig"
        );
        assert_eq!(
            parse_image_metadata("FROM scratch\nLABEL maintainer=team remote='silenloc/app'\n")
                .unwrap()
                .remote,
            "silenloc/app"
        );
        assert!(parse_image_metadata("FROM scratch\n").is_err());
    }

    #[test]
    fn release_lockfile_sync_updates_only_the_manifest_package_version() {
        let lockfile = concat!(
            "version = 4\n\n",
            "[[package]]\nname = \"sample-app\"\nversion = \"0.2.4\"\ndependencies = []\n\n",
            "[[package]]\nname = \"sample-app\"\nversion = \"1.2.3\"\nsource = \"registry+https://example.test\"\n"
        );
        let updated = lockfile_with_package_version(lockfile, "sample-app", "0.2.5").unwrap();
        assert!(updated.contains("name = \"sample-app\"\nversion = \"0.2.5\""));
        assert!(updated.contains("name = \"sample-app\"\nversion = \"1.2.3\"\nsource"));
    }

    #[test]
    fn release_lockfile_sync_uses_the_root_manifest_package_name() {
        assert_eq!(
            manifest_package_name(
                "[package]\nname = \"sample-app\"\nversion = \"0.2.4\"\n\n[workspace]\nmembers = []\n"
            )
            .unwrap(),
            "sample-app"
        );
    }

    #[test]
    fn zig_release_updates_only_the_version_field() {
        let manifest = concat!(
            ".{\n",
            "    .name = .sample_app,\n",
            "    .version = \"0.4.2\",\n",
            "    .minimum_zig_version = \"0.14.0\",\n",
            "    .dependencies = .{},\n",
            "    .paths = .{\".\"},\n",
            "}\n"
        );
        let updated = zig_manifest_with_version(manifest, "0.5.0").unwrap();

        assert_eq!(
            updated,
            concat!(
                ".{\n",
                "    .name = .sample_app,\n",
                "    .version = \"0.5.0\",\n",
                "    .minimum_zig_version = \"0.14.0\",\n",
                "    .dependencies = .{},\n",
                "    .paths = .{\".\"},\n",
                "}\n"
            )
        );
    }

    #[test]
    fn zig_release_rejects_a_manifest_without_a_version() {
        let manifest = ".{\n    .name = .sample_app,\n}\n";
        let error = zig_manifest_with_version(manifest, "0.5.0").unwrap_err();
        assert!(error.to_string().contains("build.zig.zon has no .version"));
    }

    #[test]
    fn release_commit_includes_cargo_lock_and_leaves_tree_clean() {
        use std::{fs, process::Command};

        let repository = tempfile::tempdir().unwrap();
        let git = |arguments: &[&str]| {
            Command::new("git")
                .args(arguments)
                .current_dir(repository.path())
                .output()
                .unwrap()
        };
        assert!(git(&["init", "--quiet"]).status.success());
        assert!(git(&["config", "user.name", "Ino Test"]).status.success());
        assert!(
            git(&["config", "user.email", "ino-test@example.invalid"])
                .status
                .success()
        );
        fs::write(repository.path().join("README.md"), "before\n").unwrap();
        fs::write(repository.path().join("Cargo.lock"), "lock-before\n").unwrap();
        assert!(git(&["add", "-A"]).status.success());
        assert!(
            git(&["commit", "--quiet", "-m", "initial"])
                .status
                .success()
        );

        fs::write(repository.path().join("README.md"), "after\n").unwrap();
        fs::write(repository.path().join("Cargo.lock"), "lock-after\n").unwrap();
        assert!(git(&["add", "-A"]).status.success());
        assert!(
            git(&["commit", "--quiet", "-m", "release"])
                .status
                .success()
        );

        let committed_lock = git(&["show", "HEAD:Cargo.lock"]);
        assert!(committed_lock.status.success());
        assert_eq!(
            String::from_utf8(committed_lock.stdout).unwrap(),
            "lock-after\n"
        );
        let worktree_status = git(&["status", "--porcelain"]);
        assert!(worktree_status.status.success());
        assert!(worktree_status.stdout.is_empty());
    }

    #[test]
    fn deployment_labels_are_explicit_paired_and_https_by_default() {
        let metadata = parse_image_metadata(
            "FROM scratch\nLABEL remote=owner/app \\\n+              ino.deploy.server=\"https://ino.example.test\" \\\n+              ino.deploy.host=\"writer.example.test\"\n",
        )
        .unwrap();
        assert_eq!(metadata.remote, "owner/app");
        let target = metadata.deployment.unwrap();
        assert_eq!(target.server.as_str(), "https://ino.example.test/");
        assert_eq!(target.host, "writer.example.test");

        assert!(
            parse_image_metadata(
                "LABEL remote=owner/app ino.deploy.server=https://ino.example.test\n"
            )
            .is_err()
        );
        assert!(parse_image_metadata(
            "LABEL remote=owner/app ino.deploy.server=http://ino.example.test ino.deploy.host=writer.example.test\n"
        )
        .is_err());
        assert!(parse_image_metadata(
            "LABEL remote=owner/app ino.deploy.server=http://127.0.0.1:8080 ino.deploy.host=writer.localhost\n"
        )
        .is_ok());

        let root = parse_image_metadata(include_str!("../../Dockerfile")).unwrap();
        assert_eq!(root.remote, "silenloc/ino");
        let deployment = root.deployment.unwrap();
        assert_eq!(deployment.server.as_str(), "https://ino.silenlocatelli.ch/");
        assert_eq!(deployment.host, "ino.silenlocatelli.ch");
    }

    #[derive(Clone)]
    struct FakeApiState {
        api_key: String,
        host: String,
        image: String,
        app_exists: bool,
        patch_status: StatusCode,
        patch_bodies: Arc<Mutex<Vec<Value>>>,
        post_status: StatusCode,
        post_bodies: Arc<Mutex<Vec<Value>>>,
        list_reads: Arc<AtomicUsize>,
    }

    fn fake_api(state: FakeApiState) -> (reqwest::Url, actix_web::dev::ServerHandle) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = HttpServer::new(move || {
            App::new()
                .app_data(web::Data::new(state.clone()))
                .route("/api/v1/apps/{host}", web::patch().to(fake_patch))
                .service(
                    web::resource("/api/v1/apps")
                        .route(web::get().to(fake_list))
                        .route(web::post().to(fake_post)),
                )
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);
        (
            reqwest::Url::parse(&format!("http://{address}")).unwrap(),
            handle,
        )
    }

    async fn fake_patch(
        request: HttpRequest,
        host: web::Path<String>,
        body: web::Json<Value>,
        state: web::Data<FakeApiState>,
    ) -> HttpResponse {
        if request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some(format!("Bearer {}", state.api_key).as_str())
            || host.as_str() != state.host
        {
            return HttpResponse::Unauthorized().finish();
        }
        state.patch_bodies.lock().unwrap().push(body.into_inner());
        HttpResponse::build(state.patch_status).finish()
    }

    async fn fake_post(
        request: HttpRequest,
        body: web::Json<Value>,
        state: web::Data<FakeApiState>,
    ) -> HttpResponse {
        if request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some(format!("Bearer {}", state.api_key).as_str())
        {
            return HttpResponse::Unauthorized().finish();
        }
        state.post_bodies.lock().unwrap().push(body.into_inner());
        if state.post_status.is_success() {
            return HttpResponse::build(state.post_status).finish();
        }
        HttpResponse::build(state.post_status).json(json!({
            "error": {
                "code": "backend_unavailable",
                "message": "the Docker deployment operation failed"
            }
        }))
    }

    async fn fake_list(request: HttpRequest, state: web::Data<FakeApiState>) -> HttpResponse {
        if request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some(format!("Bearer {}", state.api_key).as_str())
        {
            return HttpResponse::Unauthorized().finish();
        }
        state.list_reads.fetch_add(1, Ordering::SeqCst);
        if !state.app_exists {
            return HttpResponse::Ok().json(json!([]));
        }
        HttpResponse::Ok().json(json!([{
            "host": state.host,
            "image": state.image,
            "running": true
        }]))
    }

    fn fake_state(patch_status: StatusCode) -> FakeApiState {
        FakeApiState {
            api_key: "local-test-token".into(),
            host: "writer.example.test".into(),
            image: "owner/app:v2".into(),
            app_exists: true,
            patch_status,
            patch_bodies: Arc::new(Mutex::new(Vec::new())),
            post_status: StatusCode::CREATED,
            post_bodies: Arc::new(Mutex::new(Vec::new())),
            list_reads: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[actix_web::test]
    async fn deployment_client_patches_versioned_image_with_bearer_auth() {
        let state = fake_state(StatusCode::OK);
        let (server, handle) = fake_api(state.clone());
        let target = DeploymentTarget {
            server,
            host: state.host.clone(),
        };
        let client = reqwest::Client::new();

        update_deployment(&client, &target, &state.api_key, "owner/app:v3")
            .await
            .unwrap();

        assert_eq!(state.list_reads.load(Ordering::SeqCst), 0);
        assert_eq!(
            state.patch_bodies.lock().unwrap().as_slice(),
            [json!({"image": "owner/app:v3"})]
        );
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn deployment_client_confirms_self_update_after_gateway_failure() {
        let state = fake_state(StatusCode::BAD_GATEWAY);
        let (server, handle) = fake_api(state.clone());
        let target = DeploymentTarget {
            server,
            host: state.host.clone(),
        };
        let client = reqwest::Client::new();

        update_deployment(&client, &target, &state.api_key, &state.image)
            .await
            .unwrap();

        assert_eq!(state.list_reads.load(Ordering::SeqCst), 1);
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn remote_app_creation_posts_only_image_host_and_env() {
        let state = FakeApiState {
            app_exists: false,
            ..fake_state(StatusCode::OK)
        };
        let (server, handle) = fake_api(state.clone());
        let target = DeploymentTarget {
            server,
            host: state.host.clone(),
        };
        let client = reqwest::Client::new();
        let env = std::collections::HashMap::from([("MODE".to_owned(), "prod".to_owned())]);

        create_app(&client, &target, &state.api_key, "owner/app:v1", &env)
            .await
            .unwrap();

        assert_eq!(
            state.post_bodies.lock().unwrap().as_slice(),
            [json!({
                "image": "owner/app:v1",
                "settings": {"host": "writer.example.test", "env": {"MODE": "prod"}}
            })]
        );
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn remote_app_creation_reports_the_server_error_code() {
        let state = FakeApiState {
            app_exists: false,
            post_status: StatusCode::BAD_GATEWAY,
            ..fake_state(StatusCode::OK)
        };
        let (server, handle) = fake_api(state.clone());
        let target = DeploymentTarget {
            server,
            host: state.host.clone(),
        };
        let client = reqwest::Client::new();

        let error = create_app(
            &client,
            &target,
            &state.api_key,
            "owner/app:v1",
            &HashMap::new(),
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("HTTP 502"), "{message}");
        assert!(message.contains("backend_unavailable"), "{message}");
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn presence_check_stops_updates_for_missing_apps_and_creations_for_existing_apps() {
        let missing = FakeApiState {
            app_exists: false,
            ..fake_state(StatusCode::OK)
        };
        let (server, handle) = fake_api(missing.clone());
        let target = DeploymentTarget {
            server,
            host: missing.host.clone(),
        };
        let client = reqwest::Client::new();

        let error = check_app_presence(&client, &target, &missing.api_key, &DeployAction::Update)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("ino once remote create"));
        assert!(missing.patch_bodies.lock().unwrap().is_empty());
        check_app_presence(
            &client,
            &target,
            &missing.api_key,
            &DeployAction::Create {
                api_key: missing.api_key.clone(),
                env: HashMap::new(),
            },
        )
        .await
        .unwrap();
        handle.stop(true).await;

        let present = fake_state(StatusCode::OK);
        let (server, handle) = fake_api(present.clone());
        let target = DeploymentTarget {
            server,
            host: present.host.clone(),
        };
        check_app_presence(&client, &target, &present.api_key, &DeployAction::Update)
            .await
            .unwrap();
        let error = check_app_presence(
            &client,
            &target,
            &present.api_key,
            &DeployAction::Create {
                api_key: present.api_key.clone(),
                env: HashMap::new(),
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("already exists"));
        handle.stop(true).await;
    }
}
