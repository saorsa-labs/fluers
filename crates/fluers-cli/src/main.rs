//! `fluers` — the command-line entry point.
//!
//! Mirrors Flue's `flue` binary (`packages/cli/bin/flue.ts`). Provides a
//! `version`, a `run` command that runs a local agent, and `dev`/`build`/
//! `deploy` for the local dev server, release binary (+ optional Docker image),
//! and Docker deployment respectively.
//!
//! Exit codes follow the headless runner contract (`docs/HEADLESS_CONTRACT.md`):
//! `0` success, `1` failure, `2` usage/config error, `124` turn-budget timeout.

#![forbid(unsafe_code)]

mod agent_config;
mod commands;
mod config;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use commands::RunError;

/// The Fluers CLI.
#[derive(Parser, Debug)]
#[command(name = "fluers", version, about = "The native Rust Flue agent harness", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Show version and crate layout info.
    Version,
    /// Run an agent locally.
    Run(Box<commands::RunArgs>),
    /// Start the dev server.
    Dev(Box<commands::DevArgs>),
    /// Build the fluers binary (and optionally a Docker image).
    Build(commands::BuildArgs),
    /// Deploy to a local Docker runtime.
    Deploy(commands::DeployArgs),
}

#[tokio::main]
async fn main() -> ExitCode {
    // Parse BEFORE initializing tracing: headless mode must redirect all
    // diagnostics to stderr (stdout is reserved for streamed agent output),
    // and the only way to know that is to inspect the parsed `run` args.
    let cli = Cli::parse();
    let headless = matches!(cli.command, Command::Run(ref args) if args.headless);

    let filter = tracing_subscriber::EnvFilter::from_default_env();
    if headless {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    match cli.command {
        Command::Version => commands::version().map_exit(),
        Command::Run(args) => commands::run(*args)
            .await
            .map(|()| ExitCode::SUCCESS)
            .unwrap_or_else(|err| err.exit_code()),
        Command::Dev(args) => commands::dev(*args).await.map_exit(),
        Command::Build(args) => commands::build(args).map_exit(),
        Command::Deploy(args) => commands::deploy(args).await.map_exit(),
    }
}

/// Bridge an `anyhow::Result` to an [`ExitCode`]: success → `0`, any error →
/// `1` (with the message on stderr). Used by the non-`run` commands, which
/// have no contract-specific exit codes.
trait ExitMapping {
    /// The success value type.
    type Ok;
    /// Map to an exit code, printing any error to stderr.
    fn map_exit(self) -> ExitCode;
}

impl<T> ExitMapping for anyhow::Result<T> {
    type Ok = T;
    fn map_exit(self) -> ExitCode {
        match self {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e:#}");
                ExitCode::from(1)
            }
        }
    }
}

impl RunError {
    /// Translate a [`RunError`] into its contract exit code, emitting the
    /// diagnostic to stderr (which is where ALL diagnostics live, headless or
    /// not).
    fn exit_code(self) -> ExitCode {
        match self {
            Self::Usage(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
            Self::TurnTimeout { ms } => {
                eprintln!("error: turn timed out after {ms}ms");
                ExitCode::from(124)
            }
            Self::Failed(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(1)
            }
        }
    }
}
