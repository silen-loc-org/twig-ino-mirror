use clap::{Parser, Subcommand};

mod commands;

#[derive(Parser)]
#[command(name = "ino", version, about = "Tool to create version names, tags and numbers")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Output all determined versions
    New,
    /// Execute a command with versions injected as environment variables
    Exec {
        /// Command to execute
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

fn main() {
    let cli = Cli::parse();

    match cli.command.unwrap_or(Commands::New) {
        Commands::New => commands::new::run(),
        Commands::Exec { command } => commands::exec::run(&command),
    }
}
