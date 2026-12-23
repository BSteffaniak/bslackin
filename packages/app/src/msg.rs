//! What background work reports to the app.

use bslackin_engine::{
    ChannelView, HistoryView, LiveUpdate, MessageAt, MessageView, ReadState, SearchView, UserView,
    WriteResult,
};
use bslackin_theme::Tone;

use crate::images::Picture;

/// Which messages of a feed a history reply holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slice {
    /// The newest.
    Latest,
    /// The ones before those loaded.
    Older,
    /// The ones up to this message.
    At(String),
}

/// Identifies a feed: the conversation and, for threads, the root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeedKey {
    /// Conversation ID.
    pub channel: String,
    /// The thread's root.
    pub root: Option<String>,
}

/// Everyone and everywhere.
#[derive(Debug)]
pub struct Directory {
    /// Who is signed in.
    pub me: bslackin_engine::Identity,
    /// The user's conversations.
    pub channels: Vec<ChannelView>,
    /// Active people.
    pub people: Vec<UserView>,
}

/// A message to the app.
#[derive(Debug)]
pub enum Msg {
    /// The first event.
    Start,
    /// Animation and housekeeping.
    Tick,
    /// Reading the terminal failed.
    InputError(std::io::Error),
    /// Names arrived.
    Directory(Box<Result<Directory, String>>),
    /// The workspace's own emoji.
    Emoji(Vec<String>),
    /// Messages arrived.
    History {
        /// Whose.
        key: FeedKey,
        /// Which.
        slice: Slice,
        /// Them.
        reply: Result<HistoryView, String>,
    },
    /// How far a conversation is read.
    Reads(String, Result<ReadState, String>),
    /// Whether someone is active.
    Presence(String, bool),
    /// Something happened in Slack.
    Live(Box<LiveUpdate>),
    /// Live events are not available, and why.
    LiveEnded(String),
    /// An image arrived.
    Picture(String, Picture),
    /// A write finished.
    Wrote {
        /// What was being done, for the error message.
        what: &'static str,
        /// The feed it belongs to, and the text to restore if it failed.
        sent: Option<(FeedKey, String)>,
        /// How it went.
        result: Result<Box<WriteResult>, String>,
    },
    /// Search results for a query.
    Found(String, Result<SearchView, String>),
    /// A conversation or message to show was looked up.
    Go(Result<Destination, String>),
    /// A draft was addressed.
    Draft(Destination, String),
    /// A message's text, ready for editing.
    Editing(MessageAt, String),
    /// Text for the clipboard, and what to say.
    Clipboard(String, &'static str),
    /// Something to tell the user.
    Toast(Tone, String),
    /// The assistant's.
    Assistant(bslackin_assistant_models::AssistantEvent),
    /// The assistant connected, or did not.
    AssistantAttached(Result<crate::assistant::Backend, String>),
    /// A reply to the assistant, once a lookup finished.
    AssistantOpened(
        crate::modal::Reply,
        Result<Destination, String>,
        Option<String>,
    ),
}

/// Where to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// Conversation ID.
    pub channel: String,
    /// `#name` or `@handle`.
    pub label: String,
    /// A thread to open.
    pub root: Option<String>,
    /// A message to select.
    pub ts: Option<String>,
}

/// The message of a feed view, for tests and tools.
#[must_use]
pub fn at(message: &MessageView) -> MessageAt {
    MessageAt {
        place: bslackin_engine::Place {
            id: Some(message.channel.clone()),
            user: None,
            label: message.channel_name.clone(),
        },
        channel: message.channel.clone(),
        ts: message.ts.clone(),
        thread_ts: message.thread_ts.clone(),
    }
}
