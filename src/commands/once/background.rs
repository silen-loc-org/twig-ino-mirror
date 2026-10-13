use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use super::{
    backup,
    cli::{BackgroundCommand, BackgroundRunArgs},
    docker::DockerEngine,
    error::OnceError,
    model::OnceState,
    namespace::Namespace,
    operations, proxy, updater,
};

use crate::error::ContextError;

const CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
const SYSTEMD_DIR: &str = "/etc/systemd/system";
const LAUNCHD_DIR: &str = "/Library/LaunchDaemons";
const LAUNCHD_PREFIX: &str = "com.basecamp.";

pub fn run(namespace: String, command: BackgroundCommand) -> Result<(), OnceError> {
    match command {
        BackgroundCommand::Install(args) => install(&namespace, args.take_over_once)?,
        BackgroundCommand::Uninstall => uninstall(&namespace)?,
        BackgroundCommand::Run(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(run_foreground(namespace, args))?;
        }
    }
    Ok(())
}

fn install(namespace: &str, take_over_once: bool) -> Result<(), OnceError> {
    require_root()?;
    let manager = ServiceManager::new()?;
    let upstream = format!("{namespace}-background");
    let upstream_installed = manager.is_installed(&upstream);
    require_handoff_confirmation(upstream_installed, take_over_once)?;

    let service_name = ino_service_name(namespace);
    if manager.is_installed(&service_name) {
        println!("Ino background service is already installed");
        return Ok(());
    }
    if upstream_installed {
        manager.stop_service(&upstream)?;
    }

    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|error| {
            OnceError::Context(
                ContextError::new(
                    "finding the Ino executable for background-service installation",
                    error,
                )
                .with_suggestion("verify that the Ino executable still exists and is accessible"),
            )
        })?;
    if let Err(error) = manager.install(&service_name, &executable, namespace) {
        if upstream_installed {
            let _ = manager.start_service(&upstream);
        }
        return Err(error);
    }
    println!("Installed and started Ino background service");
    Ok(())
}

fn uninstall(namespace: &str) -> Result<(), OnceError> {
    require_root()?;
    let manager = ServiceManager::new()?;
    let service_name = ino_service_name(namespace);
    if !manager.is_installed(&service_name) {
        println!("Ino background service is not installed");
        return Ok(());
    }
    manager.remove(&service_name)?;
    println!("Uninstalled Ino background service");
    Ok(())
}

fn require_root() -> Result<(), OnceError> {
    #[cfg(unix)]
    if unsafe { libc::geteuid() } != 0 {
        return Err(OnceError::Io(
            "background service install/uninstall must be run as root".into(),
        ));
    }
    Ok(())
}

fn ino_service_name(namespace: &str) -> String {
    format!("ino-{namespace}-background")
}

fn require_handoff_confirmation(
    once_service_installed: bool,
    take_over_once: bool,
) -> Result<(), OnceError> {
    if once_service_installed && !take_over_once {
        return Err(OnceError::Io(
            "Once background service is installed; rerun with --take-over-once to hand it to Ino"
                .into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ServiceKind {
    Systemd,
    Launchd,
}

struct ServiceManager {
    kind: ServiceKind,
}

impl ServiceManager {
    fn new() -> Result<Self, OnceError> {
        let kind = match std::env::consts::OS {
            "linux" => ServiceKind::Systemd,
            "macos" => ServiceKind::Launchd,
            os => return Err(OnceError::Io(format!("unsupported service platform: {os}"))),
        };
        Ok(Self { kind })
    }

    fn is_installed(&self, name: &str) -> bool {
        self.service_path(name).is_file()
    }

    fn service_path(&self, name: &str) -> PathBuf {
        match self.kind {
            ServiceKind::Systemd => Path::new(SYSTEMD_DIR).join(format!("{name}.service")),
            ServiceKind::Launchd => {
                Path::new(LAUNCHD_DIR).join(format!("{}{name}.plist", LAUNCHD_PREFIX))
            }
        }
    }

    fn install(&self, name: &str, executable: &Path, namespace: &str) -> Result<(), OnceError> {
        let path = self.service_path(name);
        create_service_parent(&path)?;
        let content = match self.kind {
            ServiceKind::Systemd => systemd_unit(executable, namespace),
            ServiceKind::Launchd => launchd_plist(name, executable, namespace),
        };
        write_service_file(&path, &content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
                .map_err(|error| service_file_error("setting permissions on", &path, error))?;
        }
        let result = match self.kind {
            ServiceKind::Systemd => {
                self.command("systemctl", &["daemon-reload"])?;
                self.command(
                    "systemctl",
                    &["enable", "--now", &format!("{name}.service")],
                )
            }
            ServiceKind::Launchd => self.command(
                "launchctl",
                &["bootstrap", "system", path.to_string_lossy().as_ref()],
            ),
        };
        if let Err(error) = result {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(())
    }

    fn remove(&self, name: &str) -> Result<(), OnceError> {
        let path = self.service_path(name);
        match self.kind {
            ServiceKind::Systemd => {
                self.command(
                    "systemctl",
                    &["disable", "--now", &format!("{name}.service")],
                )?;
                remove_service_file(&path)?;
                self.command("systemctl", &["daemon-reload"])
            }
            ServiceKind::Launchd => {
                let label = format!("{LAUNCHD_PREFIX}{name}");
                self.command("launchctl", &["bootout", &format!("system/{label}")])?;
                remove_service_file(&path)
            }
        }
    }

    fn stop_service(&self, name: &str) -> Result<(), OnceError> {
        match self.kind {
            ServiceKind::Systemd => self.command(
                "systemctl",
                &["disable", "--now", &format!("{name}.service")],
            ),
            ServiceKind::Launchd => {
                let label = format!("{LAUNCHD_PREFIX}{name}");
                self.command("launchctl", &["bootout", &format!("system/{label}")])
            }
        }
    }

    fn start_service(&self, name: &str) -> Result<(), OnceError> {
        match self.kind {
            ServiceKind::Systemd => self.command(
                "systemctl",
                &["enable", "--now", &format!("{name}.service")],
            ),
            ServiceKind::Launchd => self.command(
                "launchctl",
                &[
                    "bootstrap",
                    "system",
                    self.service_path(name).to_string_lossy().as_ref(),
                ],
            ),
        }
    }

    fn command(&self, program: &str, args: &[&str]) -> Result<(), OnceError> {
        let status = Command::new(program).args(args).status().map_err(|error| {
            OnceError::Context(
                ContextError::new(format!("starting service manager `{program}`"), error)
                    .with_suggestion(
                        "check that the system service manager is installed and available on PATH",
                    ),
            )
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(OnceError::Context(ContextError::new(
                format!("running service manager `{program}`"),
                std::io::Error::other(format!("command exited with status {status}")),
            )))
        }
    }
}

fn create_service_parent(path: &Path) -> Result<(), OnceError> {
    let parent = path.parent().expect("service path has parent");
    fs::create_dir_all(parent)
        .map_err(|error| service_file_error("creating service directory", parent, error))
}

fn write_service_file(path: &Path, content: &str) -> Result<(), OnceError> {
    fs::write(path, content)
        .map_err(|error| service_file_error("writing service file", path, error))
}

fn remove_service_file(path: &Path) -> Result<(), OnceError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(service_file_error("removing service file", path, error)),
    }
}

fn service_file_error(action: &str, path: &Path, error: std::io::Error) -> OnceError {
    let suggestion = match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            Some("check that you have permission to access the system service directory")
        }
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            Some("check that the service path points to a valid directory and file")
        }
        _ => None,
    };
    let context = ContextError::new(format!("{action} `{}`", path.display()), error);
    let context = match suggestion {
        Some(suggestion) => context.with_suggestion(suggestion),
        None => context,
    };
    OnceError::Context(context)
}

fn systemd_unit(executable: &Path, namespace: &str) -> String {
    format!(
        "[Unit]\nDescription=Ino background tasks ({namespace})\nAfter=network.target docker.service\n\n[Service]\nType=simple\nExecStart={} once --namespace {} background run\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=multi-user.target\n",
        systemd_escape(&executable.to_string_lossy()),
        systemd_escape(namespace),
    )
}

fn systemd_escape(value: &str) -> String {
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "/_-.:".contains(character))
    {
        return value.to_owned();
    }
    format!(
        "\"{}\"",
        value
            .replace('%', "%%")
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    )
}

fn launchd_plist(name: &str, executable: &Path, namespace: &str) -> String {
    let label = format!("{LAUNCHD_PREFIX}{name}");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string><string>once</string><string>--namespace</string><string>{}</string><string>background</string><string>run</string></array><key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>ThrottleInterval</key><integer>5</integer></dict></plist>\n",
        xml_escape(&label),
        xml_escape(&executable.to_string_lossy()),
        xml_escape(namespace),
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn run_foreground(namespace: String, args: BackgroundRunArgs) -> Result<(), OnceError> {
    loop {
        match check_once(&namespace, args.no_self_update).await {
            Ok(updated) if updated => return Ok(()),
            Ok(_) => {}
            Err(error) if args.once => return Err(error),
            Err(error) => report_background_error("running an Ino background check", error),
        }
        if args.once || wait_or_shutdown().await? {
            return Ok(());
        }
    }
}

async fn check_once(namespace_name: &str, no_self_update: bool) -> Result<bool, OnceError> {
    let engine = std::sync::Arc::new(DockerEngine::connect()?);
    let mut namespace = Namespace::restore(engine, namespace_name.to_owned()).await?;
    let has_proxy = namespace.proxy_settings.is_some();
    let mut state = if has_proxy {
        proxy::load_state(&namespace).await?
    } else {
        OnceState::default()
    };

    if !no_self_update
        && std::env::var_os("INO_NO_SELF_UPDATE").is_none()
        && state.self_update_due()
    {
        let result = updater::run();
        let error = result.as_ref().err().map(ToString::to_string);
        state.record_self_update(error.as_deref());
        if has_proxy {
            let _ = proxy::save_state(&namespace, &state).await;
        }
        if result.is_ok() {
            return Ok(true);
        }
    }

    let app_names = namespace
        .applications
        .iter()
        .filter(|app| app.running)
        .map(|app| app.settings.name.clone())
        .collect::<Vec<_>>();
    for app_name in app_names {
        let Some(app) = namespace
            .applications
            .iter()
            .find(|app| app.settings.name == app_name)
            .cloned()
        else {
            continue;
        };
        if app.settings.auto_update && state.update_due(&app_name) {
            match operations::auto_update(&mut namespace, &app_name).await {
                Ok(_) => state.record_update(&app_name, None),
                Err(error) => {
                    state.record_update(&app_name, Some(&error.to_string()));
                    report_background_error(
                        format!(
                            "automatically updating application at {:?}",
                            app.settings.host
                        ),
                        error,
                    );
                }
            }
        }

        let current_app = namespace
            .applications
            .iter()
            .find(|app| app.settings.name == app_name)
            .cloned()
            .unwrap_or(app);
        if current_app.settings.backup.auto_backup && state.backup_due(&app_name) {
            let path = Path::new(&current_app.settings.backup.path);
            let filename = path.join(format!("{}-{}.tar.gz", app_name, backup_timestamp()));
            match backup::create(&namespace, &current_app, &filename).await {
                Ok(_) => state.record_backup(&app_name, None),
                Err(error) => {
                    state.record_backup(&app_name, Some(&error.to_string()));
                    report_background_error(
                        format!(
                            "automatically backing up application at {:?} to `{}`",
                            current_app.settings.host,
                            filename.display()
                        ),
                        error,
                    );
                }
            }
            if let Err(error) = backup::trim_old_backups(&app_name, path) {
                report_background_error(
                    format!(
                        "removing expired backups for application at {:?} from `{}`",
                        current_app.settings.host,
                        path.display()
                    ),
                    error,
                );
            }
        }
    }

    if has_proxy {
        proxy::save_state(&namespace, &state).await?;
    }
    Ok(false)
}

fn backup_timestamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

fn report_background_error(context: impl Into<String>, error: OnceError) {
    let error = OnceError::context(context, error);
    eprintln!("{}", crate::error::format_cli_error(&error));
}

async fn wait_or_shutdown() -> Result<bool, OnceError> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(|error| OnceError::Io(format!("registering SIGTERM handler: {error}")))?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.map_err(|error| OnceError::Io(format!("registering SIGINT handler: {error}")))?;
                Ok(true)
            }
            _ = terminate.recv() => Ok(true),
            _ = tokio::time::sleep(CHECK_INTERVAL) => Ok(false),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.map_err(|error| OnceError::Io(format!("registering Ctrl-C handler: {error}")))?;
                Ok(true)
            }
            _ = tokio::time::sleep(CHECK_INTERVAL) => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use crate::error::format_cli_error;

    use super::{
        ServiceKind, ServiceManager, launchd_plist, require_handoff_confirmation, systemd_escape,
        systemd_unit, write_service_file,
    };

    #[test]
    fn background_handoff_requires_explicit_flag_when_once_service_exists() {
        assert!(require_handoff_confirmation(false, false).is_ok());
        assert!(require_handoff_confirmation(true, false).is_err());
        assert!(require_handoff_confirmation(true, true).is_ok());
    }

    #[test]
    fn systemd_unit_runs_ino_once_background_and_restarts_it() {
        let unit = systemd_unit(Path::new("/opt/ino"), "once");
        assert!(unit.contains("ExecStart=/opt/ino once --namespace once background run"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("After=network.target docker.service"));
    }

    #[test]
    fn service_arguments_are_escaped_for_systemd_and_launchd() {
        assert_eq!(systemd_escape("/opt/My Ino"), "\"/opt/My Ino\"");
        let plist = launchd_plist(
            "ino-once-background",
            Path::new("/opt/Ino & Tools/ino"),
            "once",
        );
        assert!(plist.contains("/opt/Ino &amp; Tools/ino"));
        assert!(plist.contains("<string>background</string>"));
    }

    #[test]
    fn service_file_write_error_reports_path_cause_and_recovery_hint() {
        let directory = tempfile::tempdir().unwrap();
        let blocker = directory.path().join("not-a-directory");
        fs::write(&blocker, "file").unwrap();
        let path = blocker.join("ino-background.service");

        let error = write_service_file(&path, "service contents").unwrap_err();
        let report = format_cli_error(&error);

        assert!(report.contains("writing service file"));
        assert!(report.contains(path.to_string_lossy().as_ref()));
        assert!(report.contains("Caused by:"));
        assert!(
            report
                .contains("Try: check that the service path points to a valid directory and file")
        );
    }

    #[cfg(unix)]
    #[test]
    fn missing_service_manager_reports_program_and_os_cause() {
        let manager = ServiceManager {
            kind: ServiceKind::Systemd,
        };
        let error = manager
            .command("ino-service-manager-that-does-not-exist", &[])
            .unwrap_err();
        let report = format_cli_error(&error);

        assert!(
            report.contains("starting service manager `ino-service-manager-that-does-not-exist`")
        );
        assert!(report.contains("Caused by: No such file or directory"));
        assert!(report.contains(
            "Try: check that the system service manager is installed and available on PATH"
        ));
    }
}
