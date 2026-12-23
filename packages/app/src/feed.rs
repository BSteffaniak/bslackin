//! A conversation or thread as shown: its messages, position and composer.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bslackin_engine::{HistoryView, MessageAt, MessageView};

use crate::complete::Completion;
use crate::field::Field;
use crate::lines::Layout;
use crate::msg::{FeedKey, Slice};

/// Where a message is typed.
#[derive(Debug, Default)]
pub struct Composer {
    /// The text.
    pub field: Field,
    /// The message being edited, instead of a new one.
    pub editing: Option<MessageAt>,
    /// Suggestions for the word being typed.
    pub completion: Option<Completion>,
}

/// A conversation or thread.
#[derive(Debug)]
pub struct Feed {
    /// Which.
    pub key: FeedKey,
    /// `#name` or `@handle`.
    pub label: String,
    /// Oldest first.
    pub messages: Vec<MessageView>,
    /// For the messages before these.
    pub older: Option<String>,
    /// The first load has not finished.
    pub loading: bool,
    /// Older messages are on their way.
    pub loading_older: bool,
    /// Why loading failed.
    pub error: Option<String>,
    /// These are not the newest messages.
    pub detached: bool,
    /// The selected message, by timestamp.
    pub selected: Option<String>,
    /// Rows scrolled up from the newest.
    pub scroll: Cell<usize>,
    /// Bring the selection into view when drawn.
    pub reveal: Cell<bool>,
    /// The last message read before opening.
    pub divider: Option<String>,
    /// The composer.
    pub composer: Composer,
    /// Texts being sent.
    pub sending: Vec<String>,
    /// Rows shown and in total, as last drawn.
    pub extent: Cell<(usize, usize)>,
    /// Rows were added below while scrolled up: stay put when drawn.
    pub hold: Cell<bool>,
    layout: RefCell<Option<(usize, u64, Rc<Layout>)>>,
}

impl Feed {
    /// An empty feed about to load.
    #[must_use]
    pub fn new(key: FeedKey, label: String) -> Self {
        Self {
            key,
            label,
            messages: Vec::new(),
            older: None,
            loading: true,
            loading_older: false,
            error: None,
            detached: false,
            selected: None,
            scroll: Cell::new(0),
            reveal: Cell::new(false),
            divider: None,
            composer: Composer::default(),
            sending: Vec::new(),
            extent: Cell::new((0, 0)),
            hold: Cell::new(false),
            layout: RefCell::new(None),
        }
    }

    /// The rows at `width`, made anew when the messages or `version` changed.
    pub fn layout(&self, width: usize, version: u64, make: impl FnOnce() -> Layout) -> Rc<Layout> {
        let mut cached = self.layout.borrow_mut();
        match &*cached {
            Some((w, v, layout)) if (*w, *v) == (width, version) => Rc::clone(layout),
            _ => {
                let layout = Rc::new(make());
                *cached = Some((width, version, Rc::clone(&layout)));
                layout
            }
        }
    }

    /// The messages changed.
    pub fn changed(&self) {
        self.layout.replace(None);
    }

    /// Whether everything shown was read, so there is no "New" line to keep.
    fn caught_up(&self) -> bool {
        let last = self.messages.last().map(|m| m.ts.as_str());
        self.divider.as_deref() >= last
    }

    fn catch_up(&mut self) {
        if self.divider.is_some() {
            self.divider = self.messages.last().map(|m| m.ts.clone());
        }
    }

    /// Take in a history reply. `watched`: the user is looking at it.
    pub fn receive(&mut self, slice: &Slice, history: HistoryView, watched: bool) {
        let caught_up = watched && !self.loading && self.caught_up();
        self.loading = false;
        self.error = None;
        let mut page = history.messages;
        match slice {
            Slice::Older => {
                self.loading_older = false;
                self.older = history.next_cursor;
                page.append(&mut self.messages);
                self.messages = page;
            }
            Slice::At(ts) => {
                self.detached = true;
                self.messages = page;
                self.older = history.next_cursor;
                self.select(ts);
            }
            Slice::Latest => {
                self.merge(page, history.next_cursor);
                if caught_up {
                    self.catch_up();
                }
            }
        }
        self.changed();
    }

    /// Replace what overlaps the newest page, keeping older messages.
    fn merge(&mut self, page: Vec<MessageView>, cursor: Option<String>) {
        let first = page.first().map(|m| m.ts.clone());
        let last = self.messages.last().map(|m| m.ts.clone());
        // With a gap in between, what was loaded no longer connects.
        let connected = !self.detached
            && match (&first, &last) {
                (Some(first), Some(last)) => first <= last,
                _ => false,
            };
        self.detached = false;
        if !connected || cursor.is_none() {
            self.older = cursor;
            self.messages = page;
        } else if let Some(first) = first {
            self.messages.retain(|m| m.ts < first);
            self.messages.extend(page);
        }
        if self.scroll.get() > 0 && last != self.messages.last().map(|m| m.ts.clone()) {
            self.hold.set(true);
        }
    }

    /// Add or replace a message that just arrived.
    pub fn arrive(&mut self, message: MessageView, watched: bool) {
        if self.loading || self.detached {
            return;
        }
        let caught_up = watched && self.caught_up();
        match self.messages.binary_search_by(|m| m.ts.cmp(&message.ts)) {
            Ok(at) => {
                // An edit does not say how many replies there are.
                let replies = self.messages[at].reply_count;
                let reactions = std::mem::take(&mut self.messages[at].reactions);
                self.messages[at] = message;
                let new = &mut self.messages[at];
                new.reply_count = new.reply_count.or(replies);
                if new.reactions.is_empty() {
                    new.reactions = reactions;
                }
            }
            Err(at) => {
                self.messages.insert(at, message);
                self.hold.set(self.scroll.get() > 0);
            }
        }
        if caught_up {
            self.catch_up();
        }
        self.changed();
    }

    /// Forget a deleted message.
    pub fn remove(&mut self, ts: &str) {
        self.messages.retain(|m| m.ts != ts);
        self.changed();
    }

    /// A message, to change it.
    pub fn message_mut(&mut self, ts: &str) -> Option<&mut MessageView> {
        self.changed();
        self.messages.iter_mut().find(|m| m.ts == ts)
    }

    /// Select a message and show it.
    pub fn select(&mut self, ts: &str) {
        self.selected = Some(ts.to_owned());
        self.reveal.set(true);
    }

    /// The selected message, or the newest.
    #[must_use]
    pub fn current(&self) -> Option<&MessageView> {
        self.position().map(|at| &self.messages[at])
    }

    fn position(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|ts| self.messages.iter().position(|m| m.ts == *ts))
            .or_else(|| self.messages.len().checked_sub(1))
    }

    /// Move the selection.
    pub fn step(&mut self, by: isize) {
        let Some(at) = self.position() else { return };
        // The first key press selects the newest message.
        let to = if self.selected.is_none() {
            at
        } else {
            at.saturating_add_signed(by).min(self.messages.len() - 1)
        };
        let ts = self.messages[to].ts.clone();
        self.select(&ts);
    }

    /// Scroll by rows (positive is up).
    pub fn scroll_by(&self, rows: isize) {
        let (shown, total) = self.extent.get();
        let to = self.scroll.get().saturating_add_signed(rows);
        self.scroll.set(to.min(total.saturating_sub(shown)));
    }

    /// Back to the newest.
    pub fn show_newest(&mut self) {
        self.scroll.set(0);
        self.selected = None;
    }

    /// Whether older messages should be fetched now.
    #[must_use]
    pub const fn wants_older(&self) -> bool {
        let (shown, total) = self.extent.get();
        self.older.is_some()
            && !self.loading_older
            && self.scroll.get() + shown + shown / 2 >= total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(ts: &str) -> MessageView {
        MessageView {
            ts: ts.to_owned(),
            ..MessageView::default()
        }
    }

    fn page(range: std::ops::Range<u32>, cursor: Option<&str>) -> HistoryView {
        HistoryView {
            messages: range.map(|n| message(&format!("{n:03}"))).collect(),
            next_cursor: cursor.map(str::to_owned),
        }
    }

    fn feed() -> Feed {
        let key = FeedKey {
            channel: "C1".to_owned(),
            root: None,
        };
        Feed::new(key, "#general".to_owned())
    }

    #[test]
    fn a_refresh_keeps_older_messages_and_their_cursor() {
        let mut feed = feed();
        feed.receive(&Slice::Latest, page(10..20, Some("a")), true);
        feed.receive(&Slice::Older, page(0..10, Some("b")), true);
        feed.receive(&Slice::Latest, page(12..22, Some("c")), true);
        assert_eq!(feed.messages.len(), 22);
        assert_eq!(feed.older.as_deref(), Some("b"));
        // After a long gap only the new page is continuous.
        feed.receive(&Slice::Latest, page(50..60, Some("d")), true);
        assert_eq!(feed.messages.len(), 10);
        assert_eq!(feed.older.as_deref(), Some("d"));
    }

    #[test]
    fn a_message_arriving_twice_is_shown_once() {
        let mut feed = feed();
        feed.receive(&Slice::Latest, page(0..3, None), true);
        feed.arrive(message("003"), true);
        feed.arrive(message("003"), true);
        assert_eq!(feed.messages.len(), 4);
        feed.remove("001");
        assert_eq!(feed.messages.len(), 3);
    }

    #[test]
    fn the_new_line_stays_where_reading_stopped() {
        let mut feed = feed();
        feed.divider = Some("001".to_owned());
        feed.receive(&Slice::Latest, page(0..3, None), true);
        feed.arrive(message("003"), true);
        assert_eq!(feed.divider.as_deref(), Some("001"));
        // Read to the end, messages arriving in view are not "new"…
        feed.divider = Some("003".to_owned());
        feed.arrive(message("004"), true);
        assert_eq!(feed.divider.as_deref(), Some("004"));
        // …but those arriving while away are.
        feed.arrive(message("005"), false);
        assert_eq!(feed.divider.as_deref(), Some("004"));
    }

    #[test]
    fn the_first_step_selects_the_newest() {
        let mut feed = feed();
        feed.receive(&Slice::Latest, page(0..3, None), true);
        feed.step(-1);
        assert_eq!(feed.selected.as_deref(), Some("002"));
        feed.step(-1);
        assert_eq!(feed.selected.as_deref(), Some("001"));
        feed.step(9);
        assert_eq!(feed.selected.as_deref(), Some("002"));
    }
}
