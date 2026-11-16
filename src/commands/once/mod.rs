mod background;
mod backup;
pub mod cli;
mod docker;
mod error;
mod keys;
mod model;
mod namespace;
mod operations;
mod proxy;
mod remote;
mod server;
mod settings;
mod ui;
mod updater;

use std::{error::Error, sync::Arc};

use cli::{
    BackgroundCommand, BackupArgs, DeployArgs, ExecArgs, HostArgs, KeysCommand, OnceCli,
    OnceCommand, RemoteCommand, RemoveArgs, RestoreArgs, ServerCommand, TeardownArgs,
};
use docker::DockerEngine;
use error::OnceError;

pub fn run(cli: OnceCli) -> Result<(), Box<dyn Error>> {
    let OnceCli { namespace, command } = cli;
    match command {
        Some(OnceCommand::Server {
            command: ServerCommand::Serve,
        }) => {
            actix_web::rt::System::new()
                .block_on(server::serve(namespace))
                .map_err(|error| OnceError::context("starting the Ino management server", error))?;
        }
        Some(OnceCommand::Server {
            command: ServerCommand::Ui(args),
        }) => {
            ui::run(args)?;
        }
        Some(OnceCommand::Version) => {
            println!(
                "ino {} (Once compatibility v0.3.4)",
                env!("CARGO_PKG_VERSION")
            );
        }
        Some(OnceCommand::Remote {
            command: RemoteCommand::Create,
        }) => {
            remote::create()?;
        }
        Some(OnceCommand::SelfUpdate) => {
            updater::run().map_err(|error| OnceError::context("updating Ino", error))?;
        }
        Some(OnceCommand::Background { command }) => {
            let context = background_context(&namespace, &command);
            background::run(namespace, command)
                .map_err(|error| OnceError::context(context, error))?;
        }
        Some(command) => {
            let context = command_context(&command);
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let result = runtime.block_on(async move {
                let engine = Arc::new(DockerEngine::connect()?);
                let mut namespace = namespace::Namespace::restore(engine, namespace).await?;
                match command {
                    OnceCommand::List => operations::list(&namespace),
                    OnceCommand::Start(HostArgs { host }) => {
                        operations::start(&namespace, &host).await?;
                    }
                    OnceCommand::Stop(HostArgs { host }) => {
                        operations::stop(&namespace, &host).await?;
                    }
                    OnceCommand::Remove(RemoveArgs { host, remove_data }) => {
                        operations::remove(&mut namespace, &host, remove_data).await?;
                    }
                    OnceCommand::Teardown(TeardownArgs { remove_data }) => {
                        operations::teardown(&mut namespace, remove_data).await?;
                    }
                    OnceCommand::Exec(ExecArgs { host, command }) => {
                        operations::exec(&namespace, &host, &command).await?;
                    }
                    OnceCommand::Deploy(DeployArgs { image, settings }) => {
                        operations::deploy(&mut namespace, &image, &settings).await?;
                    }
                    OnceCommand::Backup(BackupArgs { host, filename }) => {
                        operations::backup(&namespace, &host, &filename).await?;
                    }
                    OnceCommand::Restore(RestoreArgs { filename }) => {
                        operations::restore(&mut namespace, &filename).await?;
                    }
                    OnceCommand::Update(args) => {
                        operations::update(&mut namespace, &args.host, &args).await?;
                    }
                    OnceCommand::Keys {
                        command: KeysCommand::Reset(args),
                    } => {
                        operations::reset_keys(&mut namespace, &args).await?;
                    }
                    OnceCommand::Keys {
                        command: KeysCommand::Set(args),
                    } => {
                        operations::set_keys(&mut namespace, &args).await?;
                    }
                    OnceCommand::Remote { .. }
                    | OnceCommand::Background { .. }
                    | OnceCommand::SelfUpdate => {
                        unreachable!("handled before Docker setup")
                    }
                    OnceCommand::Version => unreachable!("handled above"),
                    OnceCommand::Server {
                        command: ServerCommand::Setup(args),
                    } => server::setup(&mut namespace, args).await?,
                    OnceCommand::Server {
                        command: ServerCommand::Serve,
                    } => unreachable!("handled before Tokio runtime creation"),
                    OnceCommand::Server {
                        command: ServerCommand::Ui(_),
                    } => unreachable!("handled before Docker setup"),
                }
                Ok::<(), OnceError>(())
            });
            result.map_err(|error| OnceError::context(context, error))?;
        }
        None => print_help(),
    }

    Ok(())
}

fn print_help() {
    println!("Usage: ino once [OPTIONS] <COMMAND>");
    println!();
    println!("Options:");
    println!("  -n, --namespace <NAMESPACE>  namespace for containers [default: once]");
    println!("  -h, --help                   Print help");
    println!();
    println!("Commands:");
    println!("  list     List installed applications");
    println!("  start    Start an application");
    println!("  stop     Stop an application");
    println!("  remove   Remove an application");
    println!("  teardown Remove all applications and the proxy");
    println!("  exec     Execute a command in an application container");
    println!("  deploy   Deploy an application from a Docker image");
    println!("  backup   Backup an application to a new archive");
    println!("  restore  Restore an application from a backup archive");
    println!("  update   Update an application's image or settings");
    println!("  keys     Manage application secret keys");
    println!("  self-update Update Ino using Cargo or INO_SELF_UPDATE_SCRIPT");
    println!("  background Manage scheduled backups and updates");
    println!("  version  Print Ino and Once compatibility versions");
    println!("  server   Run or set up the Ino VPS management server");
    println!("  remote   Manage the app on the remote Ino server");
}

pub fn exit_code(error: &(dyn Error + 'static)) -> Option<i32> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(error) = error.downcast_ref::<OnceError>()
            && let Some(exit_code) = error.exit_code()
        {
            return Some(exit_code);
        }
        current = error.source();
    }
    None
}

fn command_context(command: &OnceCommand) -> String {
    match command {
        OnceCommand::List => "listing Once applications".into(),
        OnceCommand::Start(HostArgs { host }) => format!("starting Once application at {host:?}"),
        OnceCommand::Stop(HostArgs { host }) => format!("stopping Once application at {host:?}"),
        OnceCommand::Remove(RemoveArgs { host, .. }) => {
            format!("removing Once application at {host:?}")
        }
        OnceCommand::Teardown(TeardownArgs { .. }) => "tearing down the Once namespace".into(),
        OnceCommand::Deploy(DeployArgs { image, .. }) => {
            format!("deploying Once application image `{image}`")
        }
        OnceCommand::Backup(BackupArgs { host, filename }) => format!(
            "backing up Once application at {host:?} to `{}`",
            filename.display()
        ),
        OnceCommand::Restore(RestoreArgs { filename }) => {
            format!("restoring a Once application from `{}`", filename.display())
        }
        OnceCommand::Update(args) => format!("updating Once application at {:?}", args.host),
        OnceCommand::Keys {
            command: KeysCommand::Reset(args),
        } => format!("resetting keys for Once application at {:?}", args.host),
        OnceCommand::Keys {
            command: KeysCommand::Set(args),
        } => format!("setting keys for Once application at {:?}", args.host),
        OnceCommand::Background { .. } => "running Once background tasks".into(),
        OnceCommand::SelfUpdate => "updating Ino".into(),
        OnceCommand::Exec(ExecArgs { host, .. }) => {
            format!("executing a command in Once application at {host:?}")
        }
        OnceCommand::Version => "reading Ino and Once compatibility versions".into(),
        OnceCommand::Server {
            command: ServerCommand::Setup(args),
        } => format!("setting up the Ino server at {:?}", args.host),
        OnceCommand::Server {
            command: ServerCommand::Serve,
        } => "starting the Ino management server".into(),
        OnceCommand::Server {
            command: ServerCommand::Ui(args),
        } => format!("starting the Ino console for {:?}", args.server),
        OnceCommand::Remote {
            command: RemoteCommand::Create,
        } => "creating the remote app".into(),
    }
}

fn background_context(namespace: &str, command: &BackgroundCommand) -> String {
    let action = match command {
        BackgroundCommand::Install(_) => "installing",
        BackgroundCommand::Uninstall => "uninstalling",
        BackgroundCommand::Run(_) => "running",
    };
    format!("{action} Ino background service in namespace {namespace:?}")
}

#[cfg(test)]
mod tests {
    use crate::commands::once::cli::{
        BackgroundCommand, ExecArgs, KeysCommand, KeysSetArgs, OnceCommand,
    };

    use super::{background_context, command_context, exit_code};
    use crate::commands::once::error::OnceError;

    #[test]
    fn contextual_errors_preserve_child_command_exit_status() {
        let error = OnceError::context(
            "executing a command in an application",
            OnceError::CommandExit(17),
        );

        assert_eq!(exit_code(&error), Some(17));
    }

    #[test]
    fn command_context_does_not_echo_secret_values_or_exec_arguments() {
        let keys = OnceCommand::Keys {
            command: KeysCommand::Set(KeysSetArgs {
                host: "books.example.test".into(),
                secret_key_base: Some("super-secret-key".into()),
                vapid: Some("private-vapid-key".into()),
            }),
        };
        let keys_context = command_context(&keys);
        assert!(keys_context.contains("books.example.test"));
        assert!(!keys_context.contains("super-secret-key"));
        assert!(!keys_context.contains("private-vapid-key"));

        let exec = OnceCommand::Exec(ExecArgs {
            host: "books.example.test".into(),
            command: vec!["echo".into(), "private argument".into()],
        });
        let exec_context = command_context(&exec);
        assert!(exec_context.contains("books.example.test"));
        assert!(!exec_context.contains("private argument"));
    }

    #[test]
    fn background_context_identifies_action_and_namespace() {
        assert_eq!(
            background_context("staging", &BackgroundCommand::Uninstall),
            "uninstalling Ino background service in namespace \"staging\""
        );
    }
}
