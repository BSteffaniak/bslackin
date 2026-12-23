#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bslackin` command line.
//!
//! Results go to stdout, everything else to stderr. With `--json` both the
//! results and the errors are JSON.

mod args;
mod ask;
mod commands;
#[cfg(feature = "tui")]
mod crash;
mod hub;
mod output;
mod setup;

use std::process::ExitCode;

use bslackin_engine::{EngineError, ErrorKind};
use clap::Parser as _;

pub use args::Cli;

/// Parse arguments and run. Returns the process exit code.
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let level = match cli.verbose {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    // The terminal UI owns the terminal, so it logs to a file instead.
    if cli.command.is_some() {
        let _ = pretty_env_logger::formatted_builder()
            .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_owned()))
            .try_init();
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("bslackin")
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let json = cli.json;
    #[cfg(feature = "tui")]
    let outcome = {
        let is_tui = cli.command.is_none();
        let run = std::panic::AssertUnwindSafe(|| runtime.block_on(commands::dispatch(cli)));
        match std::panic::catch_unwind(run) {
            Ok(outcome) => outcome,
            Err(_) if is_tui => {
                eprintln!("{}", crash::report());
                return ExitCode::from(101);
            }
            Err(panic) => std::panic::resume_unwind(panic),
        }
    };
    #[cfg(not(feature = "tui"))]
    let outcome = runtime.block_on(commands::dispatch(cli));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let kind = e
                .downcast_ref::<EngineError>()
                .map_or(ErrorKind::Other, EngineError::kind);
            output::error(kind, &format!("{e:#}"), json);
            ExitCode::from(exit_code(kind))
        }
    }
}

/// Log to `bslackin.log` in the state directory, if asked to log at all.
#[cfg(feature = "tui")]
fn log_to_file(verbose: u8) {
    if verbose == 0 && std::env::var_os("RUST_LOG").is_none() {
        return;
    }
    let Some(directory) = bslackin_config::state_dir() else {
        return;
    };
    let file = std::fs::create_dir_all(&directory).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("bslackin.log"))
    });
    let Ok(file) = file else { return };
    let level = if verbose > 1 { "debug" } else { "info" };
    let _ = pretty_env_logger::formatted_builder()
        .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_owned()))
        .target(pretty_env_logger::env_logger::Target::Pipe(Box::new(file)))
        .try_init();
}

/// Exit codes are part of the interface; clap uses 2 for bad usage.
const fn exit_code(kind: ErrorKind) -> u8 {
    match kind {
        ErrorKind::Other => 1,
        ErrorKind::Invalid => 2,
        ErrorKind::Auth => 3,
        ErrorKind::Policy => 4,
        ErrorKind::NotFound => 5,
        ErrorKind::Unavailable => 6,
    }
}
