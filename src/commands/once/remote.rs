use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{self, BufRead, IsTerminal, Read, Write},
    net::ToSocketAddrs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use crate::commands::{
    new::Bump,
    progress,
    release::{self, DeployAction, DeploymentTarget},
};

/// How `ino once remote create` gets its answers. Without options it asks on
/// the terminal. A scripted run, such as the Ino console's, passes them instead.
#[derive(Debug, Default)]
pub struct CreateOptions {
    /// `KEY=VALUE` lines for the app's environment. `-` reads them from stdin.
    pub env_file: Option<PathBuf>,
    /// Skip the confirmation prompts.
    pub yes: bool,
}

pub fn create(options: &CreateOptions) -> Result<(), Box<dyn Error>> {
    let (remote, target) = read_deployment()?;
    let api_key = read_api_key()?;
    let scripted = options.yes || options.env_file.is_some();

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

    if !host_resolves(&target.host) {
        let warning = format!(
            "{} does not resolve yet, so the first health check will likely fail and roll back.",
            target.host
        );
        if scripted {
            progress::notice(&warning);
        } else if !confirm(&format!("{warning} Continue? [y/N] "))? {
            return Err("app creation cancelled".into());
        }
    }

    let env = match &options.env_file {
        Some(path) => read_environment_file(path)?,
        None if scripted => HashMap::new(),
        None => read_environment()?,
    };
    let mut names = env.keys().cloned().collect::<Vec<_>>();
    names.sort();
    let environment = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    if !options.yes
        && !confirm(&format!(
            "Release {remote} and create {} on {} with environment variables: {environment}? This commits and pushes Git and the image. [y/N] ",
            target.host, target.server
        ))?
    {
        return Err("app creation cancelled".into());
    }

    release::run_release(Bump::Auto, &DeployAction::Create { api_key, env })
}

/// Reads `KEY=VALUE` lines from `path`, or from stdin when `path` is `-`.
/// Blank lines and lines starting with `#` are skipped. Error messages name
/// the line but never its value, since values are secrets.
fn read_environment_file(path: &Path) -> Result<HashMap<String, String>, Box<dyn Error>> {
    let text = if path == Path::new("-") {
        let mut text = String::new();
        io::stdin().lock().read_to_string(&mut text)?;
        text
    } else {
        fs::read_to_string(path)
            .map_err(|error| format!("reading environment file {}: {error}", path.display()))?
    };
    parse_environment(&text)
}

fn parse_environment(text: &str) -> Result<HashMap<String, String>, Box<dyn Error>> {
    let mut env = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match line.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                env.insert(key.trim().to_owned(), value.trim().to_owned());
            }
            _ => {
                return Err(
                    format!("environment file line {} must be KEY=VALUE", index + 1).into(),
                );
            }
        }
    }
    Ok(env)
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

#[cfg(test)]
mod tests {
    use super::parse_environment;

    #[test]
    fn reads_key_value_lines_and_skips_blanks_and_comments() {
        let env = parse_environment("# note\n\nRAILS_ENV = production\nTOKEN=a=b\n").unwrap();
        assert_eq!(env.get("RAILS_ENV").map(String::as_str), Some("production"));
        assert_eq!(env.get("TOKEN").map(String::as_str), Some("a=b"));
        assert_eq!(env.len(), 2);
    }

    #[test]
    fn names_the_line_of_a_malformed_entry_without_its_value() {
        let error = parse_environment("OK=1\nsecret-value-here\n").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("line 2"));
        assert!(!message.contains("secret-value-here"));
    }
}
