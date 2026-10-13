use std::{ffi::OsString, path::PathBuf, process::Command};

use super::error::OnceError;

pub fn run() -> Result<(), OnceError> {
    let status = if let Some(script) = std::env::var_os("INO_SELF_UPDATE_SCRIPT") {
        run_script(PathBuf::from(script))?
    } else {
        run_cargo_update()?
    };

    if !status.success() {
        return Err(OnceError::CommandExit(status.code().unwrap_or(1)));
    }
    println!("Ino updated");
    Ok(())
}

fn run_script(script: PathBuf) -> Result<std::process::ExitStatus, OnceError> {
    Command::new(&script).status().map_err(|error| {
        OnceError::Context(
            crate::error::ContextError::new(
                format!("starting self-update script `{}`", script.display()),
                error,
            )
            .with_suggestion("check that the script exists and is executable"),
        )
    })
}

fn run_cargo_update() -> Result<std::process::ExitStatus, OnceError> {
    let repository = option_env!("CARGO_PKG_REPOSITORY")
        .filter(|repository| !repository.is_empty())
        .ok_or_else(|| OnceError::Io("Ino repository URL is not configured".into()))?;

    let args: [OsString; 4] = [
        "install".into(),
        "--git".into(),
        repository.into(),
        "--force".into(),
    ];
    Command::new("cargo")
        .args(args)
        .arg("--locked")
        .status()
        .map_err(|error| {
            OnceError::Context(
                crate::error::ContextError::new("starting Cargo to update Ino", error)
                    .with_suggestion("install Rust and ensure `cargo` is available on PATH"),
            )
        })
}
