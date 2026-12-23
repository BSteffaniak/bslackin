#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bslackin` terminal UI, built on BMUX's TUI kit and runtime.
//!
//! * [`state`]: the application's state ([`App`]).
//! * `update`, `actions`, `mouse`: events and messages change it, and start
//!   background work.
//! * `tasks`: that work, as runtime commands; the UI never awaits Slack.
//! * `lines`: messages as styled rows.
//! * `view`: draws the state and records what can be clicked.
//! * `assistant`: the docked assistant and its connection to Bcode.
//! * `program`: the runtime loop and the terminal.

mod actions;
mod assistant;
mod complete;
mod feed;
mod field;
mod images;
pub mod keymap;
mod lines;
mod modal;
mod mouse;
mod msg;
mod output;
mod outside;
mod panes;
mod program;
pub mod state;
mod store;
mod tasks;
mod ui;
mod update;
mod view;

pub use program::{TuiError, run};
pub use state::{App, Launch, LaunchError};

/// Stop the built-in Bcode, if it was started (call after the UI exits).
#[cfg(feature = "assistant")]
pub async fn shutdown() {
    bslackin_assistant::shutdown_embedded(std::time::Duration::from_secs(3)).await;
}

/// Without the assistant there is nothing to stop.
#[cfg(not(feature = "assistant"))]
#[allow(clippy::unused_async)] // the same signature as with the assistant
pub async fn shutdown() {}

#[cfg(test)]
mod tests;
