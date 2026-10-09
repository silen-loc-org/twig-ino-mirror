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
}
