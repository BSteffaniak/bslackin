//! Every key binding, configurable.
//!
//! Each bindable behavior is an [`Action`] in a [`Scope`], with a hint, a
//! description, words the command palette matches, and default keys. They are
//! resolved by [`bcode_keymap`] with the user's `[keys]` table, so dispatch,
//! hints, help and the palette all read the same bindings.
//!
//! ```toml
//! [keys.messages]
//! x = "react"       # x reacts (and r no longer does)
//! d = ""            # unbind d
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bcode_keymap::{KeymapAction, KeymapError, KeymapRegistry, SequenceMatch};
use bmux_keyboard::{KeyCode, KeyStroke};

/// Where an action applies. Input is resolved against a stack of scopes, most
/// specific first (see `App::scopes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Always, even while typing.
    Always,
    /// Everywhere outside text boxes.
    Global,
    /// Moving.
    Navigation,
    /// The selected message.
    Messages,
    /// The sidebar.
    Sidebar,
    /// Text boxes.
    Input,
    /// Suggestions while typing.
    Completion,
    /// Pickers.
    Menu,
    /// Confirmations.
    Confirm,
    /// Help.
    Pager,
    /// The assistant.
    Assistant,
}

impl Scope {
    /// Every scope, in help order.
    pub const ALL: [Self; 11] = [
        Self::Always,
        Self::Global,
        Self::Navigation,
        Self::Messages,
        Self::Sidebar,
        Self::Input,
        Self::Completion,
        Self::Menu,
        Self::Confirm,
        Self::Pager,
        Self::Assistant,
    ];

    /// The scope's name in `[keys.<name>]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Global => "global",
            Self::Navigation => "navigation",
            Self::Messages => "messages",
            Self::Sidebar => "sidebar",
            Self::Input => "input",
            Self::Completion => "completion",
            Self::Menu => "menu",
            Self::Confirm => "confirm",
            Self::Pager => "pager",
            Self::Assistant => "assistant",
        }
    }

    /// What it covers, for help.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Always => "Always, even while typing",
            Self::Global => "Everywhere outside text boxes",
            Self::Navigation => "Moving",
            Self::Messages => "The selected message",
            Self::Sidebar => "The sidebar",
            Self::Input => "Text boxes",
            Self::Completion => "Suggestions while typing",
            Self::Menu => "Pickers",
            Self::Confirm => "Confirmations",
            Self::Pager => "Help",
            Self::Assistant => "The assistant",
        }
    }

    fn id(self) -> String {
        format!("bslackin.{}", self.name())
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }
}

macro_rules! actions {
    ($($variant:ident => $scope:ident, $name:literal, $hint:literal, $description:literal,
        $keywords:literal, $palette:literal, [$($key:literal),*];)*) => {
        /// A bindable behavior.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Action {
            $(
                #[doc = $description]
                $variant,
            )*
        }

        impl Action {
            /// Every action, in help order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Where the action applies.
            #[must_use]
            pub const fn scope(self) -> Scope {
                match self { $(Self::$variant => Scope::$scope,)* }
            }

            /// Short name, unique within its scope (`react`).
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)* }
            }

            /// A label for key hints (`react`).
            #[must_use]
            pub const fn hint(self) -> &'static str {
                match self { $(Self::$variant => $hint,)* }
            }

            /// What it does (help and the palette).
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $description,)* }
            }

            /// Extra words the palette matches.
            #[must_use]
            pub const fn keywords(self) -> &'static str {
                match self { $(Self::$variant => $keywords,)* }
            }

            /// Whether the palette offers it (commands, not movement or editing).
            #[must_use]
            pub const fn in_palette(self) -> bool {
                match self { $(Self::$variant => $palette,)* }
            }

            /// Default keys.
            #[must_use]
            pub const fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($key),*],)* }
            }
        }
    };
}

actions! {
    // Always
    Interrupt => Always, "quit-now", "quit", "Quit, even while typing", "exit", false, ["ctrl+c"];
    Switcher => Always, "switcher", "jump", "Jump to a channel or person", "switch open conversation go dm", true, ["ctrl+k"];
    Palette => Always, "palette", "commands", "Run any command", "actions", false, ["ctrl+p"];
    SearchAnywhere => Always, "search-anywhere", "search", "Search, even while typing", "find", false, ["ctrl+s"];
    ToggleAssistant => Always, "assistant", "assistant", "Open or close the assistant", "ask ai chat bcode summarize", true, ["ctrl+o"];
    NextPane => Always, "next-pane", "next pane", "Go to the next pane", "focus switch", false, ["tab"];
    PreviousPane => Always, "previous-pane", "previous pane", "Go to the previous pane", "focus switch", false, ["shift+tab"];
    NextUnread => Always, "next-unread", "next unread", "Go to the next unread conversation", "catch up", true, ["alt+down"];
    PreviousConversation => Always, "back", "back", "Go back to the previous conversation", "last recent", true, ["alt+left"];

    // Global
    Quit => Global, "quit", "quit", "Quit bslackin", "exit close", true, ["q"];
    Help => Global, "help", "help", "Show every key", "keys shortcuts bindings", true, ["?"];
    Search => Global, "search", "search", "Search messages", "find", true, ["/"];
    Compose => Global, "compose", "write", "Write a message", "send type reply", true, ["i", "c"];
    Escape => Global, "escape", "back", "Close the thread, or go to the sidebar", "", false, ["escape"];
    Favorite => Global, "favorite", "favorite", "Pin or unpin the conversation in the sidebar", "star pin", true, ["f"];
    MarkRead => Global, "mark-read", "mark read", "Mark the conversation as read", "seen", true, ["m"];
    Upload => Global, "upload", "upload", "Upload a file to the conversation", "attach send file", true, ["u"];
    Status => Global, "status", "status", "Set your status", "away busy emoji", true, ["shift+s"];
    Themes => Global, "themes", "theme", "Choose a theme", "colors appearance dark light", true, ["shift+t"];
    Refresh => Global, "refresh", "refresh", "Load everything again", "reload update", true, ["shift+r"];
    PaneMaximize => Global, "pane-maximize", "maximize", "Maximize or restore the pane", "zoom fullscreen", true, ["ctrl+w o"];
    PaneMinimize => Global, "pane-minimize", "minimize", "Minimize or restore the pane", "collapse", true, ["ctrl+w z"];
    PaneClose => Global, "pane-close", "close", "Close the pane", "hide", true, ["ctrl+w c"];
    PaneWider => Global, "pane-wider", "wider", "Make the pane wider", "resize grow", true, ["ctrl+w l", ">"];
    PaneNarrower => Global, "pane-narrower", "narrower", "Make the pane narrower", "resize shrink", true, ["ctrl+w h", "<"];
    PaneReset => Global, "pane-reset", "reset layout", "Put every pane back at its default size", "layout sidebar restore", true, ["ctrl+w r"];

    // Navigation
    Up => Navigation, "up", "up", "Move up", "", false, ["k", "up"];
    Down => Navigation, "down", "down", "Move down", "", false, ["j", "down"];
    PageUp => Navigation, "page-up", "page up", "Scroll up a page", "", false, ["pageup", "ctrl+u"];
    PageDown => Navigation, "page-down", "page down", "Scroll down a page", "", false, ["pagedown", "ctrl+d"];
    Top => Navigation, "top", "oldest", "Go to the oldest loaded", "", false, ["g g", "home"];
    Bottom => Navigation, "bottom", "newest", "Go to the newest", "", false, ["shift+g", "end"];

    // Messages
    OpenThread => Messages, "thread", "thread", "Open the thread, or start one", "reply", true, ["enter", "t"];
    React => Messages, "react", "react", "React with an emoji", "reaction thumbs", true, ["r"];
    Edit => Messages, "edit", "edit", "Edit your message", "change fix", true, ["e"];
    Delete => Messages, "delete", "delete", "Delete your message", "remove", true, ["d"];
    Copy => Messages, "copy", "copy", "Copy the message's text", "yank clipboard", true, ["y"];
    CopyLink => Messages, "copy-link", "copy link", "Copy a link to the message", "permalink url", true, ["shift+y"];
    OpenLink => Messages, "open-link", "open link", "Open a link of the message in the browser", "url web", true, ["o"];
    SaveFiles => Messages, "save-files", "save files", "Save the message's files to Downloads", "download attachment", true, ["s"];

    // Sidebar
    OpenConversation => Sidebar, "open", "open", "Open the conversation", "", false, ["enter", "l", "right"];

    // Input
    LeaveInput => Input, "leave", "browse messages", "Leave the text box", "", false, ["escape"];
    NewLine => Input, "new-line", "new line", "Start a new line", "", false, ["alt+enter", "ctrl+j"];
    InputPageUp => Input, "page-up", "scroll up", "Scroll the messages up", "", false, ["pageup"];
    InputPageDown => Input, "page-down", "scroll down", "Scroll the messages down", "", false, ["pagedown"];

    // Completion
    CompletionUp => Completion, "up", "up", "Previous suggestion", "", false, ["up"];
    CompletionDown => Completion, "down", "down", "Next suggestion", "", false, ["down"];
    CompletionAccept => Completion, "accept", "accept", "Use the suggestion", "", false, ["tab", "enter"];
    CompletionClose => Completion, "close", "dismiss", "Dismiss the suggestions", "", false, ["escape"];

    // Menu
    MenuUp => Menu, "up", "up", "Previous", "", false, ["up", "ctrl+p"];
    MenuDown => Menu, "down", "down", "Next", "", false, ["down", "ctrl+n"];
    MenuAccept => Menu, "accept", "choose", "Choose", "", false, ["enter"];
    MenuClose => Menu, "close", "close", "Close", "", false, ["escape"];
    MenuDelete => Menu, "delete", "delete", "Delete the entry (assistant chats)", "", false, ["ctrl+x"];

    // Confirm
    ConfirmYes => Confirm, "yes", "yes", "Do it", "", false, ["y"];
    ConfirmNo => Confirm, "no", "no", "Do not", "", false, ["n", "escape"];

    // Pager
    PagerClose => Pager, "close", "close", "Close help", "", false, ["escape", "q", "?"];
    PagerUp => Pager, "up", "up", "Scroll up", "", false, ["k", "up", "pageup"];
    PagerDown => Pager, "down", "down", "Scroll down", "", false, ["j", "down", "pagedown"];

    // Assistant
    AssistantNew => Assistant, "new", "new chat", "Start a new chat with the assistant", "ai conversation clear", true, ["ctrl+n"];
    AssistantModel => Assistant, "model", "model", "Choose the assistant's model", "ai llm", true, ["ctrl+y"];
    AssistantChats => Assistant, "chats", "chats", "Open an earlier chat with the assistant", "ai history", true, ["ctrl+r"];
    AssistantStop => Assistant, "stop", "stop", "Stop the assistant", "ai cancel", true, ["ctrl+g"];
}

impl Action {
    /// Stable id (`bslackin.messages.react`).
    #[must_use]
    pub fn id(self) -> String {
        format!("{}.{}", self.scope().id(), self.name())
    }

    /// The registry declaration.
    fn definition(self) -> KeymapAction {
        KeymapAction {
            id: self.id(),
            scope: self.scope().id(),
            description: self.label().to_owned(),
            defaults: self.defaults().iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    /// The action with id `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }
}

/// What input resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// An action.
    Action(Action),
    /// The start of a sequence: more keys are needed.
    Pending,
    /// Nothing is bound (text boxes take printable keys).
    Unbound,
}

/// The effective key bindings.
#[derive(Debug, Clone)]
pub struct Keymap {
    registry: KeymapRegistry,
    pending: Vec<KeyStroke>,
    pending_scopes: Vec<Scope>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&BTreeMap::new()).unwrap_or_else(|_| Self::defaults_only())
    }
}

impl Keymap {
    /// Bindings from bslackin's `[keys]` table over the defaults.
    ///
    /// # Errors
    ///
    /// * [`KeymapError`] for an unknown scope or action, a malformed key, or
    ///   conflicting bindings
    pub fn new(config: &BTreeMap<String, BTreeMap<String, String>>) -> Result<Self, KeymapError> {
        let mut overrides: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (scope_name, bindings) in config {
            let scope = Scope::from_name(scope_name)
                .ok_or_else(|| KeymapError(format!("[keys.{scope_name}]: no such scope")))?;
            let table = overrides.entry(scope.id()).or_default();
            for (key, action) in bindings {
                let id = if action.is_empty() {
                    String::new()
                } else {
                    let id = if action.starts_with("bslackin.") {
                        action.clone()
                    } else {
                        format!("{}.{action}", scope.id())
                    };
                    if Action::from_id(&id).is_none_or(|a| a.scope() != scope) {
                        return Err(KeymapError(format!(
                            "[keys.{scope_name}] {key} = \"{action}\": no such action in {scope_name}"
                        )));
                    }
                    id
                };
                table.insert(spelling(key), id);
            }
        }
        let registry =
            bcode_keymap::resolve_registry(Action::ALL.iter().map(|a| a.definition()), overrides)?;
        Ok(Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
        })
    }

    /// The defaults alone (when the defaults themselves fail, which a test
    /// rules out).
    fn defaults_only() -> Self {
        let mut registry = KeymapRegistry::default();
        let _ = registry.register_all(Action::ALL.iter().map(|a| a.definition()));
        Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
        }
    }

    /// Resolve a stroke against `scopes` (most specific first), continuing
    /// any pending sequence. A stroke that breaks a sequence is retried alone.
    pub fn feed(&mut self, scopes: &[Scope], stroke: KeyStroke) -> Resolved {
        let stroke = terminal_stroke(stroke);
        if self.pending_scopes.as_slice() != scopes {
            self.pending.clear();
            self.pending_scopes = scopes.to_vec();
        }
        self.pending.push(stroke);
        let mut waiting = false;
        for scope in scopes {
            match self.registry.resolve_sequence(&scope.id(), &self.pending) {
                SequenceMatch::Complete(id) => {
                    let action = Action::from_id(id);
                    self.pending.clear();
                    return action.map_or(Resolved::Unbound, Resolved::Action);
                }
                SequenceMatch::Pending => waiting = true,
                SequenceMatch::NoMatch => {}
            }
        }
        if waiting {
            return Resolved::Pending;
        }
        let interrupted = self.pending.len() > 1;
        self.pending.clear();
        if interrupted {
            return self.feed(scopes, stroke);
        }
        Resolved::Unbound
    }

    /// Whether a sequence is waiting for more keys.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Abandon a pending sequence.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// The actions that complete the pending sequence, with the rest of
    /// their keys (for the hint bar).
    #[must_use]
    pub fn continuations(&self, scopes: &[Scope]) -> Vec<(String, Action)> {
        let prefix = self.pending.as_slice();
        let mut out = Vec::new();
        for scope in scopes {
            for binding in self.registry.continuations(&scope.id(), prefix) {
                if let Some(action) = Action::from_id(&binding.action) {
                    let rest: Vec<&str> =
                        binding.key.split_whitespace().skip(prefix.len()).collect();
                    out.push((display_key(&rest.join(" ")), action));
                }
            }
        }
        out
    }

    /// The keys bound to an action, as written in configuration.
    #[must_use]
    pub fn keys(&self, action: Action) -> Vec<String> {
        self.registry
            .keys_for_action(&action.scope().id(), &action.id())
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The first key bound to an action, for display (`None` when unbound).
    #[must_use]
    pub fn key(&self, action: Action) -> Option<String> {
        self.keys(action).first().map(|k| display_key(k))
    }

    /// Whether configuration claims a stroke in a scope (so it must not be
    /// typed as text).
    #[must_use]
    pub fn is_overridden(&self, scope: Scope, stroke: KeyStroke) -> bool {
        self.registry
            .is_overridden_key(&scope.id(), terminal_stroke(stroke))
    }

    /// A reference of every scope, action and binding (`bslackin keys`).
    #[must_use]
    pub fn reference(&self) -> String {
        let mut out = String::new();
        for scope in Scope::ALL {
            let _ = writeln!(out, "[keys.{}]  # {}", scope.name(), scope.label());
            for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
                let keys = self.keys(*action);
                let keys = if keys.is_empty() {
                    "(unbound)".to_owned()
                } else {
                    keys.join(", ")
                };
                let _ = writeln!(
                    out,
                    "  {:<20} {:<24} {}",
                    action.name(),
                    keys,
                    action.label()
                );
            }
            out.push('\n');
        }
        out
    }
}

/// A key as configured, with a lone uppercase letter meaning that letter
/// with shift (`G` → `shift+g`), as terminals report it.
fn spelling(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            let mut chars = stroke.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_uppercase() => {
                    format!("shift+{}", c.to_ascii_lowercase())
                }
                _ => stroke.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Terminals report the space bar as `' '`; bindings spell it `space`.
const fn terminal_stroke(mut stroke: KeyStroke) -> KeyStroke {
    if matches!(stroke.key, KeyCode::Char(' ')) {
        stroke.key = KeyCode::Space;
    }
    stroke
}

/// A configured key spelling for display (`shift+a` → `A`, `ctrl+k` → `^K`).
#[must_use]
pub fn display_key(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            if let Some(letter) = stroke.strip_prefix("shift+")
                && letter.len() == 1
                && letter.chars().all(|c| c.is_ascii_lowercase())
            {
                return letter.to_ascii_uppercase();
            }
            if let Some(rest) = stroke.strip_prefix("ctrl+")
                && rest.len() == 1
            {
                return format!("^{}", rest.to_ascii_uppercase());
            }
            if let Some(rest) = stroke.strip_prefix("alt+")
                && !rest.contains('+')
            {
                return format!("alt+{}", display_key(rest));
            }
            match stroke {
                "escape" => "esc".to_owned(),
                "space" => "space".to_owned(),
                "pageup" => "pgup".to_owned(),
                "pagedown" => "pgdn".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                "backspace" => "⌫".to_owned(),
                other => other.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: &str) -> KeyStroke {
        bmux_keyboard::parse_key_stroke(key).unwrap()
    }

    #[test]
    fn defaults_are_valid_and_ids_round_trip() {
        let keymap = Keymap::new(&BTreeMap::new()).expect("defaults are valid");
        for action in Action::ALL {
            assert_eq!(Action::from_id(&action.id()), Some(*action));
            assert!(!keymap.keys(*action).is_empty(), "{}", action.id());
        }
    }

    #[test]
    fn configuration_rebinds_and_sequences_wait() {
        let config: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str("[messages]\nx = \"react\"\nd = \"\"").unwrap();
        let mut keymap = Keymap::new(&config).unwrap();
        let scopes = [Scope::Messages, Scope::Navigation, Scope::Global];
        let mut feed = |key| keymap.feed(&scopes, stroke(key));
        assert_eq!(feed("x"), Resolved::Action(Action::React));
        assert_eq!(feed("r"), Resolved::Unbound);
        assert_eq!(feed("d"), Resolved::Unbound);
        assert_eq!(feed("g"), Resolved::Pending);
        assert_eq!(feed("g"), Resolved::Action(Action::Top));
        // An interrupted sequence retries the key alone.
        assert_eq!(feed("ctrl+w"), Resolved::Pending);
        assert_eq!(feed("x"), Resolved::Action(Action::React));
    }

    #[test]
    fn mistakes_name_the_problem() {
        let bad = |text: &str| {
            let config: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(text).unwrap();
            Keymap::new(&config).unwrap_err().0
        };
        assert!(bad("[nope]\nx = \"react\"").contains("no such scope"));
        assert!(bad("[messages]\nx = \"fly\"").contains("no such action"));
    }
}
