use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{self, BufRead, Write},
    path::Path,
    time::Duration,
};

use serde::Deserialize;

use crate::commands::{
    new,
    release::{self, DeploymentTarget},
};

const ENV_FILE: &str = ".ino.env";
const ENV_TEMPLATE: &str = "# Local Ino deployment settings. Never commit this file.\n# Every KEY=VALUE besides INO_API_KEY is passed to the remote app as its environment.\nINO_API_KEY=\n";

#[derive(Deserialize)]
struct AppSummary {
    host: String,
}

struct LocalEnv {
    api_key: String,
    app_env: HashMap<String, String>,
}

pub fn ensure() -> Result<(), Box<dyn Error>> {
    let dockerfile =
        fs::read_to_string("Dockerfile").map_err(|error| format!("reading Dockerfile: {error}"))?;
    let metadata = release::parse_image_metadata(&dockerfile)?;
    let target = metadata.deployment.ok_or(
        "Dockerfile must declare ino.deploy.server and ino.deploy.host labels to ensure a remote app",
    )?;
    let local = read_local_env()?;
    let image = format!("{}:{}", metadata.remote, new::current_version()?);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(ensure_app(&target, &local, &image))
}

fn read_local_env() -> Result<LocalEnv, Box<dyn Error>> {
    ensure_gitignored()?;
    let path = Path::new(ENV_FILE);
    if !path.exists() {
        fs::write(path, ENV_TEMPLATE)?;
        return Err(format!(
            "created {ENV_FILE}; set INO_API_KEY and the app environment in it and run this command again"
        )
        .into());
    }

    let mut api_key = None;
    let mut app_env = HashMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(format!("{ENV_FILE} lines must be KEY=VALUE").into());
        };
        let name = name.trim();
        let value = value.trim().trim_matches(['"', '\'']).to_owned();
        if name == "INO_API_KEY" {
            api_key = Some(value);
        } else {
            app_env.insert(name.to_owned(), value);
        }
    }

    let api_key = std::env::var("INO_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .or_else(|| api_key.filter(|key| !key.is_empty()))
        .ok_or_else(|| {
            format!("set INO_API_KEY in the environment or {ENV_FILE} and run this command again")
        })?;
    Ok(LocalEnv { api_key, app_env })
}

fn ensure_gitignored() -> io::Result<()> {
    let path = Path::new(".gitignore");
    let mut contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    if contents.lines().any(|line| line.trim() == ENV_FILE) {
        return Ok(());
    }
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    contents.push_str(ENV_FILE);
    contents.push('\n');
    fs::write(path, contents)
}

async fn ensure_app(
    target: &DeploymentTarget,
    local: &LocalEnv,
    image: &str,
) -> Result<(), Box<dyn Error>> {
    let api_key = local.api_key.as_str();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(150))
        .build()?;
    let endpoint = release::application_collection_endpoint(&target.server)?;

    let response = client
        .get(endpoint.clone())
        .bearer_auth(api_key)
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!(
            "deployment server rejected the app list (HTTP {})",
            response.status()
        )
        .into());
    }
    let apps: Vec<AppSummary> = response.json().await?;
    if apps.iter().any(|app| app.host == target.host) {
        println!(
            "app {} already exists on {}; release with `ino` to update it",
            target.host, target.server
        );
        return Ok(());
    }

    if !confirm(&format!(
        "App {} does not exist on {}. Create it from {image}? [y/N] ",
        target.host, target.server
    ))? {
        return Err("app creation cancelled".into());
    }

    let response = client
        .post(endpoint)
        .bearer_auth(api_key)
        .json(&serde_json::json!({
            "image": image,
            "settings": {"host": target.host, "env": local.app_env},
        }))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!(
            "deployment server could not create the app (HTTP {})",
            response.status()
        )
        .into());
    }
    println!("created {} from {image}", target.host);
    Ok(())
}

fn confirm(prompt: &str) -> io::Result<bool> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
