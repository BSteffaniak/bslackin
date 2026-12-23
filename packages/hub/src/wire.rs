//! What a hub says.

use bslackin_client::models::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One message from a hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    /// The hub has not reached Slack yet.
    Connecting,
    /// Slack is connected. Anything before this may have been missed.
    Up,
    /// Slack is not connected.
    Down {
        /// Why.
        why: String,
    },
    /// An event, from a local hub.
    Event {
        /// Slack's event.
        event: Box<Event>,
    },
    /// Something changed, from a team hub.
    Notice {
        /// What.
        notice: Notice,
    },
}

/// That a message appeared, changed or went away, without its contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// What happened.
    pub kind: Kind,
    /// Conversation ID.
    pub channel: String,
    /// The message.
    pub ts: String,
    /// The thread it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
}

/// What happened to a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// It is new.
    New,
    /// Its text or reactions changed.
    Changed,
    /// It was deleted.
    Deleted,
}

impl Notice {
    /// The notice of an event, or `None` for events about no message.
    #[must_use]
    pub fn of(event: &Event) -> Option<Self> {
        let payload = &event.payload;
        let (kind, ts, thread) = match (event.kind.as_str(), payload["subtype"].as_str()) {
            ("message", Some("message_changed")) => {
                let message = &payload["message"];
                (Kind::Changed, &message["ts"], &message["thread_ts"])
            }
            ("message", Some("message_deleted")) => (
                Kind::Deleted,
                &payload["deleted_ts"],
                &payload["previous_message"]["thread_ts"],
            ),
            ("message", _) => (Kind::New, &payload["ts"], &payload["thread_ts"]),
            ("reaction_added" | "reaction_removed", _) => {
                (Kind::Changed, &payload["item"]["ts"], &Value::Null)
            }
            _ => return None,
        };
        Some(Self {
            kind,
            channel: event.channel.clone()?,
            ts: ts.as_str()?.to_owned(),
            thread_ts: thread.as_str().map(str::to_owned),
        })
    }
}
