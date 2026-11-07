use std::process::Command;

fn ino(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(args)
        .output()
        .expect("ino command should run")
}

#[test]
fn server_serve_requires_a_key_without_connecting_to_docker() {
    let output = Command::new(env!("CARGO_BIN_EXE_ino"))
        .args(["once", "server", "serve"])
        .env_remove("INO_API_KEY")
        .output()
        .expect("ino server command should run");

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("INO_API_KEY must be set"));
    assert!(!stderr.contains("Docker:"));
}

#[test]
fn server_setup_help_documents_host_version_and_internal_port() {
    let output = ino(&["once", "server", "setup", "--help"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("--host"));
    assert!(stdout.contains("--version"));
    assert!(stdout.contains("--port"));
}
