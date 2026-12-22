#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! `bslackin`: Slack from your terminal, for people and agents.

fn main() -> std::process::ExitCode {
    bslackin_cli::run()
}
