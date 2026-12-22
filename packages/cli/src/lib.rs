#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bslackin` command line.
//!
//! Results go to stdout, everything else to stderr. With `--json` both the
//! results and the errors are JSON.

mod args;
mod commands;
mod output;
mod setup;
mod when;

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
    let _ = pretty_env_logger::formatted_builder()
        .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_owned()))
        .try_init();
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
    match runtime.block_on(commands::dispatch(cli)) {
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
