#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The contract between the bslackin TUI and its assistant.
//!
//! * The assistant's tools ask the app for what only the app knows (the
//!   screen) and ask it to act: go somewhere, put a draft in the composer,
//!   or perform a write after the user confirms it ([`HostRequest`]).
//! * The app draws conversations from [`Transcript`]s. They and the events are
//!   Bcode's panel types, which need none of the rest of Bcode.

pub use bcode_session_bridge_assistant_models::{
    ConversationSummary, ModelChoice, Transcript, TranscriptItem,
};
use bslackin_engine::Write;

/// Something a tool asks the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostQuery {
    /// What is on screen.
    Screen,
    /// Show a conversation or message (`#general`, a link, a `ref`).
    Open(String),
    /// Put text in the composer for the user to edit and send.
    Draft {
        /// The conversation or message to reply to; the open one if absent.
        target: Option<String>,
        /// The text.
        text: String,
    },
    /// Perform a write, after the user confirms it in the app.
    Act(Box<Write>),
}

/// A [`HostQuery`] with its reply channel. The app always answers.
pub type HostRequest = bcode_session_bridge_assistant_models::HostRequest<HostQuery>;

/// What the assistant reports to the app.
pub type AssistantEvent = bcode_session_bridge_assistant_models::AssistantEvent<HostQuery>;

/// What goes with each message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnContext {
    /// What the user is looking at (kept with the message).
    pub screen: String,
    /// The messages on screen (sent for this turn only).
    pub focus: Option<String>,
}
