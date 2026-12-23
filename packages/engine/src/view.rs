//! What reads return: the CLI's JSON, so fields are only ever added.

use bslackin_client::models::{Conversation, Message, User};
use serde::Serialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::directory::Directory;
use crate::markup::{Block, Parser};
use crate::text;

/// A message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MessageView {
    /// `<channel ID>:<ts>`, accepted wherever a message is.
    pub r#ref: String,
    /// Conversation ID.
    pub channel: String,
    /// `#name` or `@handle`.
    pub channel_name: String,
    /// Timestamp, which is also its ID in the conversation.
    pub ts: String,
    /// The same moment in RFC 3339, UTC.
    pub time: String,
    /// Author's user or bot ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Author's name.
    pub user_name: String,
    /// Text with mentions and links resolved.
    pub text: String,
    /// Slack's subtype (`bot_message`, `channel_join`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// The thread's parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    /// Replies, on thread parents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u64>,
    /// Whether it was edited.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// Reactions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionView>,
    /// Files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// Link, in search results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permalink: Option<String>,
    /// The content, structured (not part of the JSON).
    #[serde(skip)]
    pub body: Vec<Block>,
    /// The text as Slack stores it (not part of the JSON).
    #[serde(skip)]
    pub source: String,
}

/// A reaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReactionView {
    /// Emoji name.
    pub name: String,
    /// How many.
    pub count: u64,
    /// The signed-in user reacted with it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
}

/// A file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileView {
    /// ID, for `files get`.
    pub id: String,
    /// Name.
    pub name: String,
    /// MIME type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mimetype: Option<String>,
    /// Bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// A small version of an image (not part of the JSON).
    #[serde(skip)]
    pub thumbnail: Option<String>,
}

/// Messages, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HistoryView {
    /// Messages, oldest first.
    pub messages: Vec<MessageView>,
    /// Pass as `--cursor` for more; absent at the end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Search results, in Slack's order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SearchView {
    /// Matches.
    pub messages: Vec<MessageView>,
    /// All matches.
    pub total: u64,
    /// This page.
    pub page: u64,
    /// Number of pages.
    pub pages: u64,
}

/// A conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelView {
    /// ID.
    pub id: String,
    /// `#name` or `@handle`.
    pub name: String,
    /// `public`, `private`, `im` or `mpim`.
    pub kind: &'static str,
    /// Whether the user is in it.
    pub member: bool,
    /// Topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Member count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<u64>,
    /// The other person's ID, for direct messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// A person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserView {
    /// ID; mention with `<@ID>`.
    pub id: String,
    /// Handle.
    pub handle: String,
    /// Shown name.
    pub name: String,
    /// Full name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_name: Option<String>,
    /// Title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Time zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    /// Whether it is a bot.
    pub bot: bool,
}

/// Unread conversations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UnreadView {
    /// Those with unread messages.
    pub channels: Vec<UnreadChannel>,
    /// How many conversations were checked.
    pub checked: usize,
    /// How many were not, because of the limit.
    pub unchecked: usize,
}

/// One conversation's unread messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnreadChannel {
    /// ID.
    pub id: String,
    /// `#name` or `@handle`.
    pub name: String,
    /// Unread messages (at least this many when `more`).
    pub unread: usize,
    /// Whether there are more than were read.
    pub more: bool,
    /// The unread messages, oldest first.
    pub messages: Vec<MessageView>,
}

fn filled(value: Option<&str>) -> Option<String> {
    value.filter(|v| !v.is_empty()).map(str::to_owned)
}

/// A Slack timestamp in RFC 3339.
pub fn rfc3339(ts: &str) -> String {
    ts.split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

pub fn message(message: &Message, channel: &str, name: &str, names: &Directory) -> MessageView {
    let me = names.me.as_ref().map_or("", |me| me.user_id.as_str());
    let user = message.user.clone().or_else(|| message.bot_id.clone());
    let user_name = message
        .user
        .as_deref()
        .and_then(|id| text::Names::user(names, id))
        .or_else(|| filled(message.username.as_deref()))
        .or_else(|| user.clone())
        .unwrap_or_else(|| "unknown".to_owned());
    MessageView {
        r#ref: format!("{channel}:{}", message.ts),
        channel: channel.to_owned(),
        channel_name: name.to_owned(),
        ts: message.ts.clone(),
        time: rfc3339(&message.ts),
        user,
        user_name,
        text: text::render(&text::source(message), names),
        subtype: message.subtype.clone(),
        thread_ts: message.thread_ts.clone(),
        reply_count: message.reply_count.filter(|&n| n > 0),
        edited: message.edited.is_some(),
        reactions: message
            .reactions
            .iter()
            .map(|r| ReactionView {
                name: r.name.clone(),
                count: r.count,
                mine: r.users.iter().any(|u| u == me),
            })
            .collect(),
        files: message
            .files
            .iter()
            .map(|f| FileView {
                id: f.id.clone(),
                name: f.name.clone().unwrap_or_default(),
                mimetype: filled(f.mimetype.as_deref()),
                size: f.size,
                thumbnail: f.thumb_360.clone(),
            })
            .collect(),
        permalink: message.permalink.clone(),
        body: Parser { names, me }.message(message),
        source: message.text.clone(),
    }
}

pub const fn kind(conversation: &Conversation) -> &'static str {
    if conversation.is_im {
        "im"
    } else if conversation.is_mpim {
        "mpim"
    } else if conversation.is_private {
        "private"
    } else {
        "public"
    }
}

pub fn channel(conversation: &Conversation, label: String) -> ChannelView {
    ChannelView {
        id: conversation.id.clone(),
        name: label,
        kind: kind(conversation),
        member: conversation.is_member || conversation.is_im || conversation.is_mpim,
        topic: filled(conversation.topic.as_ref().map(|t| t.value.as_str())),
        members: conversation.num_members,
        user: conversation.user.clone().filter(|_| conversation.is_im),
    }
}

pub fn user(user: &User) -> UserView {
    UserView {
        id: user.id.clone(),
        handle: user.name.clone(),
        name: user.label().to_owned(),
        real_name: filled(user.profile.real_name.as_deref()),
        title: filled(user.profile.title.as_deref()),
        tz: user.tz.clone(),
        bot: user.is_bot,
    }
}
