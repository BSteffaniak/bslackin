//! The application's state.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use bmux_tui::geometry::Rect;
use bmux_tui_runtime::RuntimeHandle;
use bslackin_config::Config;
use bslackin_engine::{ChannelView, Identity, LiveSource, ReadState, Session, UserView};
use bslackin_theme::{Theme, Tone};

use crate::assistant::Assistant;
use crate::feed::Feed;
use crate::images::Images;
use crate::keymap::{Action, Keymap};
use crate::lines::Hit;
use crate::modal::{Confirm, Modal};
use crate::msg::Msg;
use crate::output::Output;
use crate::panes::{PaneId, Panes};
use crate::store::{Remembered, Store};

/// Conversations remembered as recent.
const RECENT: usize = 30;
/// Notices shown at once.
const TOASTS: usize = 4;

/// Where the keyboard is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The sidebar.
    Sidebar,
    /// Browsing the conversation's messages.
    Messages,
    /// Typing a message.
    Composer,
    /// Browsing the thread's messages.
    Thread,
    /// Typing a reply.
    ThreadComposer,
    /// Typing to the assistant.
    Assistant,
}

impl Focus {
    /// The pane it is in.
    #[must_use]
    pub const fn pane(self) -> PaneId {
        match self {
            Self::Sidebar => PaneId::Sidebar,
            Self::Messages | Self::Composer => PaneId::Messages,
            Self::Thread | Self::ThreadComposer => PaneId::Thread,
            Self::Assistant => PaneId::Assistant,
        }
    }

    /// Whether typed characters are text.
    #[must_use]
    pub const fn typing(self) -> bool {
        matches!(
            self,
            Self::Composer | Self::ThreadComposer | Self::Assistant
        )
    }
}

/// How new messages arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// Not known yet.
    Connecting,
    /// As they happen.
    On(LiveSource),
    /// The connection was lost; retrying.
    Lost,
    /// By asking every few seconds.
    Polling,
}

/// A row of the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarRow {
    /// A heading.
    Heading(&'static str),
    /// A conversation, by ID.
    Conversation(String),
}

/// A notice.
#[derive(Debug, Clone)]
pub struct Toast {
    /// Its color.
    pub tone: Tone,
    /// What it says.
    pub text: String,
    /// When it appeared.
    pub since: Instant,
}

/// What a click does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// Move the keyboard.
    Focus(Focus),
    /// Open a conversation, by ID.
    Conversation(String),
    /// Select a message, by timestamp.
    Message(PaneId, String),
    /// Something in a message.
    Hit(PaneId, String, Hit),
    /// Run an action.
    Run(Action),
    /// Answer the assistant's permission request.
    Permit(bool),
    /// Choose a modal's row.
    Choose(usize),
    /// Edit a text box, whose text is drawn here.
    Field,
    /// Nothing: inside a modal.
    Nothing,
    /// Close the modal.
    Dismiss,
}

/// What the terminal UI is started with.
#[derive(Debug)]
pub struct Launch {
    /// The signed-in session, for a person at a terminal.
    pub session: Session,
    /// The configuration.
    pub config: Config,
    /// Where to remember things; nowhere when absent.
    pub state_file: Option<PathBuf>,
}

/// Why the UI cannot start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    /// `[keys]` is wrong.
    #[error("{0}")]
    Keys(String),
}

/// The application.
pub struct App {
    /// The signed-in session.
    pub session: Arc<Session>,
    /// The configuration.
    pub config: Config,
    /// Colors.
    pub theme: Theme,
    /// What the terminal can show.
    pub output: Output,
    /// Keys.
    pub keymap: Keymap,
    /// The layout.
    pub panes: Panes,
    /// What is remembered between runs.
    pub store: Store,
    /// Sends messages to the running app.
    pub hub: Arc<OnceLock<RuntimeHandle<Msg>>>,
    /// Ticks so far.
    pub tick: u64,
    /// The terminal has the user's attention.
    pub attentive: bool,
    /// Where the keyboard is.
    pub focus: Focus,
    /// Who is signed in.
    pub me: Option<Identity>,
    /// The user's conversations.
    pub channels: Vec<ChannelView>,
    /// Active people.
    pub people: Vec<UserView>,
    /// The workspace's own emoji.
    pub emoji: Vec<String>,
    /// How far conversations are read, as far as known.
    pub reads: BTreeMap<String, ReadState>,
    /// Who is active, as far as known.
    pub presence: BTreeMap<String, bool>,
    /// Why the names could not be loaded.
    pub trouble: Option<String>,
    /// The highlighted conversation in the sidebar.
    pub cursor: Option<String>,
    /// The first sidebar row shown.
    pub sidebar_top: std::cell::Cell<usize>,
    /// The sidebar just moved its highlight: show it.
    pub sidebar_reveal: std::cell::Cell<bool>,
    /// The open conversation.
    pub feed: Option<Feed>,
    /// The open thread.
    pub thread: Option<Feed>,
    /// Unsent text of conversations not open now (never saved).
    pub drafts: BTreeMap<crate::msg::FeedKey, String>,
    /// Conversations gone from, for going back.
    pub trail: Vec<String>,
    /// What is in front.
    pub modal: Option<Modal>,
    /// Changes the assistant proposed while something else was in front.
    pub proposals: Vec<Confirm>,
    /// Notices, oldest first.
    pub toasts: Vec<Toast>,
    /// How new messages arrive.
    pub live: Live,
    /// Conversations whose unread state is still to be fetched.
    pub to_check: Vec<String>,
    /// Pictures.
    pub images: Images,
    /// The assistant.
    pub assistant: Assistant,
    /// What was drawn where, for the mouse. Later ones are in front.
    pub regions: RefCell<Vec<(Rect, Click)>>,
    /// The text box a drag started in, and where its text is.
    pub dragging: Option<Rect>,
    /// Bumped when messages must be laid out again (theme, pictures).
    pub version: u64,
}

impl App {
    /// An app that has loaded nothing yet.
    ///
    /// # Errors
    ///
    /// * [`LaunchError::Keys`] if `[keys]` is wrong
    pub fn new(launch: Launch) -> Result<Self, LaunchError> {
        let store = Store::open(launch.state_file);
        let theme = store
            .file
            .theme
            .as_ref()
            .or(launch.config.ui.theme.as_ref())
            .map_or_else(Theme::default, |name| Theme::by_name(name));
        Ok(Self {
            keymap: Keymap::new(&launch.config.keys).map_err(|e| LaunchError::Keys(e.0))?,
            panes: Panes::new(store.file.layout.clone()),
            session: Arc::new(launch.session),
            config: launch.config,
            theme,
            store,
            output: Output::default(),
            hub: Arc::default(),
            tick: 0,
            attentive: true,
            focus: Focus::Sidebar,
            me: None,
            channels: Vec::new(),
            people: Vec::new(),
            emoji: Vec::new(),
            reads: BTreeMap::new(),
            presence: BTreeMap::new(),
            trouble: None,
            cursor: None,
            sidebar_top: std::cell::Cell::new(0),
            sidebar_reveal: std::cell::Cell::new(false),
            feed: None,
            thread: None,
            drafts: BTreeMap::new(),
            trail: Vec::new(),
            modal: None,
            proposals: Vec::new(),
            toasts: Vec::new(),
            live: Live::Connecting,
            to_check: Vec::new(),
            images: Images::default(),
            assistant: Assistant::default(),
            regions: RefCell::new(Vec::new()),
            dragging: None,
            version: 0,
        })
    }

    /// What this profile remembers.
    #[must_use]
    pub fn remembered(&self) -> Remembered {
        let profile = self.store.file.profiles.get(self.session.profile());
        profile.cloned().unwrap_or_default()
    }

    /// Change what this profile remembers.
    pub(crate) fn remember(&mut self, change: impl FnOnce(&mut Remembered)) {
        let profile = self.session.profile().to_owned();
        self.store
            .change(|file| change(file.profiles.entry(profile).or_default()));
    }

    /// Put a conversation at the front of the recent ones.
    pub(crate) fn visited(&mut self, channel: &str) {
        self.remember(|r| {
            r.recent.retain(|id| id != channel);
            r.recent.insert(0, channel.to_owned());
            r.recent.truncate(RECENT);
        });
    }

    /// Say something for a few seconds.
    pub(crate) fn toast(&mut self, tone: Tone, text: impl Into<String>) {
        self.toasts.push(Toast {
            tone,
            text: text.into(),
            since: Instant::now(),
        });
        if self.toasts.len() > TOASTS {
            self.toasts.remove(0);
        }
    }

    /// A conversation by ID.
    #[must_use]
    pub fn channel(&self, id: &str) -> Option<&ChannelView> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// Unread messages of a conversation.
    #[must_use]
    pub fn unread(&self, id: &str) -> usize {
        self.reads.get(id).map_or(0, |r| r.unread)
    }

    /// The conversation open now, by ID.
    #[must_use]
    pub fn open_channel(&self) -> Option<&str> {
        self.feed.as_ref().map(|f| f.key.channel.as_str())
    }

    /// The feed the keyboard is in: the thread, or else the conversation.
    pub(crate) const fn focused_feed(&mut self) -> Option<&mut Feed> {
        match self.focus {
            Focus::Thread | Focus::ThreadComposer => self.thread.as_mut(),
            _ => self.feed.as_mut(),
        }
    }

    /// The sidebar: unread, favorites, channels, people.
    #[must_use]
    pub fn sidebar(&self) -> Vec<SidebarRow> {
        let remembered = self.remembered();
        let favorites: BTreeSet<&str> = remembered.favorites.iter().map(String::as_str).collect();
        let recent = |id: &str| {
            let at = remembered.recent.iter().position(|r| r == id);
            at.unwrap_or(usize::MAX)
        };
        let open = self.open_channel();
        let mut sections: [(&'static str, Vec<&ChannelView>); 4] = [
            ("Unread", Vec::new()),
            ("Favorites", Vec::new()),
            ("Channels", Vec::new()),
            ("Direct messages", Vec::new()),
        ];
        for channel in &self.channels {
            let direct = matches!(channel.kind, "im" | "mpim");
            let section = if self.unread(&channel.id) > 0 && open != Some(&channel.id) {
                0
            } else if favorites.contains(channel.id.as_str()) {
                1
            } else if direct {
                3
            } else {
                2
            };
            sections[section].1.push(channel);
        }
        // Where the user is wanted comes first.
        sections[0].1.sort_by_key(|c| {
            let mentions = self.reads.get(&c.id).map_or(0, |r| r.mentions);
            (
                mentions == 0 && !matches!(c.kind, "im" | "mpim"),
                recent(&c.id),
            )
        });
        sections[3].1.sort_by_key(|c| recent(&c.id));
        sections
            .into_iter()
            .filter(|(_, channels)| !channels.is_empty())
            .flat_map(|(heading, channels)| {
                let rows = channels
                    .into_iter()
                    .map(|c| SidebarRow::Conversation(c.id.clone()));
                std::iter::once(SidebarRow::Heading(heading)).chain(rows)
            })
            .collect()
    }

    /// The scopes keys are looked up in, most specific first.
    #[must_use]
    pub fn scopes(&self) -> Vec<crate::keymap::Scope> {
        use crate::keymap::Scope;
        match &self.modal {
            Some(Modal::Confirm(_)) => return vec![Scope::Confirm],
            Some(Modal::Help(_)) => return vec![Scope::Pager, Scope::Always],
            Some(_) => return vec![Scope::Menu, Scope::Always],
            None => {}
        }
        let composer = match self.focus {
            Focus::Composer => self.feed.as_ref(),
            Focus::ThreadComposer => self.thread.as_ref(),
            _ => None,
        };
        if composer.is_some_and(|f| f.composer.completion.is_some()) {
            return vec![Scope::Completion, Scope::Input, Scope::Always];
        }
        match self.focus {
            Focus::Composer | Focus::ThreadComposer => vec![Scope::Input, Scope::Always],
            Focus::Assistant => vec![Scope::Assistant, Scope::Input, Scope::Always],
            Focus::Sidebar => vec![
                Scope::Sidebar,
                Scope::Navigation,
                Scope::Global,
                Scope::Always,
            ],
            Focus::Messages | Focus::Thread => vec![
                Scope::Messages,
                Scope::Navigation,
                Scope::Global,
                Scope::Always,
            ],
        }
    }
}
