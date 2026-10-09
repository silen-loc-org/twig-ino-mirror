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
mod server;
mod settings;
mod updater;

use std::{error::Error, sync::Arc};

use cli::{
    BackupArgs, DeployArgs, ExecArgs, HostArgs, KeysCommand, OnceCli, OnceCommand, RemoveArgs,
    RestoreArgs, ServerCommand, TeardownArgs,
};
use docker::DockerEngine;
use error::OnceError;

pub fn run(cli: OnceCli) -> Result<(), Box<dyn Error>> {
    let OnceCli { namespace, command } = cli;
    match command {
        Some(OnceCommand::Server {
            command: ServerCommand::Serve,
        }) => {
            actix_web::rt::System::new().block_on(server::serve(namespace))?;
        }
        Some(OnceCommand::Version) => {
            println!(
                "ino {} (Once compatibility v0.3.4)",
                env!("CARGO_PKG_VERSION")
            );
        }
        Some(OnceCommand::SelfUpdate) => updater::run()?,
        Some(OnceCommand::Background { command }) => background::run(namespace, command)?,
        Some(command) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async move {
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
                    OnceCommand::Background { .. } | OnceCommand::SelfUpdate => {
                        unreachable!("handled before Docker setup")
                    }
                    OnceCommand::Version => unreachable!("handled above"),
                    OnceCommand::Server {
                        command: ServerCommand::Setup(args),
                    } => server::setup(&mut namespace, args).await?,
                    OnceCommand::Server {
                        command: ServerCommand::Serve,
                    } => unreachable!("handled before Tokio runtime creation"),
                }
                Ok::<(), OnceError>(())
            })?;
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
}

pub fn exit_code(error: &(dyn Error + 'static)) -> Option<i32> {
    error
        .downcast_ref::<OnceError>()
        .and_then(OnceError::exit_code)
}
