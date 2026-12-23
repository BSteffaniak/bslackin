//! Pickers, prompts, search, confirmations and help.

use std::time::Instant;

use bslackin_engine::{MessageAt, SearchView, Write};
use tokio::sync::oneshot;

use crate::complete::rank;
use crate::field::Field;
use crate::keymap::Action;

/// What a picker's row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Open a conversation, by ID.
    Conversation(String),
    /// Message someone, by handle (there may be no conversation yet).
    Person(String),
    /// Run a command.
    Run(Action),
    /// Use a theme.
    Theme(&'static str),
    /// React with an emoji.
    Emoji(String),
    /// Open a link.
    Link(String),
    /// Use an assistant model (`provider/model`).
    Model(String),
    /// Open an assistant chat.
    Chat(String),
}

/// A picker's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What is shown.
    pub label: String,
    /// More, on the right.
    pub detail: String,
    /// Other words it is found by.
    pub words: String,
    /// What it does.
    pub choice: Choice,
}

/// What a picker is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// Jumping to a conversation.
    Switcher,
    /// Running a command.
    Palette,
    /// Choosing a theme (previewed while moving).
    Themes,
    /// Reacting to a message.
    React(MessageAt),
    /// Opening one of a message's links.
    Links,
    /// The assistant's model.
    Models,
    /// The assistant's chats.
    Chats,
}

/// A list to choose from by typing.
#[derive(Debug)]
pub struct Picker {
    /// What for.
    pub purpose: Purpose,
    /// Every row, best first.
    pub items: Vec<Item>,
    /// The query.
    pub query: Field,
    /// Rows matching the query, best first.
    pub shown: Vec<usize>,
    /// The highlighted one, as an index into `shown`.
    pub selected: usize,
}

impl Picker {
    /// A picker of `items`.
    #[must_use]
    pub fn new(purpose: Purpose, items: Vec<Item>) -> Self {
        let mut picker = Self {
            purpose,
            items,
            query: Field::default(),
            shown: Vec::new(),
            selected: 0,
        };
        picker.filter();
        picker
    }

    /// Match the rows against the query again.
    pub fn filter(&mut self) {
        let query = self.query.text().trim().to_lowercase();
        let query = query.trim_start_matches(['#', '@', ':']);
        let mut found: Vec<(usize, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(at, item)| {
                let label = rank(item.label.trim_start_matches(['#', '@', ':']), query);
                let words = rank(&item.words, query).filter(|r| *r < 9).map(|r| r + 1);
                Some((label.into_iter().chain(words).min()?, at))
            })
            .collect();
        found.sort_unstable();
        self.shown = found.into_iter().map(|(_, at)| at).collect();
        self.selected = 0;
    }

    /// The highlighted row.
    #[must_use]
    pub fn current(&self) -> Option<&Item> {
        self.shown.get(self.selected).map(|at| &self.items[*at])
    }

    /// Move the highlight.
    pub fn step(&mut self, by: isize) {
        let count = isize::try_from(self.shown.len()).unwrap_or(0);
        if count > 0 {
            let at = isize::try_from(self.selected).unwrap_or(0);
            self.selected = usize::try_from((at + by).rem_euclid(count)).unwrap_or(0);
        }
    }
}

/// The reply a confirmation owes the assistant.
pub type Reply = oneshot::Sender<Result<serde_json::Value, String>>;

/// A change waiting for a yes.
#[derive(Debug)]
pub struct Confirm {
    /// The change.
    pub write: Write,
    /// The assistant that asked, if it did.
    pub reply: Option<Reply>,
    /// When it appeared: keys typed for something else do not answer it.
    pub since: Instant,
}

/// What a prompt asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// The first message to someone, by `@handle`.
    Message(String),
    /// The path of a file to upload.
    Upload,
    /// `:emoji: text` of the status.
    Status,
}

/// What is in front of everything else.
#[derive(Debug)]
pub enum Modal {
    /// A picker.
    Pick(Picker),
    /// Search.
    Search {
        /// The query.
        query: Field,
        /// The query the results are for.
        searched: Option<String>,
        /// The results.
        found: Option<Result<SearchView, String>>,
        /// The highlighted one.
        selected: usize,
    },
    /// A yes or no.
    Confirm(Confirm),
    /// A line of text.
    Ask(Ask, Field),
    /// Every key, scrolled by this many rows.
    Help(usize),
}

impl Modal {
    /// Its text box.
    pub const fn field(&mut self) -> Option<&mut Field> {
        match self {
            Self::Pick(picker) => Some(&mut picker.query),
            Self::Search { query, .. } => Some(query),
            Self::Ask(_, field) => Some(field),
            Self::Confirm(_) | Self::Help(_) => None,
        }
    }
}
