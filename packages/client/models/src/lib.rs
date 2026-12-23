#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Slack data types. Pure data: no I/O.
//!
//! Slack omits fields freely, so everything but identifiers is optional or
//! defaulted, and unknown fields are ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A conversation: channel, private channel, DM or group DM.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // mirrors Slack's object
pub struct Conversation {
    /// `C…`, `G…` or `D…`.
    pub id: String,
    /// The channel name (absent for DMs).
    pub name: Option<String>,
    /// A one-to-one direct message.
    pub is_im: bool,
    /// A group direct message.
    pub is_mpim: bool,
    /// A private channel.
    pub is_private: bool,
    /// Archived (read-only).
    pub is_archived: bool,
    /// Whether the signed-in user is a member.
    pub is_member: bool,
    /// The other person in a DM.
    pub user: Option<String>,
    /// The topic.
    pub topic: Option<TextValue>,
    /// The purpose.
    pub purpose: Option<TextValue>,
    /// Member count.
    pub num_members: Option<u64>,
    /// The read cursor, only from `conversations.info`.
    pub last_read: Option<String>,
    /// Unread messages, only from `conversations.info` on DMs.
    pub unread_count_display: Option<u64>,
}

/// A topic or purpose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextValue {
    /// The text.
    pub value: String,
}

/// A person or bot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct User {
    /// `U…` or `W…`.
    pub id: String,
    /// The handle.
    pub name: String,
    /// Deactivated.
    pub deleted: bool,
    /// A bot.
    pub is_bot: bool,
    /// Time zone name.
    pub tz: Option<String>,
    /// Profile.
    pub profile: Profile,
}

impl User {
    /// The name Slack shows: display name, else real name, else handle.
    #[must_use]
    pub fn label(&self) -> &str {
        [&self.profile.display_name, &self.profile.real_name]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .find(|name| !name.is_empty())
            .unwrap_or(&self.name)
    }
}

/// A user's profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Chosen display name.
    pub display_name: Option<String>,
    /// Full name.
    pub real_name: Option<String>,
    /// Email, with `users:read.email`.
    pub email: Option<String>,
    /// Job title.
    pub title: Option<String>,
    /// Status text.
    pub status_text: Option<String>,
    /// Status emoji (`:name:`).
    pub status_emoji: Option<String>,
}

/// A message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Message {
    /// `message` subtypes such as `channel_join`.
    pub subtype: Option<String>,
    /// The timestamp, which identifies the message in its conversation.
    pub ts: String,
    /// The thread's parent.
    pub thread_ts: Option<String>,
    /// The author.
    pub user: Option<String>,
    /// The posting bot.
    pub bot_id: Option<String>,
    /// The name a bot posted under.
    pub username: Option<String>,
    /// mrkdwn text.
    pub text: String,
    /// Block Kit blocks.
    pub blocks: Vec<Value>,
    /// Legacy attachments and unfurls.
    pub attachments: Vec<Value>,
    /// Files.
    pub files: Vec<File>,
    /// Reactions.
    pub reactions: Vec<Reaction>,
    /// Replies in its thread (parents only).
    pub reply_count: Option<u64>,
    /// Set once edited.
    pub edited: Option<Value>,
    /// The link, in search results.
    pub permalink: Option<String>,
    /// The conversation, in search results.
    pub channel: Option<ChannelRef>,
}

/// The conversation a search result came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelRef {
    /// Conversation ID.
    pub id: String,
    /// Its name (a user ID for DMs).
    pub name: Option<String>,
}

/// A reaction on a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reaction {
    /// Emoji name without colons.
    pub name: String,
    /// How many people reacted.
    pub count: u64,
    /// Who (possibly truncated).
    pub users: Vec<String>,
}

/// A file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct File {
    /// `F…`.
    pub id: String,
    /// File name.
    pub name: Option<String>,
    /// MIME type.
    pub mimetype: Option<String>,
    /// Bytes.
    pub size: Option<u64>,
    /// Authenticated URL.
    pub url_private: Option<String>,
    /// Authenticated download URL.
    pub url_private_download: Option<String>,
    /// Address of a small version, for images. Needs the token.
    pub thumb_360: Option<String>,
    /// The link in Slack.
    pub permalink: Option<String>,
}

/// Who a token belongs to (`auth.test`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Identity {
    /// Workspace URL.
    pub url: String,
    /// Workspace name.
    pub team: String,
    /// Workspace ID.
    pub team_id: String,
    /// Handle.
    pub user: String,
    /// User ID.
    pub user_id: String,
}

/// A page of results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page<T> {
    /// The items.
    pub items: Vec<T>,
    /// Pass back for the next page; `None` at the end.
    pub next_cursor: Option<String>,
}

/// Tokens from `oauth.v2.access`.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokens {
    /// The user access token.
    pub access_token: String,
    /// Present when the app rotates tokens.
    pub refresh_token: Option<String>,
    /// Seconds until expiry, when rotating.
    pub expires_in: Option<i64>,
    /// The app they were issued to.
    pub app_id: Option<String>,
}

impl std::fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuthTokens(<redacted>)")
    }
}

/// A live event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Slack's delivery ID.
    pub id: String,
    /// The event type (`message`, `reaction_added`, …).
    pub kind: String,
    /// The conversation it happened in, when it has one.
    pub channel: Option<String>,
    /// One user the event was authorized for. An app shared by several people
    /// delivers everyone's events on one stream.
    pub authorized_user: Option<String>,
    /// Asks Slack for everyone else it was authorized for.
    pub context: Option<String>,
    /// The event object as Slack sent it.
    pub payload: Value,
}
