mod git;
mod register;
mod server;

use clap::{Parser, Subcommand};
use std::ffi::OsString;

#[derive(Parser)]
#[command(
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_MCP_BUILD_DATE"), ")"),
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(flatten)]
    server: server::Args,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Register the installed binary in Codex and OpenCode.
    #[command(
        override_usage = "git-mcp register <binary> [--root DIR]... [--allow-write[=DIR]]..."
    )]
    Register {
        #[arg(value_name = "binary")]
        binary: OsString,
        // Keep argument validation and its diagnostics shared with legacy entries.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<OsString>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Register { binary, args }) => {
            if let Err(error) = register::run(binary, args) {
                eprintln!("Registration failed: {error}");
                std::process::exit(1);
            }
            Ok(())
        }
        None => server::serve().await,
    }
}
