use clap::{ArgAction, Args, Subcommand};

#[derive(Debug, Args)]
pub struct OnceCli {
    /// Namespace for containers
    #[arg(short = 'n', long, global = true, default_value = "once")]
    pub namespace: String,

    #[command(subcommand)]
    pub command: Option<OnceCommand>,
}

#[derive(Debug, Subcommand)]
pub enum OnceCommand {
    /// List installed applications
    #[command(alias = "ls")]
    List,
    /// Start an application
    Start(HostArgs),
    /// Stop an application
    Stop(HostArgs),
    /// Remove an application
    #[command(alias = "rm")]
    Remove(RemoveArgs),
    /// Remove all applications and the proxy
    Teardown(TeardownArgs),
    /// Deploy an application from a Docker image
    Deploy(DeployArgs),
    /// Backup an application to a new archive
    Backup(BackupArgs),
    /// Restore an application from a backup archive
    Restore(RestoreArgs),
    /// Update an application's image or settings
    Update(UpdateArgs),
    /// Manage application secret keys
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Manage scheduled backups and updates
    Background {
        #[command(subcommand)]
        command: BackgroundCommand,
    },
    /// Update Ino to the current project-source version
    SelfUpdate,
    /// Execute a command in an application container
    Exec(ExecArgs),
    /// Print Ino and Once compatibility versions
    Version,
    /// Run the Ino VPS management server
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Manage the app on the remote Ino server
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// Release this project and create its new deployment app on the remote server
    Create {
        /// Read the app's environment from a KEY=VALUE file (`-` for stdin) instead of prompting
        #[arg(long, value_name = "PATH")]
        env_file: Option<std::path::PathBuf>,
        /// Skip the confirmation prompts
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    /// Install or reconcile the server app in the selected Once namespace
    Setup(ServerSetupArgs),
    /// Run the server inside its Once-managed container
    Serve,
    /// Manage the local console for apps on a remote Ino server
    Ui {
        #[command(subcommand)]
        command: UiCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum UiCommand {
    /// Start the console in the background
    Start(ServerUiArgs),
    /// Stop the background console
    Stop,
    /// Run the console in the foreground
    Run(ServerUiArgs),
}

#[derive(Debug, Args)]
pub struct ServerUiArgs {
    /// Origin of the Ino server, such as <https://ino.example.com> (defaults to `INO_SERVER_URL`)
    #[arg(long)]
    pub server: Option<String>,
    /// Local port for the console, served on 127.0.0.1
    #[arg(long, default_value_t = 7878)]
    pub port: u16,
    /// Print the console address without opening a browser
    #[arg(long)]
    pub no_open: bool,
}

#[derive(Debug, Args)]
pub struct ServerSetupArgs {
    /// Public hostname served by the existing Once proxy
    #[arg(long)]
    pub host: String,
    /// Server image tag (defaults to this ino binary's version)
    #[arg(long)]
    pub version: Option<String>,
    /// Internal server port (defaults to 80)
    #[arg(long, default_value_t = 80)]
    pub port: u16,
}

#[derive(Debug, Args)]
pub struct HostArgs {
    /// Application hostname
    pub host: String,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// Application hostname
    pub host: String,
    /// Also remove the application's persistent data volume
    #[arg(long)]
    pub remove_data: bool,
}

#[derive(Debug, Args)]
pub struct TeardownArgs {
    /// Also remove application data volumes
    #[arg(long)]
    pub remove_data: bool,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Application hostname
    pub host: String,
    /// Command and arguments to execute
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct DeployArgs {
    /// Docker image to deploy
    pub image: String,
    #[command(flatten)]
    pub settings: SettingsFlags,
}

#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Application hostname
    pub host: String,
    /// Destination backup archive path
    pub filename: std::path::PathBuf,
}

#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Backup archive to restore
    pub filename: std::path::PathBuf,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Current application hostname
    #[arg(id = "current_host")]
    pub host: String,
    /// New Docker image for the application
    #[arg(long)]
    pub image: Option<String>,
    #[command(flatten)]
    pub settings: SettingsFlags,
}

#[derive(Debug, Subcommand)]
pub enum KeysCommand {
    /// Regenerate secret keys and redeploy the application
    Reset(KeysResetArgs),
    /// Set secret keys and redeploy the application
    Set(KeysSetArgs),
}

#[derive(Debug, Subcommand)]
pub enum BackgroundCommand {
    /// Install an OS service for scheduled tasks
    Install(BackgroundInstallArgs),
    /// Remove the Ino background service
    Uninstall,
    /// Run background tasks in the foreground
    Run(BackgroundRunArgs),
}

#[derive(Debug, Args)]
pub struct BackgroundInstallArgs {
    /// Stop and disable the existing Once service before installing Ino's service
    #[arg(long)]
    pub take_over_once: bool,
}

#[derive(Debug, Args)]
pub struct BackgroundRunArgs {
    /// Run one check and exit (useful for manual runs)
    #[arg(long)]
    pub once: bool,
    /// Do not run automatic self-update checks
    #[arg(long)]
    pub no_self_update: bool,
}

#[derive(Debug, Args)]
pub struct KeysResetArgs {
    /// Application hostname
    pub host: String,
    /// Regenerate `SECRET_KEY_BASE`
    #[arg(long)]
    pub secret_key_base: bool,
    /// Regenerate the VAPID key pair
    #[arg(long)]
    pub vapid: bool,
}

#[derive(Debug, Args)]
pub struct KeysSetArgs {
    /// Application hostname
    pub host: String,
    /// New `SECRET_KEY_BASE`
    #[arg(long)]
    pub secret_key_base: Option<String>,
    /// New VAPID private key
    #[arg(long)]
    pub vapid: Option<String>,
}

#[derive(Debug, Clone, Default, Args)]
pub struct SettingsFlags {
    /// Hostname for the application
    #[arg(long)]
    pub host: Option<String>,
    /// Disable TLS for the application
    #[arg(long, default_missing_value = "true", num_args = 0..=1, action = ArgAction::Set)]
    pub disable_tls: Option<bool>,
    /// Application environment variable in KEY=VALUE form (repeatable)
    #[arg(long = "env", action = ArgAction::Append)]
    pub env: Option<Vec<String>>,
    #[arg(long)]
    pub smtp_server: Option<String>,
    #[arg(long)]
    pub smtp_port: Option<String>,
    #[arg(long)]
    pub smtp_username: Option<String>,
    #[arg(long)]
    pub smtp_password: Option<String>,
    #[arg(long)]
    pub smtp_from: Option<String>,
    /// CPU quota
    #[arg(long)]
    pub cpus: Option<u32>,
    /// Memory limit in MB
    #[arg(long)]
    pub memory: Option<u32>,
    /// Automatically update the app (can be set to false)
    #[arg(long, default_missing_value = "true", num_args = 0..=1, action = ArgAction::Set)]
    pub auto_update: Option<bool>,
    /// Absolute directory used for backups
    #[arg(long)]
    pub backup_path: Option<std::path::PathBuf>,
    /// Enable automatic backups
    #[arg(long, default_missing_value = "true", num_args = 0..=1, action = ArgAction::Set)]
    pub auto_backup: Option<bool>,
    /// Registry username
    #[arg(long)]
    pub registry_username: Option<String>,
    /// Registry password
    #[arg(long, conflicts_with = "registry_password_stdin")]
    pub registry_password: Option<String>,
    /// Read registry password from stdin
    #[arg(long, conflicts_with = "registry_password")]
    pub registry_password_stdin: bool,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{OnceCommand, SettingsFlags};

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: OnceCommand,
    }

    #[test]
    fn update_boolean_flags_remain_optional_and_parse_explicit_values() {
        let parsed = TestCli::try_parse_from([
            "ino",
            "deploy",
            "basecamp/writebook:latest",
            "--auto-update=false",
            "--disable-tls",
        ])
        .unwrap();
        let OnceCommand::Deploy(args) = parsed.command else {
            panic!("expected deploy command");
        };
        assert_eq!(args.settings.auto_update, Some(false));
        assert_eq!(args.settings.disable_tls, Some(true));

        let parsed =
            TestCli::try_parse_from(["ino", "deploy", "basecamp/writebook:latest"]).unwrap();
        let OnceCommand::Deploy(args) = parsed.command else {
            panic!("expected deploy command");
        };
        assert_eq!(args.settings.auto_update, None);
        assert_eq!(args.settings.disable_tls, None);
        assert!(SettingsFlags::default().auto_update.is_none());
    }

    #[test]
    fn update_has_a_current_host_and_optional_new_host() {
        let parsed = TestCli::try_parse_from([
            "ino",
            "update",
            "old.example.test",
            "--host",
            "new.example.test",
            "--image",
            "registry.example.test/team/app:v2",
        ])
        .unwrap();
        let OnceCommand::Update(args) = parsed.command else {
            panic!("expected update command");
        };
        assert_eq!(args.host, "old.example.test");
        assert_eq!(args.settings.host.as_deref(), Some("new.example.test"));
        assert_eq!(
            args.image.as_deref(),
            Some("registry.example.test/team/app:v2")
        );
    }

    #[test]
    fn keys_commands_parse_nested_actions_and_flags() {
        let parsed =
            TestCli::try_parse_from(["ino", "keys", "reset", "app.localhost", "--vapid"]).unwrap();
        let OnceCommand::Keys {
            command: super::KeysCommand::Reset(args),
        } = parsed.command
        else {
            panic!("expected keys reset");
        };
        assert_eq!(args.host, "app.localhost");
        assert!(args.vapid);

        let parsed = TestCli::try_parse_from([
            "ino",
            "keys",
            "set",
            "app.localhost",
            "--secret-key-base",
            "secret",
        ])
        .unwrap();
        let OnceCommand::Keys {
            command: super::KeysCommand::Set(args),
        } = parsed.command
        else {
            panic!("expected keys set");
        };
        assert_eq!(args.secret_key_base.as_deref(), Some("secret"));
    }
}
