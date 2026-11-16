use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{self, BufRead, IsTerminal, Write},
    net::ToSocketAddrs,
    process::{Command, Stdio},
    time::Duration,
};

use crate::commands::{
    new::Bump,
    release::{self, DeployAction, DeploymentTarget},
};

pub fn create() -> Result<(), Box<dyn Error>> {
    let (remote, target) = read_deployment()?;
    let api_key = read_api_key()?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let hosts = runtime.block_on(release::deployed_hosts(&client, &target, &api_key))?;
    if hosts.contains(&target.host) {
        return Err(format!(
            "app {} already exists on {}; release with `ino` to update it",
            target.host, target.server
        )
        .into());
    }

    if !host_resolves(&target.host)
        && !confirm(&format!(
            "{} does not resolve yet, so the first health check will likely fail and roll back. Continue? [y/N] ",
            target.host
        ))?
    {
        return Err("app creation cancelled".into());
    }

    let env = read_environment()?;
    let mut names = env.keys().cloned().collect::<Vec<_>>();
    names.sort();
    let environment = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    if !confirm(&format!(
        "Release {remote} and create {} on {} with environment variables: {environment}? This commits and pushes Git and the image. [y/N] ",
        target.host, target.server
    ))? {
        return Err("app creation cancelled".into());
    }

    release::run_release(Bump::Auto, &DeployAction::Create { api_key, env })
}

fn read_deployment() -> Result<(String, DeploymentTarget), Box<dyn Error>> {
    let dockerfile =
        fs::read_to_string("Dockerfile").map_err(|error| format!("reading Dockerfile: {error}"))?;
    let metadata = release::parse_image_metadata(&dockerfile)?;
    let target = metadata.deployment.ok_or(
        "Dockerfile must declare ino.deploy.server and ino.deploy.host labels for a remote app",
    )?;
    Ok((metadata.remote, target))
}

pub(super) fn read_api_key() -> Result<String, Box<dyn Error>> {
    if let Some(key) = std::env::var("INO_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
    {
        return Ok(key);
    }
    let key = read_secret("Ino server API key: ")?;
    if key.is_empty() {
        return Err("an Ino server API key is required".into());
    }
    Ok(key)
}

fn read_environment() -> io::Result<HashMap<String, String>> {
    println!("App environment variables as KEY=VALUE, one per line. Enter a blank line to finish.");
    let mut env = HashMap::new();
    loop {
        let line = read_line("env> ")?;
        if line.is_empty() {
            return Ok(env);
        }
        match line.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                env.insert(key.trim().to_owned(), value.trim().to_owned());
            }
            _ => println!("expected KEY=VALUE"),
        }
    }
}

fn host_resolves(host: &str) -> bool {
    (host, 443)
        .to_socket_addrs()
        .is_ok_and(|mut addresses| addresses.next().is_some())
}

fn read_line(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn read_secret(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let hidden = io::stdin().is_terminal() && set_echo(false);
    let mut answer = String::new();
    let result = io::stdin().lock().read_line(&mut answer);
    if hidden {
        set_echo(true);
        println!();
    }
    result?;
    Ok(answer.trim().to_owned())
}

fn set_echo(enabled: bool) -> bool {
    Command::new("stty")
        .arg(if enabled { "echo" } else { "-echo" })
        .stdin(Stdio::inherit())
        .status()
        .is_ok_and(|status| status.success())
}

fn confirm(prompt: &str) -> io::Result<bool> {
    let answer = read_line(prompt)?;
    Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
}
