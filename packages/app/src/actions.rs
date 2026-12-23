//! What each action does.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bmux_tui_components::panel_layout::PanelCommand;
use bmux_tui_runtime::Update;
use bslackin_engine::markup::{Block, SpanKind};
use bslackin_engine::{MessageView, Place, Write};
use bslackin_theme::{Theme, Tone};

use crate::assistant::Request;
use crate::complete::Sources;
use crate::feed::Feed;
use crate::field::Field;
use crate::keymap::Action;
use crate::lines;
use crate::modal::{Ask, Choice, Confirm, Item, Modal, Picker, Purpose};
use crate::msg::{FeedKey, Msg, Slice, at};
use crate::state::{App, Focus, SidebarRow};
use crate::{outside, tasks};

/// Emoji offered first when reacting.
const USUAL: [&str; 12] = [
    "+1",
    "heart",
    "joy",
    "tada",
    "eyes",
    "white_check_mark",
    "raised_hands",
    "fire",
    "pray",
    "thinking_face",
    "rocket",
    "-1",
];
/// A proposal appears while the user may be typing: keys this soon after are
/// not an answer to it.
const GUARD: Duration = Duration::from_millis(700);

fn item(label: impl Into<String>, detail: impl Into<String>, choice: Choice) -> Item {
    Item {
        label: label.into(),
        detail: detail.into(),
        words: String::new(),
        choice,
    }
}

/// The links of a message, in order.
fn links(message: &MessageView) -> Vec<(String, String)> {
    fn walk(blocks: &[Block], out: &mut Vec<(String, String)>) {
        for block in blocks {
            let spans = match block {
                Block::Paragraph(s) | Block::Heading(s) | Block::Context(s) | Block::Quote(s) => s,
                Block::Item { spans, .. } => spans,
                Block::Attachment(inner) => {
                    walk(inner, out);
                    continue;
                }
                _ => continue,
            };
            for span in spans {
                if let SpanKind::Link(url) = &span.kind
                    && !out.iter().any(|(_, u)| u == url)
                {
                    out.push((span.text.clone(), url.clone()));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&message.body, &mut out);
    out
}

impl App {
    /// Run an action.
    #[allow(clippy::too_many_lines)] // one arm per action
    pub(crate) fn run(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::Interrupt | Action::Quit => return Update::exit(),
            Action::Switcher => self.open_switcher(),
            Action::Palette => self.open_palette(),
            Action::Search | Action::SearchAnywhere => {
                self.modal = Some(Modal::Search {
                    query: Field::default(),
                    searched: None,
                    found: None,
                    selected: 0,
                });
            }
            Action::ToggleAssistant => return self.toggle_assistant(),
            Action::NextPane => self.cycle_pane(1),
            Action::PreviousPane => self.cycle_pane(-1),
            Action::NextUnread => return self.next_unread(),
            Action::PreviousConversation => {
                let Some(back) = self.trail.pop() else {
                    return Update::none();
                };
                let update = self.open(&back, None);
                self.trail.pop();
                return update;
            }
            Action::Help => self.modal = Some(Modal::Help(0)),
            Action::Compose => self.focus_composer(),
            Action::Escape => self.escape(),
            Action::Favorite => self.toggle_favorite(),
            Action::MarkRead => {
                if let Some(feed) = &mut self.feed {
                    feed.divider = feed.messages.last().map(|m| m.ts.clone());
                    feed.changed();
                }
                return Update::redraw().merge(self.mark_read());
            }
            Action::Upload if self.feed.is_some() => {
                self.modal = Some(Modal::Ask(Ask::Upload, Field::default()));
            }
            Action::Status => self.modal = Some(Modal::Ask(Ask::Status, Field::default())),
            Action::Themes => self.open_themes(),
            Action::Refresh => {
                let update = Update::redraw().with_command(tasks::directory(&self.session));
                return update.merge(self.reload());
            }
            Action::PaneMaximize => return self.pane_command(PanelCommand::ToggleMaximize),
            Action::PaneMinimize => return self.pane_command(PanelCommand::ToggleMinimize),
            Action::PaneClose => return self.close_pane(),
            Action::PaneWider => return self.resize_pane(1),
            Action::PaneNarrower => return self.resize_pane(-1),
            Action::PaneReset => return self.reset_panes(),
            Action::Up => return self.step(-1),
            Action::Down => return self.step(1),
            Action::PageUp | Action::InputPageUp => return self.page(1),
            Action::PageDown | Action::InputPageDown => return self.page(-1),
            Action::Top => return self.jump_to_end(false),
            Action::Bottom => return self.jump_to_end(true),
            Action::OpenThread => return self.reply(),
            Action::React => self.open_reactions(),
            Action::Edit => return self.edit(),
            Action::Delete => self.delete(),
            Action::Copy => {
                if let Some(text) = self.current().map(|m| m.text.clone()) {
                    self.copy(&text, "Message copied");
                }
            }
            Action::CopyLink => {
                if let Some(at) = self.current().map(at) {
                    return Update::none().with_command(tasks::permalink(&self.session, at));
                }
            }
            Action::OpenLink => self.open_links(),
            Action::SaveFiles => return self.save_files(),
            Action::OpenConversation => {
                if let Some(id) = self.cursor.clone() {
                    let update = self.open(&id, None);
                    self.focus = Focus::Composer;
                    return update;
                }
            }
            Action::LeaveInput => self.leave_input(),
            Action::NewLine => match self.focus {
                Focus::Assistant => self.assistant.field.new_line(),
                _ => {
                    if let Some(feed) = self.focused_feed() {
                        feed.composer.field.new_line();
                    }
                }
            },
            Action::CompletionUp => self.step_completion(-1),
            Action::CompletionDown => self.step_completion(1),
            Action::CompletionAccept => self.accept_completion(None),
            Action::CompletionClose => {
                if let Some(feed) = self.focused_feed() {
                    feed.composer.completion = None;
                }
            }
            Action::MenuUp => self.step_modal(-1),
            Action::MenuDown => self.step_modal(1),
            Action::MenuAccept => return self.accept_modal(),
            Action::MenuClose | Action::PagerClose => self.close_modal(),
            Action::MenuDelete => return self.delete_chat(),
            Action::ConfirmYes => return self.answer(true),
            Action::ConfirmNo => return self.answer(false),
            Action::PagerUp => self.step_modal(-3),
            Action::PagerDown => self.step_modal(3),
            Action::AssistantNew => {
                let update = self.show_assistant();
                self.assistant.transcript = None;
                self.assistant.scroll = 0;
                if self.assistant.backend.is_some() {
                    return update.merge(self.request(Request::New));
                }
                return update;
            }
            Action::AssistantModel => {
                let update = self.show_assistant();
                self.open_models();
                return update;
            }
            Action::AssistantChats => {
                let update = self.show_assistant();
                self.open_chats();
                if self.assistant.backend.is_some() {
                    return update.merge(self.request(Request::Chats));
                }
                return update;
            }
            Action::AssistantStop if self.assistant.busy() => return self.request(Request::Stop),
            Action::Upload | Action::AssistantStop => return Update::none(),
        }
        Update::redraw()
    }

    /// The selected message (or newest) of the feed the keyboard is in.
    fn current(&self) -> Option<&MessageView> {
        let feed = match self.focus {
            Focus::Thread | Focus::ThreadComposer => self.thread.as_ref(),
            _ => self.feed.as_ref(),
        };
        feed.and_then(Feed::current)
    }

    pub(crate) fn copy(&mut self, text: &str, said: &str) {
        match outside::copy(text) {
            Ok(()) => self.toast(Tone::Success, said),
            Err(e) => self.toast(Tone::Error, format!("Cannot copy: {e}")),
        }
    }

    pub(crate) fn browse(&mut self, url: &str) {
        match outside::open_url(url) {
            Ok(()) => self.toast(Tone::Info, "Opened in your browser"),
            Err(e) => self.toast(Tone::Error, format!("Cannot open the link: {e}")),
        }
    }

    /// Open a conversation the user is in.
    pub(crate) fn open(&mut self, id: &str, jump: Option<String>) -> Update<Msg> {
        let label = self.channel(id).map_or(id, |c| &c.name).to_owned();
        self.open_labeled(id, &label, jump)
    }

    pub(crate) fn open_labeled(
        &mut self,
        id: &str,
        label: &str,
        jump: Option<String>,
    ) -> Update<Msg> {
        self.cursor = Some(id.to_owned());
        self.sidebar_reveal.set(true);
        if self.focus.pane() != crate::panes::PaneId::Messages {
            self.focus = Focus::Messages;
        }
        if let Some(feed) = self.feed.as_mut().filter(|f| f.key.channel == id) {
            let known = jump
                .as_ref()
                .is_none_or(|ts| feed.messages.iter().any(|m| m.ts == *ts));
            if known && !feed.detached {
                if let Some(ts) = jump {
                    feed.select(&ts);
                }
                return Update::redraw();
            }
        }
        if let Some(previous) = self.open_channel().filter(|open| *open != id) {
            let previous = previous.to_owned();
            self.trail.push(previous);
        }
        self.keep_draft(false);
        self.close_thread();
        let key = FeedKey {
            channel: id.to_owned(),
            root: None,
        };
        let mut feed = Feed::new(key.clone(), label.to_owned());
        if let Some(draft) = self.drafts.remove(&key) {
            feed.composer.field.set(&draft);
        }
        let known = self.reads.get(id).and_then(|r| r.last_read.clone());
        feed.divider = known;
        let slice = jump.map_or(Slice::Latest, Slice::At);
        self.feed = Some(feed);
        self.visited(id);
        Update::redraw()
            .with_command(tasks::history(&self.session, &key, slice, None))
            .with_command(tasks::reads(&self.session, id, "reads"))
    }

    /// Keep unsent text while its feed is closed.
    fn keep_draft(&mut self, thread: bool) {
        let feed = if thread { &self.thread } else { &self.feed };
        if let Some(feed) = feed
            && feed.composer.editing.is_none()
            && !feed.composer.field.is_empty()
        {
            let text = feed.composer.field.text();
            self.drafts.insert(feed.key.clone(), text);
        }
    }

    pub(crate) fn close_thread(&mut self) {
        self.keep_draft(true);
        self.thread = None;
        if matches!(self.focus, Focus::Thread | Focus::ThreadComposer) {
            self.focus = Focus::Messages;
        }
    }

    /// Open the thread of `root` in the open conversation.
    pub(crate) fn open_thread(&mut self, root: &str) -> Update<Msg> {
        let Some(feed) = &self.feed else {
            return Update::none();
        };
        let key = FeedKey {
            channel: feed.key.channel.clone(),
            root: Some(root.to_owned()),
        };
        let label = feed.label.clone();
        let parent = feed.messages.iter().find(|m| m.ts == root).cloned();
        self.focus = Focus::ThreadComposer;
        if self.thread.as_ref().is_some_and(|t| t.key == key) {
            return Update::redraw();
        }
        self.keep_draft(true);
        let mut thread = Feed::new(key.clone(), label);
        // Show the message at once, its replies when they arrive.
        thread.messages.extend(parent);
        if let Some(draft) = self.drafts.remove(&key) {
            thread.composer.field.set(&draft);
        }
        self.thread = Some(thread);
        Update::redraw().with_command(tasks::history(&self.session, &key, Slice::Latest, None))
    }

    /// Open the thread of the selected message.
    fn reply(&mut self) -> Update<Msg> {
        if self.focus.pane() == crate::panes::PaneId::Thread {
            self.focus = Focus::ThreadComposer;
            return Update::redraw();
        }
        let root = self
            .current()
            .map(|m| m.thread_ts.clone().unwrap_or_else(|| m.ts.clone()));
        root.map_or_else(Update::none, |root| self.open_thread(&root))
    }

    /// Send the composer's text, or save the edit.
    pub(crate) fn submit(&mut self) -> Update<Msg> {
        let Some(feed) = self.focused_feed() else {
            return Update::none();
        };
        feed.composer.completion = None;
        if feed.composer.field.text().trim().is_empty() {
            return Update::none();
        }
        let text = feed.composer.field.take();
        let key = feed.key.clone();
        let place = Place {
            id: Some(key.channel.clone()),
            user: None,
            label: feed.label.clone(),
        };
        let editing = feed.composer.editing.take();
        if editing.is_none() {
            feed.sending.push(text.clone());
            feed.changed();
        }
        let mut update = Update::redraw();
        if std::mem::take(&mut feed.detached) {
            // Leave the past: the message appears at the end.
            feed.loading = true;
            feed.messages.clear();
            feed.changed();
        }
        feed.show_newest();
        let thread_ts = key.root.clone();
        update =
            update.with_command(tasks::send(
                &self.session,
                &key,
                text,
                move |text| match editing {
                    Some(at) => Write::Edit { at, text },
                    None => Write::Send {
                        to: place,
                        text,
                        thread_ts,
                        broadcast: false,
                    },
                },
            ));
        update
    }

    fn edit(&self) -> Update<Msg> {
        let mine = self.current().filter(|m| {
            m.user.is_some() && m.user == self.me.as_ref().map(|me| me.user_id.clone())
        });
        mine.map_or_else(Update::none, |message| {
            let source = message.source.clone();
            Update::none().with_command(tasks::decode(&self.session, at(message), source))
        })
    }

    fn delete(&mut self) {
        let me = self.me.as_ref().map(|me| me.user_id.clone());
        let Some(message) = self.current() else {
            return;
        };
        if message.user != me {
            self.toast(Tone::Info, "You can only delete your own messages");
            return;
        }
        let write = Write::Delete { at: at(message) };
        self.modal = Some(Modal::Confirm(Confirm {
            write,
            reply: None,
            since: Instant::now(),
        }));
    }

    fn save_files(&mut self) -> Update<Msg> {
        let Some(message) = self.current().filter(|m| !m.files.is_empty()) else {
            self.toast(Tone::Info, "This message has no files");
            return Update::redraw();
        };
        let directory = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Downloads"))
            .filter(|dir| dir.is_dir())
            .or_else(|| std::env::current_dir().ok());
        let Some(directory) = directory else {
            return Update::none();
        };
        let save = tasks::save(&self.session, message, directory);
        self.toast(Tone::Info, "Saving…");
        Update::redraw().with_command(save)
    }

    /// Add or take back a reaction.
    pub(crate) fn react(&mut self, at: bslackin_engine::MessageAt, emoji: String) -> Update<Msg> {
        let has = [&self.feed, &self.thread]
            .into_iter()
            .flatten()
            .filter(|f| f.key.channel == at.channel)
            .flat_map(|f| &f.messages)
            .find(|m| m.ts == at.ts)
            .is_some_and(|m| m.reactions.iter().any(|r| r.mine && r.name == emoji));
        self.react_locally(&at, &emoji, !has);
        let write = Write::React {
            at,
            emoji,
            add: !has,
        };
        Update::redraw().with_command(tasks::write(&self.session, "react", write, None))
    }

    fn focus_composer(&mut self) {
        self.focus = match self.focus {
            Focus::Thread | Focus::ThreadComposer => Focus::ThreadComposer,
            _ if self.feed.is_some() => Focus::Composer,
            other => other,
        };
        if let Some(feed) = self.focused_feed() {
            feed.selected = None;
        }
    }

    /// Escape in a composer: stop editing, else browse the messages.
    fn leave_input(&mut self) {
        match self.focus {
            Focus::ThreadComposer => self.focus = Focus::Thread,
            _ => self.focus = Focus::Messages,
        }
        if let Some(feed) = self.focused_feed()
            && feed.composer.editing.take().is_some()
        {
            feed.composer.field.set("");
        }
    }

    fn escape(&mut self) {
        match self.focus {
            Focus::Thread => self.close_thread(),
            Focus::Messages => {
                let selected = self.feed.as_mut().and_then(|f| f.selected.take());
                if selected.is_none() {
                    if self.thread.is_some() {
                        self.close_thread();
                    } else {
                        self.focus = Focus::Sidebar;
                    }
                }
            }
            _ => {}
        }
    }

    fn toggle_favorite(&mut self) {
        let id = if self.focus == Focus::Sidebar {
            self.cursor.clone()
        } else {
            self.open_channel().map(str::to_owned)
        };
        let Some(id) = id else { return };
        let label = self
            .channel(&id)
            .map_or_else(String::new, |c| c.name.clone());
        let pinned = self.remembered().favorites.contains(&id);
        self.remember(|r| {
            r.favorites.retain(|f| *f != id);
            if !pinned {
                r.favorites.push(id);
            }
        });
        let said = if pinned { "Unpinned" } else { "Pinned" };
        self.toast(Tone::Success, format!("{said} {label}"));
        self.sidebar_reveal.set(true);
    }

    fn conversations(&self) -> Vec<String> {
        self.sidebar()
            .into_iter()
            .filter_map(|row| match row {
                SidebarRow::Conversation(id) => Some(id),
                SidebarRow::Heading(_) => None,
            })
            .collect()
    }

    pub(crate) fn step_sidebar(&mut self, by: isize) {
        let ids = self.conversations();
        let at = ids.iter().position(|id| Some(id) == self.cursor.as_ref());
        let to = at.map_or(0, |at| {
            at.saturating_add_signed(by)
                .min(ids.len().saturating_sub(1))
        });
        self.cursor = ids.get(to).cloned();
        self.sidebar_reveal.set(true);
    }

    fn next_unread(&mut self) -> Update<Msg> {
        let open = self.open_channel().map(str::to_owned);
        let next = self
            .conversations()
            .into_iter()
            .find(|id| self.unread(id) > 0 && Some(id) != open.as_ref());
        if let Some(id) = next {
            return self.open(&id, None);
        }
        self.toast(Tone::Success, "You are all caught up");
        Update::redraw()
    }

    fn step(&mut self, by: isize) -> Update<Msg> {
        if self.focus == Focus::Sidebar {
            self.step_sidebar(by);
            return Update::redraw();
        }
        if let Some(feed) = self.focused_feed() {
            feed.step(by);
        }
        self.load_older()
    }

    fn page(&mut self, up: isize) -> Update<Msg> {
        if self.focus == Focus::Sidebar {
            self.step_sidebar(-10 * up);
            return Update::redraw();
        }
        if self.focus == Focus::Assistant {
            self.scroll_assistant(10 * up);
            return Update::redraw();
        }
        if let Some(feed) = self.focused_feed() {
            let rows = isize::try_from(feed.extent.get().0).unwrap_or(10);
            feed.scroll_by(up * (rows - 2).max(1));
            feed.selected = None;
        }
        self.load_older()
    }

    pub(crate) const fn scroll_assistant(&mut self, rows: isize) {
        self.assistant.scroll = self.assistant.scroll.saturating_add_signed(rows);
    }

    fn jump_to_end(&mut self, bottom: bool) -> Update<Msg> {
        if self.focus == Focus::Sidebar {
            self.step_sidebar(if bottom { isize::MAX } else { isize::MIN });
            return Update::redraw();
        }
        let Some(feed) = self.focused_feed() else {
            return Update::none();
        };
        if !bottom {
            if let Some(first) = feed.messages.first().map(|m| m.ts.clone()) {
                feed.select(&first);
            }
            return self.load_older();
        }
        feed.show_newest();
        if std::mem::take(&mut feed.detached) {
            feed.loading = true;
            feed.messages.clear();
            feed.changed();
            let key = feed.key.clone();
            let load = tasks::history(&self.session, &key, Slice::Latest, None);
            return Update::redraw().with_command(load);
        }
        Update::redraw()
    }

    /// Fetch older messages when their place comes into view.
    pub(crate) fn load_older(&mut self) -> Update<Msg> {
        let Some(feed) = self.feed.as_mut() else {
            return Update::redraw();
        };
        let at_top = feed.selected.is_some()
            && feed.selected.as_ref() == feed.messages.first().map(|m| &m.ts)
            && feed.older.is_some()
            && !feed.loading_older;
        if !(at_top || feed.wants_older()) {
            return Update::redraw();
        }
        feed.loading_older = true;
        let (key, cursor) = (feed.key.clone(), feed.older.clone());
        let load = tasks::history(&self.session, &key, Slice::Older, cursor);
        Update::redraw().with_command(load)
    }

    fn step_completion(&mut self, by: isize) {
        if let Some(completion) = self
            .focused_feed()
            .and_then(|f| f.composer.completion.as_mut())
        {
            let count = isize::try_from(completion.items.len()).unwrap_or(1);
            let at = isize::try_from(completion.selected).unwrap_or(0);
            completion.selected = usize::try_from((at + by).rem_euclid(count)).unwrap_or(0);
        }
    }

    pub(crate) fn accept_completion(&mut self, choice: Option<usize>) {
        if let Some(feed) = self.focused_feed()
            && let Some(completion) = feed.composer.completion.take()
            && let Some(item) = completion.items.get(choice.unwrap_or(completion.selected))
        {
            feed.composer.field.complete(completion.bytes, &item.insert);
        }
    }

    // Pickers

    fn open_switcher(&mut self) {
        let recent = self.remembered().recent;
        let mut channels: Vec<_> = self.channels.iter().collect();
        channels.sort_by_key(|c| {
            let at = recent.iter().position(|id| *id == c.id);
            (self.unread(&c.id) == 0, at.unwrap_or(usize::MAX))
        });
        let person = |id: &str| self.people.iter().find(|p| p.id == id);
        let mut items: Vec<Item> = channels
            .iter()
            .map(|c| {
                let who = c.user.as_deref().and_then(person);
                let name = who.map(|p| p.real_name.as_ref().unwrap_or(&p.name));
                let mut detail = name.or(c.topic.as_ref()).cloned().unwrap_or_default();
                let unread = self.unread(&c.id);
                if unread > 0 {
                    detail = format!("{unread} new");
                }
                Item {
                    words: name.cloned().unwrap_or_default(),
                    ..item(&c.name, detail, Choice::Conversation(c.id.clone()))
                }
            })
            .collect();
        let known: Vec<&str> = channels.iter().filter_map(|c| c.user.as_deref()).collect();
        items.extend(
            self.people
                .iter()
                .filter(|p| !known.contains(&p.id.as_str()))
                .map(|p| {
                    let handle = format!("@{}", p.handle);
                    let name = p.real_name.as_ref().unwrap_or(&p.name);
                    Item {
                        words: name.clone(),
                        ..item(&handle, name, Choice::Person(handle.clone()))
                    }
                }),
        );
        self.modal = Some(Modal::Pick(Picker::new(Purpose::Switcher, items)));
    }

    fn open_palette(&mut self) {
        let items = Action::ALL
            .iter()
            .filter(|a| a.in_palette())
            .map(|a| Item {
                words: a.keywords().to_owned(),
                ..item(
                    a.label(),
                    self.keymap.key(*a).unwrap_or_default(),
                    Choice::Run(*a),
                )
            })
            .collect();
        self.modal = Some(Modal::Pick(Picker::new(Purpose::Palette, items)));
    }

    fn open_themes(&mut self) {
        let items = Theme::ALL
            .iter()
            .map(|t| {
                let current = if t.name == self.theme.name {
                    "current"
                } else {
                    ""
                };
                item(t.name, current, Choice::Theme(t.name))
            })
            .collect();
        let mut picker = Picker::new(Purpose::Themes, items);
        picker.selected = Theme::ALL
            .iter()
            .position(|t| t.name == self.theme.name)
            .unwrap_or(0);
        self.modal = Some(Modal::Pick(picker));
    }

    fn open_reactions(&mut self) {
        let Some(at) = self.current().map(at) else {
            return;
        };
        let emoji = |name: &str| {
            item(
                format!(":{name}:"),
                lines::emoji(name),
                Choice::Emoji(name.to_owned()),
            )
        };
        let mut items: Vec<Item> = USUAL.iter().map(|name| emoji(name)).collect();
        let sources = Sources {
            people: &[],
            channels: &[],
            emoji: &self.emoji,
        };
        items.extend(
            sources
                .find_emoji("")
                .iter()
                .map(|(_, s)| emoji(s.label.trim_matches(':')))
                .filter(|i| !USUAL.contains(&i.label.trim_matches(':'))),
        );
        self.modal = Some(Modal::Pick(Picker::new(Purpose::React(at), items)));
    }

    fn open_links(&mut self) {
        let found = self.current().map_or_default(links);
        match found.as_slice() {
            [] => self.toast(Tone::Info, "This message has no links"),
            [(_, url)] => {
                let url = url.clone();
                self.browse(&url);
            }
            _ => {
                let items = found
                    .into_iter()
                    .map(|(text, url)| item(text, url.clone(), Choice::Link(url)))
                    .collect();
                self.modal = Some(Modal::Pick(Picker::new(Purpose::Links, items)));
            }
        }
    }

    fn open_models(&mut self) {
        let items = self
            .assistant
            .models
            .iter()
            .map(|m| item(&m.label, &m.provider, Choice::Model(m.id())))
            .collect();
        self.modal = Some(Modal::Pick(Picker::new(Purpose::Models, items)));
    }

    pub(crate) fn open_chats(&mut self) {
        let items = self
            .assistant
            .chats
            .iter()
            .map(|c| {
                #[allow(clippy::cast_possible_truncation)] // seconds since 1970
                let time = chrono::DateTime::from_timestamp(c.updated as i64, 0);
                let when = time.map(|t| {
                    let t = t.with_timezone(&chrono::Local);
                    lines::day(&t, &chrono::Local::now())
                });
                let title = if c.title.is_empty() {
                    "Untitled"
                } else {
                    &c.title
                };
                item(
                    title,
                    when.unwrap_or_default(),
                    Choice::Chat(c.session_id.clone()),
                )
            })
            .collect();
        self.modal = Some(Modal::Pick(Picker::new(Purpose::Chats, items)));
    }

    // Modals

    /// The modal's text changed.
    pub(crate) fn modal_edited(&mut self) -> Update<Msg> {
        if let Some(Modal::Pick(picker)) = &mut self.modal {
            picker.filter();
        }
        self.preview_theme();
        Update::redraw()
    }

    /// Show the highlighted theme while choosing.
    fn preview_theme(&mut self) {
        if let Some(Modal::Pick(picker)) = &self.modal
            && picker.purpose == Purpose::Themes
            && let Some(Item {
                choice: Choice::Theme(name),
                ..
            }) = picker.current()
        {
            self.use_theme(Theme::by_name(name));
        }
    }

    const fn use_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.version += 1;
    }

    pub(crate) fn step_modal(&mut self, by: isize) {
        match &mut self.modal {
            Some(Modal::Pick(picker)) => picker.step(by),
            Some(Modal::Search {
                found: Some(Ok(found)),
                selected,
                ..
            }) => {
                let last = found.messages.len().saturating_sub(1);
                *selected = selected.saturating_add_signed(by).min(last);
            }
            Some(Modal::Help(top)) => *top = top.saturating_add_signed(by),
            _ => {}
        }
        self.preview_theme();
    }

    /// Close the modal without choosing.
    pub(crate) fn close_modal(&mut self) {
        if let Some(Modal::Pick(picker)) = &self.modal
            && picker.purpose == Purpose::Themes
        {
            let chosen = self.store.file.theme.as_ref();
            let chosen = chosen.or(self.config.ui.theme.as_ref()).cloned();
            self.use_theme(chosen.map_or_else(Theme::default, |name| Theme::by_name(&name)));
        }
        self.finish_modal();
    }

    /// Remove the modal, and show a proposal that waited for that.
    fn finish_modal(&mut self) {
        self.modal = None;
        if !self.proposals.is_empty() {
            let mut next = self.proposals.remove(0);
            next.since = Instant::now();
            self.modal = Some(Modal::Confirm(next));
        }
    }

    fn accept_modal(&mut self) -> Update<Msg> {
        match &mut self.modal {
            Some(Modal::Pick(picker)) => {
                let Some(choice) = picker.current().map(|i| i.choice.clone()) else {
                    return Update::none();
                };
                self.choose(choice)
            }
            Some(Modal::Search {
                query,
                searched,
                found,
                selected,
            }) => {
                let text = query.text().trim().to_owned();
                if text.is_empty() {
                    return Update::none();
                }
                // Enter searches, and on results of that search opens one.
                if searched.as_ref() != Some(&text) {
                    *searched = Some(text.clone());
                    *found = None;
                    return Update::redraw().with_command(tasks::search(&self.session, text));
                }
                let Some(Ok(results)) = found else {
                    return Update::none();
                };
                let Some(message) = results.messages.get(*selected) else {
                    return Update::none();
                };
                let to = crate::msg::Destination {
                    channel: message.channel.clone(),
                    label: message.channel_name.clone(),
                    root: message.thread_ts.clone().filter(|root| *root != message.ts),
                    ts: Some(message.ts.clone()),
                };
                self.finish_modal();
                let update = self.go_to(to);
                if self.thread.is_none() {
                    self.focus = Focus::Messages;
                }
                update
            }
            Some(Modal::Ask(ask, field)) => {
                let (ask, text) = (ask.clone(), field.text().trim().to_owned());
                self.asked(ask, text)
            }
            _ => Update::none(),
        }
    }

    /// Choose a row by clicking.
    pub(crate) fn choose_row(&mut self, row: usize) -> Update<Msg> {
        match &mut self.modal {
            Some(Modal::Pick(picker)) => picker.selected = row,
            Some(Modal::Search { selected, .. }) => *selected = row,
            None => {
                self.accept_completion(Some(row));
                return Update::redraw();
            }
            _ => return Update::none(),
        }
        self.accept_modal()
    }

    fn asked(&mut self, ask: Ask, text: String) -> Update<Msg> {
        if text.is_empty() && ask != Ask::Status {
            return Update::none();
        }
        self.finish_modal();
        match ask {
            Ask::Message(handle) => {
                Update::redraw().with_command(tasks::message_person(&self.session, handle, text))
            }
            Ask::Upload => {
                // Dragging a file into a terminal types its path, quoted.
                let path = text.trim_matches(['\'', '"']).replace("\\ ", " ");
                let path = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
                    (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
                    _ => PathBuf::from(path),
                };
                let Some(feed) = self.focused_feed() else {
                    return Update::none();
                };
                let (key, label) = (feed.key.clone(), feed.label.clone());
                self.toast(Tone::Info, "Uploading…");
                Update::redraw().with_command(tasks::upload(&self.session, &key, label, path))
            }
            Ask::Status => {
                let (emoji, text) = match text.strip_prefix(':').and_then(|t| t.split_once(':')) {
                    Some((emoji, rest)) => (emoji.to_owned(), rest.trim().to_owned()),
                    None => (String::new(), text),
                };
                let write = Write::Status {
                    text,
                    emoji,
                    expires: 0,
                };
                let write = tasks::write(&self.session, "set your status", write, None);
                Update::redraw().with_command(write)
            }
        }
    }

    fn choose(&mut self, choice: Choice) -> Update<Msg> {
        let purpose = match self.modal.take() {
            Some(Modal::Pick(picker)) => Some(picker.purpose),
            _ => None,
        };
        self.finish_modal();
        match choice {
            Choice::Conversation(id) => {
                let update = self.open(&id, None);
                self.focus = Focus::Composer;
                return update;
            }
            Choice::Person(handle) => {
                self.modal = Some(Modal::Ask(Ask::Message(handle), Field::default()));
            }
            Choice::Run(action) => return self.run(action),
            Choice::Theme(name) => {
                self.use_theme(Theme::by_name(name));
                self.store.change(|file| file.theme = Some(name.to_owned()));
            }
            Choice::Emoji(emoji) => {
                if let Some(Purpose::React(at)) = purpose {
                    return self.react(at, emoji);
                }
            }
            Choice::Link(url) => self.browse(&url),
            Choice::Model(model) => self.store.change(|file| file.model = Some(model)),
            Choice::Chat(id) => {
                self.assistant.scroll = 0;
                return self.request(Request::Open(id));
            }
        }
        Update::redraw()
    }

    fn delete_chat(&mut self) -> Update<Msg> {
        let Some(Modal::Pick(picker)) = &self.modal else {
            return Update::none();
        };
        let Some(Choice::Chat(id)) = picker.current().map(|i| i.choice.clone()) else {
            return Update::none();
        };
        self.assistant.chats.retain(|c| c.session_id != id);
        if self
            .assistant
            .transcript
            .as_ref()
            .is_some_and(|t| t.session_id == id)
        {
            self.assistant.transcript = None;
        }
        self.open_chats();
        self.request(Request::Delete(id))
    }

    /// Answer the confirmation.
    pub(crate) fn answer(&mut self, yes: bool) -> Update<Msg> {
        let Some(Modal::Confirm(confirm)) = &self.modal else {
            return Update::none();
        };
        if confirm.reply.is_some() && confirm.since.elapsed() < GUARD {
            return Update::none();
        }
        let Some(Modal::Confirm(confirm)) = self.modal.take() else {
            return Update::none();
        };
        self.finish_modal();
        if yes {
            let write = tasks::confirmed(&self.session, confirm.write, confirm.reply);
            return Update::redraw().with_command(write);
        }
        if let Some(reply) = confirm.reply {
            let _ = reply.send(Err("the user declined".to_owned()));
        }
        Update::redraw()
    }

    // The assistant

    fn toggle_assistant(&mut self) -> Update<Msg> {
        if self.assistant.open && self.focus == Focus::Assistant {
            self.assistant.open = false;
            self.focus = Focus::Messages;
            return Update::redraw();
        }
        self.show_assistant()
    }

    fn show_assistant(&mut self) -> Update<Msg> {
        self.assistant.open = true;
        self.focus = Focus::Assistant;
        self.start_assistant()
    }
}
