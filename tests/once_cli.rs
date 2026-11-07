use std::process::Command;

fn ino(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(args)
        .output()
        .expect("ino command should run")
}

#[test]
fn once_version_reports_ino_and_compatibility_versions() {
    let output = ino(&["once", "version"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(env!("CARGO_PKG_VERSION")));
    assert!(stdout.contains("Once compatibility v0.3.4"));
}

#[test]
fn once_without_command_prints_help_without_connecting_to_docker() {
    let output = ino(&["once"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: ino once"));
    assert!(stdout.contains("version"));
}

#[test]
fn once_help_lists_the_non_ui_command_tree() {
    let output = ino(&["once", "--help"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for command in [
        "background",
        "backup",
        "deploy",
        "exec",
        "keys",
        "list",
        "remove",
        "restore",
        "start",
        "stop",
        "teardown",
        "update",
        "self-update",
        "server",
        "version",
    ] {
        assert!(stdout.contains(command), "missing {command} in Once help");
    }
    assert!(!stdout.contains("--install"));
}

#[test]
fn once_server_help_lists_setup_and_serve_without_connecting_to_docker() {
    let output = ino(&["once", "server", "--help"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("setup"));
    assert!(stdout.contains("serve"));

    let output = ino(&["once", "server", "setup", "--help"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("--host"));
    assert!(stdout.contains("--version"));
    assert!(stdout.contains("--port"));
}

#[test]
fn top_level_help_keeps_existing_commands_and_lists_once() {
    let output = ino(&["--help"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for command in [
        "new", "skill", "exec", "auto", "patch", "minor", "major", "once",
    ] {
        assert!(stdout.contains(command), "missing {command} in help");
    }
}

#[test]
fn skill_command_prints_the_once_deployment_skill() {
    let output = ino(&["skill"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for instruction in [
        "name: ino-once-deploy",
        "LABEL remote=",
        "ino.deploy.server",
        "ino.deploy.host",
        "port 80",
        "`/up`",
        "`/storage`",
        "Cargo.toml",
        "Cargo.lock",
        "INO_API_KEY",
    ] {
        assert!(stdout.contains(instruction), "missing {instruction}");
    }
}

#[test]
fn clap_argument_errors_keep_their_usage_output() {
    let output = ino(&["once", "start"]);

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Usage:"));
    assert!(!stderr.contains("Caused by:"));
}

#[cfg(unix)]
#[test]
fn self_update_uses_configured_script_without_docker_and_propagates_exit_status() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("update-inō.sh");
    let marker = directory.path().join("called");
    fs::write(
        &script,
        "#!/bin/sh\nprintf called > \"$INO_TEST_UPDATE_MARKER\"\nexit \"${INO_TEST_UPDATE_EXIT:-0}\"\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(["once", "self-update"])
        .env("INO_SELF_UPDATE_SCRIPT", &script)
        .env("INO_TEST_UPDATE_MARKER", &marker)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(fs::read_to_string(&marker).unwrap(), "called");

    let output = Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(["once", "self-update"])
        .env("INO_SELF_UPDATE_SCRIPT", &script)
        .env("INO_TEST_UPDATE_MARKER", &marker)
        .env("INO_TEST_UPDATE_EXIT", "17")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(17));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("ino: updating Ino")
    );
}

#[cfg(unix)]
#[test]
fn missing_self_update_script_reports_script_path_and_cause() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("missing-update.sh");

    let output = Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(["once", "self-update"])
        .env("INO_SELF_UPDATE_SCRIPT", &script)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("starting self-update script"));
    assert_eq!(stderr.matches("starting self-update script").count(), 1);
    assert!(stderr.contains(script.to_string_lossy().as_ref()));
    assert!(stderr.contains("No such file or directory"));
    assert!(stderr.contains("Try: check that the script exists and is executable"));
}

#[cfg(unix)]
#[test]
fn exec_missing_program_reports_executable_and_recovery_hint() {
    let program = "ino-command-that-does-not-exist";
    let output = ino(&["exec", program]);

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("starting executable"));
    assert!(stderr.contains(program));
    assert!(stderr.contains("Caused by: No such file or directory"));
    assert!(stderr.contains("Try: check that the executable exists and is available on PATH"));
}
