#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The contract between the bslackin TUI and its assistant.
//!
//! * The assistant's tools ask the app for what only the app knows (the
//!   screen) and ask it to act: go somewhere, put a draft in the composer,
//!   or perform a write after the user confirms it ([`HostRequest`]).
//! * The app draws conversations from [`Transcript`]s, so the UI never
//!   depends on Bcode's own types.

use bslackin_engine::Write;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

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
#[derive(Debug)]
pub struct HostRequest {
    /// The question.
    pub query: HostQuery,
    /// Where to answer: JSON, or a message the model can act on.
    pub reply: oneshot::Sender<Result<serde_json::Value, String>>,
}

/// One display item of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptItem {
    /// The user's message.
    User {
        /// Text.
        text: String,
    },
    /// The assistant's reply (Markdown).
    Assistant {
        /// Text.
        text: String,
        /// Still streaming.
        streaming: bool,
    },
    /// Model reasoning (shown dimmed, collapsible).
    Reasoning {
        /// Text.
        text: String,
    },
    /// A tool call.
    Tool {
        /// Tool name (`bslackin.read_history`, …).
        name: String,
        /// `running`, `done`, `error`, `denied`, `waiting`.
        status: String,
        /// One-line summary of the arguments.
        summary: String,
        /// Result excerpt (bounded).
        result: Option<String>,
    },
    /// A permission prompt waiting for the user.
    Permission {
        /// The request id to answer.
        request_id: String,
        /// Tool asking.
        tool: String,
        /// What it wants to do.
        summary: String,
    },
    /// A status note or error.
    Notice {
        /// Text.
        text: String,
        /// Whether it reports an error.
        error: bool,
    },
}

/// A conversation as the panel shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: Option<String>,
    /// Items, oldest first.
    pub items: Vec<TranscriptItem>,
    /// A turn is running.
    pub turn_active: bool,
    /// Reasoning streaming right now.
    pub thinking: Option<String>,
    /// Model in use.
    pub model: Option<String>,
    /// Pending permission request ids (also present as items).
    pub pending_permissions: Vec<String>,
    /// Cost so far, formatted (`$0.12`), when known.
    pub cost: Option<String>,
    /// Session-level error.
    pub error: Option<String>,
}

/// A saved conversation for the history picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationSummary {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: String,
    /// Last update (epoch seconds).
    pub updated: f64,
}

/// A model the user can pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Display label.
    pub label: String,
    /// Reasoning efforts it accepts (`low`, `medium`, `high`, …), if any.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// US dollars per million input tokens, when priced.
    #[serde(default)]
    pub input_usd_per_million: Option<f64>,
    /// US dollars per million output tokens, when priced.
    #[serde(default)]
    pub output_usd_per_million: Option<f64>,
}

impl ModelChoice {
    /// `provider/model`, how a choice is remembered.
    #[must_use]
    pub fn id(&self) -> String {
        if self.provider.is_empty() {
            self.model.clone()
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }
}

/// What the assistant reports to the app.
#[derive(Debug)]
pub enum AssistantEvent {
    /// Connected to Bcode (installed or embedded); models available.
    Ready {
        /// `installed` or `embedded`, with the version when known.
        runtime: String,
        /// Models to choose from.
        models: Vec<ModelChoice>,
    },
    /// Attaching failed; the panel shows why.
    Unavailable(String),
    /// A conversation changed (full snapshot; replaces the previous one).
    Transcript(Transcript),
    /// Saved conversations.
    Conversations(Vec<ConversationSummary>),
    /// A tool needs the app.
    Host(HostRequest),
    /// Another bslackin took the conversation.
    ClaimLost(String),
    /// A non-fatal error (submit failed, …).
    Error(String),
}

/// What goes with each message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnContext {
    /// What the user is looking at (kept with the message).
    pub screen: String,
    /// The messages on screen (sent for this turn only).
    pub focus: Option<String>,
}
