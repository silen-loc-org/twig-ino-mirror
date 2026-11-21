use clap::{Parser, Subcommand};
use commands::once::cli::UiCommand;
use std::error::Error;

mod commands;
mod error;

#[derive(Parser)]
#[command(
    name = "ino",
    version,
    about = "Tool to create version names, tags and numbers"
)]
struct Cli {
    /// Print release progress as JSON lines on stdout, for programs that show it
    #[arg(long, global = true, value_name = "FORMAT", value_parser = ["json"])]
    events: Option<String>,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Output all determined versions
    New,
    /// Print guidance for creating a Dockerfile
    Skill,
    /// Build the configured binaries and upload them to the Twig binary registry
    Binaries,
    /// Execute a command with versions injected as environment variables
    Exec {
        /// Command to execute
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Automatically bump the version from the latest conventional commit and release
    #[command(alias = "release")]
    Auto,
    /// Bump the patch version and release
    Patch,
    /// Bump the minor version and release
    Minor,
    /// Bump the major version and release
    Major,
    /// Manage Once-compatible applications
    Once(Box<commands::once::cli::OnceCli>),
    /// Start the local console in the background; same as `ino once server ui start`
    Ui(commands::once::cli::ServerUiArgs),
}

fn main() {
    if let Err(error) = run() {
        let exit_code = commands::once::exit_code(error.as_ref()).unwrap_or(1);
        let report = error::format_cli_error(error.as_ref());
        commands::progress::error(&report);
        eprintln!("{report}");
        std::process::exit(exit_code);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    commands::progress::set_events_json(cli.events.is_some());

    // Running `ino` with no subcommand is the convenient automatic release mode.
    match cli.command.unwrap_or(Commands::Auto) {
        Commands::New => commands::new::run()?,
        Commands::Skill => commands::skill::run(),
        Commands::Binaries => commands::binaries::run()?,
        Commands::Exec { command } => commands::exec::run(&command)?,
        Commands::Auto => commands::release::run(commands::new::Bump::Auto)?,
        Commands::Patch => commands::release::run(commands::new::Bump::Patch)?,
        Commands::Minor => commands::release::run(commands::new::Bump::Minor)?,
        Commands::Major => commands::release::run(commands::new::Bump::Major)?,
        Commands::Once(cli) => commands::once::run(*cli)?,
        Commands::Ui(args) => commands::once::run_ui(UiCommand::Start(args))?,
    }

    Ok(())
}
