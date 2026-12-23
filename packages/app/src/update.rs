//! Events and messages.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bmux_keyboard::KeyStroke;
use bmux_tui::event::{Event, FocusEvent};
use bmux_tui_components::text_input::TextInputOutcome;
use bmux_tui_runtime::{Command, Update};
use bslackin_assistant_models::{AssistantEvent, HostQuery, HostRequest, TurnContext};
use bslackin_engine::{
    LiveEvent, LiveSource, LiveUpdate, MessageAt, MessageView, ReactionView, ReadState, Write, text,
};
use bslackin_theme::Tone;
use serde_json::json;

use crate::assistant::{Request, Status};
use crate::complete::Sources;
use crate::feed::Feed;
use crate::images::Picture;
use crate::keymap::Resolved;
use crate::modal::{Confirm, Modal, Purpose};
use crate::msg::{Destination, Directory, FeedKey, Msg, Slice, at};
use crate::state::{App, Focus, Live};
use crate::tasks;

/// How long a notice stays.
const TOAST: Duration = Duration::from_secs(6);
/// Ticks between: checking one conversation for unread messages, asking for
/// new messages without live events, asking whether someone is active.
const CHECK_EVERY: u64 = 24;
const POLL_EVERY: u64 = 40;
const PRESENCE_EVERY: u64 = 80;
/// People whose presence is followed.
const PRESENT: usize = 20;
/// Pictures fetched at a time.
const PICTURES: usize = 16;
/// Messages the assistant is shown.
const CONTEXT_MESSAGES: usize = 40;

impl App {
    /// Handle a terminal event.
    pub fn on_event(&mut self, event: &Event) -> Update<Msg> {
        match event {
            Event::Key(stroke) => self.on_key(*stroke),
            Event::Paste(text) => self.on_paste(text),
            Event::Mouse(mouse) => self.on_mouse(mouse),
            Event::Resize(_) => Update::redraw(),
            Event::Focus(FocusEvent::Lost) => {
                self.attentive = false;
                Update::none()
            }
            Event::Focus(FocusEvent::Gained) => {
                self.attentive = true;
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    fn on_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        let scopes = self.scopes();
        match self.keymap.feed(&scopes, stroke) {
            Resolved::Action(action) => self.run(action),
            Resolved::Pending => Update::redraw(),
            Resolved::Unbound => self.type_key(stroke),
        }
    }

    /// A key no action wants goes to the text box.
    fn type_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        if let Some(modal) = &mut self.modal {
            if let Some(field) = modal.field() {
                let _ = field.key(stroke);
                return self.modal_edited();
            }
            return Update::none();
        }
        match self.focus {
            Focus::Composer | Focus::ThreadComposer => {
                let Some(feed) = self.focused_feed() else {
                    return Update::none();
                };
                let was_empty = feed.composer.field.is_empty();
                match feed.composer.field.key(stroke) {
                    TextInputOutcome::Submitted => self.submit(),
                    TextInputOutcome::Edited => {
                        self.suggest();
                        Update::redraw()
                    }
                    // Up in an empty composer edits the last message.
                    TextInputOutcome::EdgeUp if was_empty => self.edit_last(),
                    TextInputOutcome::Ignored => Update::none(),
                    _ => Update::redraw(),
                }
            }
            Focus::Assistant => match self.assistant.field.key(stroke) {
                TextInputOutcome::Submitted => self.ask_assistant(),
                TextInputOutcome::Ignored => Update::none(),
                _ => Update::redraw(),
            },
            _ => Update::none(),
        }
    }

    fn on_paste(&mut self, text: &str) -> Update<Msg> {
        if let Some(modal) = &mut self.modal {
            if let Some(field) = modal.field() {
                field.paste(text);
                return self.modal_edited();
            }
            return Update::none();
        }
        if self.focus == Focus::Assistant {
            self.assistant.field.paste(text);
            return Update::redraw();
        }
        let link = text.trim();
        if !self.focus.typing() && link.starts_with("https://") && link.contains(".slack.com/") {
            // A pasted Slack link opens.
            return Update::redraw().with_command(tasks::go(&self.session, link.to_owned()));
        }
        if self.feed.is_none() {
            return Update::none();
        }
        self.focus = match self.focus {
            Focus::Thread | Focus::ThreadComposer => Focus::ThreadComposer,
            _ => Focus::Composer,
        };
        if let Some(feed) = self.focused_feed() {
            feed.composer.field.paste(text);
            feed.composer.completion = None;
        }
        Update::redraw()
    }

    /// Suggest names and emoji for the word before the cursor.
    pub(crate) fn suggest(&mut self) {
        let sources = Sources {
            people: &self.people,
            channels: &self.channels,
            emoji: &self.emoji,
        };
        let feed = match self.focus {
            Focus::ThreadComposer => self.thread.as_mut(),
            _ => self.feed.as_mut(),
        };
        if let Some(feed) = feed {
            let before = feed.composer.field.before_cursor();
            feed.composer.completion = sources.complete(&before);
        }
    }

    /// Handle a message.
    #[allow(clippy::too_many_lines)] // one arm per message
    pub fn on_message(&mut self, msg: Msg) -> Update<Msg> {
        match msg {
            Msg::Start => Update::redraw()
                .with_command(tasks::directory(&self.session))
                .with_command(tasks::emoji(&self.session))
                .with_subscription(tasks::listen(&self.session)),
            Msg::Tick => self.on_tick(),
            // The program ends on these before they get here.
            Msg::InputError(_) => Update::exit(),
            Msg::Directory(loaded) => self.on_directory(*loaded),
            Msg::Emoji(names) => {
                self.emoji = names;
                Update::none()
            }
            Msg::History { key, slice, reply } => self.on_history(&key, &slice, reply),
            Msg::Reads(channel, state) => {
                match state {
                    Ok(state) => self.on_reads(channel, state),
                    Err(e) => log::info!("cannot tell what is unread: {e}"),
                }
                Update::redraw()
            }
            Msg::Presence(user, active) => {
                let changed = self.presence.insert(user, active) != Some(active);
                if changed {
                    Update::redraw()
                } else {
                    Update::none()
                }
            }
            Msg::Live(update) => self.on_live(*update),
            Msg::LiveEnded(why) => {
                log::info!("no live events: {why}");
                self.live = Live::Polling;
                if self.session.is_live() {
                    self.toast(Tone::Warning, format!("No live updates: {why}"));
                } else if !self.store.file.live_hint {
                    self.store.change(|file| file.live_hint = true);
                    self.toast(
                        Tone::Info,
                        "Checking for messages every few seconds. For live updates, run \
                         `bslackin login --app-token`",
                    );
                }
                Update::redraw()
            }
            Msg::Picture(url, picture) => {
                self.images.set(&url, picture);
                self.version += 1;
                Update::redraw()
            }
            Msg::Wrote { what, sent, result } => {
                self.on_wrote(what, sent.as_ref(), result.map(drop))
            }
            Msg::Found(query, result) => {
                if let Some(Modal::Search {
                    searched,
                    found,
                    selected,
                    ..
                }) = &mut self.modal
                    && searched.as_ref() == Some(&query)
                {
                    *found = Some(result);
                    *selected = 0;
                }
                Update::redraw()
            }
            Msg::Go(Ok(to)) => self.go_to(to),
            Msg::Go(Err(e)) | Msg::Toast(Tone::Error, e) => {
                self.toast(Tone::Error, e);
                Update::redraw()
            }
            Msg::Draft(to, text) => {
                let update = self.go_to(to);
                self.draft(&text);
                update
            }
            Msg::Editing(at, text) => {
                if let Some(feed) = self.focused_feed()
                    && feed.key.channel == at.channel
                {
                    feed.composer.field.set(&text);
                    feed.composer.editing = Some(at);
                    self.focus = match self.focus {
                        Focus::Thread | Focus::ThreadComposer => Focus::ThreadComposer,
                        _ => Focus::Composer,
                    };
                }
                Update::redraw()
            }
            Msg::Clipboard(text, said) => {
                self.copy(&text, said);
                Update::redraw()
            }
            Msg::Toast(tone, text) => {
                self.toast(tone, text);
                Update::redraw()
            }
            Msg::Assistant(event) => self.on_assistant(event),
            Msg::AssistantAttached(result) => self.on_attached(result),
            Msg::AssistantOpened(reply, found, draft) => {
                let update = match found {
                    Ok(to) => {
                        let _ = reply.send(Ok(json!({ "shown": to.label })));
                        self.go_to(to)
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        Update::none()
                    }
                };
                if let Some(text) = draft {
                    self.draft(&text);
                }
                update
            }
        }
    }

    fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        let before = self.toasts.len();
        self.toasts.retain(|t| t.since.elapsed() < TOAST);
        let waiting = |feed: &Option<Feed>| {
            feed.as_ref()
                .is_some_and(|f| f.loading || f.loading_older || !f.sending.is_empty())
        };
        let animated = waiting(&self.feed)
            || waiting(&self.thread)
            || self.connecting()
            || (self.assistant.open
                && (self.assistant.busy() || self.assistant.status == Status::Connecting));
        let mut update = if animated || before != self.toasts.len() {
            Update::redraw()
        } else {
            Update::none()
        };
        if self.tick.is_multiple_of(8) {
            update = update.merge(self.mark_seen());
        }
        if self.tick.is_multiple_of(CHECK_EVERY)
            && let Some(channel) = self.next_check()
        {
            update = update.with_command(tasks::reads(&self.session, &channel, "check"));
        }
        if self.tick.is_multiple_of(POLL_EVERY) && self.live == Live::Polling && self.attentive {
            update = update.merge(self.reload());
        }
        if self.tick.is_multiple_of(PRESENCE_EVERY)
            && self.attentive
            && let Some(user) = self.next_presence()
        {
            update = update.with_command(tasks::presence(&self.session, &user));
        }
        update
    }

    /// Whether the names are still to come.
    const fn connecting(&self) -> bool {
        self.channels.is_empty() && self.trouble.is_none()
    }

    /// The next conversation to check for unread messages. Without live
    /// events the round starts over when it is done.
    fn next_check(&mut self) -> Option<String> {
        if self.to_check.is_empty() && self.live == Live::Polling {
            self.queue_checks();
        }
        self.to_check.pop()
    }

    /// Check every conversation, the likeliest to matter first.
    fn queue_checks(&mut self) {
        let remembered = self.remembered();
        let mut queue: Vec<(u8, usize, String)> = self
            .channels
            .iter()
            .map(|c| {
                let recent = remembered.recent.iter().position(|id| *id == c.id);
                let importance = if remembered.favorites.contains(&c.id) || recent.is_some() {
                    0
                } else if matches!(c.kind, "im" | "mpim") {
                    1
                } else {
                    2
                };
                (importance, recent.unwrap_or(usize::MAX), c.id.clone())
            })
            .collect();
        // Taken from the end.
        queue.sort_by(|a, b| b.cmp(a));
        self.to_check = queue.into_iter().map(|(_, _, id)| id).collect();
    }

    fn next_presence(&self) -> Option<String> {
        let people: Vec<&str> = self
            .sidebar()
            .iter()
            .filter_map(|row| match row {
                crate::state::SidebarRow::Conversation(id) => self.channel(id)?.user.as_deref(),
                crate::state::SidebarRow::Heading(_) => None,
            })
            .take(PRESENT)
            .collect();
        let unknown = people.iter().find(|p| !self.presence.contains_key(**p));
        let turn = usize::try_from(self.tick / PRESENCE_EVERY).unwrap_or(0);
        unknown
            .or_else(|| people.get(turn % people.len().max(1)))
            .map(|p| (*p).to_owned())
    }

    fn on_directory(&mut self, loaded: Result<Directory, String>) -> Update<Msg> {
        let directory = match loaded {
            Ok(directory) => directory,
            Err(e) => {
                self.trouble = Some(e);
                return Update::redraw();
            }
        };
        self.trouble = None;
        self.me = Some(directory.me);
        self.channels = directory.channels;
        self.people = directory.people;
        self.queue_checks();
        if self.feed.is_some() {
            return Update::redraw();
        }
        // Pick up where the user left off.
        let recent = self.remembered().recent;
        let last = recent.into_iter().find(|id| self.channel(id).is_some());
        let Some(id) = last else {
            self.step_sidebar(1);
            return Update::redraw();
        };
        let update = self.open(&id, None);
        self.focus = Focus::Messages;
        update
    }

    fn feed_mut(&mut self, key: &FeedKey) -> Option<&mut Feed> {
        [&mut self.feed, &mut self.thread]
            .into_iter()
            .flatten()
            .find(|feed| feed.key == *key)
    }

    fn on_history(
        &mut self,
        key: &FeedKey,
        slice: &Slice,
        reply: Result<bslackin_engine::HistoryView, String>,
    ) -> Update<Msg> {
        let watched = self.attentive;
        let Some(feed) = self.feed_mut(key) else {
            return Update::none();
        };
        match reply {
            Ok(history) => feed.receive(slice, history, watched),
            Err(e) => {
                feed.loading_older = false;
                // Once there is something to show, keep showing it.
                if std::mem::take(&mut feed.loading) {
                    feed.error = Some(e);
                } else {
                    log::info!("cannot load messages: {e}");
                }
            }
        }
        self.fetch_pictures(key)
    }

    /// Fetch thumbnails of a feed's newest messages that are missing.
    fn fetch_pictures(&mut self, key: &FeedKey) -> Update<Msg> {
        let mut update = Update::redraw();
        if !self.config.ui.images {
            return update;
        }
        let Some(feed) = self.feed_mut(key) else {
            return update;
        };
        let wanted: Vec<String> = feed
            .messages
            .iter()
            .rev()
            .flat_map(|m| m.files.iter().filter_map(|f| f.thumbnail.clone()))
            .collect();
        let mut room = PICTURES;
        for url in wanted {
            if room > 0 && self.images.get(&url).is_none() {
                room -= 1;
                self.images.set(&url, Picture::Loading);
                update = update.with_command(tasks::picture(&self.session, &url));
            }
        }
        update
    }

    fn on_reads(&mut self, channel: String, state: ReadState) {
        if let Some(feed) = &mut self.feed
            && feed.key.channel == channel
            && feed.divider.is_none()
        {
            feed.divider.clone_from(&state.last_read);
            feed.changed();
        }
        self.reads.insert(channel, state);
    }

    /// Load the open conversation's newest messages again.
    pub(crate) fn reload(&self) -> Update<Msg> {
        let mut update = Update::none();
        for feed in [&self.feed, &self.thread].into_iter().flatten() {
            if !feed.loading && !feed.detached {
                let load = tasks::history(&self.session, &feed.key, Slice::Latest, None);
                update = update.with_command(load);
            }
        }
        update
    }

    /// Mark the open conversation as read once its end is on screen.
    fn mark_seen(&mut self) -> Update<Msg> {
        let watched = self.attentive
            && self.config.ui.mark_read
            && self.modal.is_none()
            && self.feed.as_ref().is_some_and(|f| f.scroll.get() == 0);
        if watched {
            self.mark_read()
        } else {
            Update::none()
        }
    }

    /// Mark the open conversation as read, if it is not.
    pub(crate) fn mark_read(&mut self) -> Update<Msg> {
        let Some(feed) = self.feed.as_ref().filter(|f| !f.loading && !f.detached) else {
            return Update::none();
        };
        let Some(newest) = feed.messages.last() else {
            return Update::none();
        };
        // Until it is known what was read, marking would lose the "New" line.
        let Some(state) = self.reads.get_mut(&feed.key.channel) else {
            return Update::none();
        };
        if state.unread == 0 && state.last_read.as_deref() >= Some(newest.ts.as_str()) {
            return Update::none();
        }
        *state = ReadState {
            last_read: Some(newest.ts.clone()),
            ..ReadState::default()
        };
        let write = Write::MarkRead { at: at(newest) };
        Update::redraw().with_command(tasks::write(&self.session, "mark read", write, None))
    }

    fn on_wrote(
        &mut self,
        what: &'static str,
        sent: Option<&(FeedKey, String)>,
        result: Result<(), String>,
    ) -> Update<Msg> {
        if what == "mark read" {
            if let Err(e) = result {
                log::warn!("cannot mark as read: {e}");
            }
            return Update::none();
        }
        if let Some((key, text)) = sent
            && let Some(feed) = self.feed_mut(key)
        {
            if let Some(at) = feed.sending.iter().position(|s| s == text) {
                feed.sending.remove(at);
                feed.changed();
            }
            if result.is_err() && feed.composer.field.is_empty() {
                feed.composer.field.set(text);
            }
        }
        match result {
            Ok(()) => {
                if matches!(what, "upload" | "set your status") {
                    let done = if what == "upload" {
                        "Uploaded"
                    } else {
                        "Status set"
                    };
                    self.toast(Tone::Success, done);
                }
            }
            Err(e) => self.toast(Tone::Error, format!("Cannot {what}: {e}")),
        }
        self.reload().merge(Update::redraw())
    }

    fn on_live(&mut self, update: LiveUpdate) -> Update<Msg> {
        match update {
            LiveUpdate::Connected(source) => {
                let missed = self.live == Live::Lost;
                self.live = Live::On(source);
                if missed {
                    // Whatever happened in between was not delivered.
                    self.queue_checks();
                    return self.reload().merge(Update::redraw());
                }
                Update::redraw()
            }
            LiveUpdate::Disconnected(why) => {
                log::info!("live connection lost: {why}");
                self.live = Live::Lost;
                Update::redraw()
            }
            LiveUpdate::Event(event) => self.on_live_event(*event),
        }
    }

    fn on_live_event(&mut self, event: LiveEvent) -> Update<Msg> {
        let Some(channel) = event.channel else {
            return Update::none();
        };
        let payload = event.payload.unwrap_or_default();
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        match (event.event.as_str(), event.message) {
            ("message", Some(message)) => return self.on_new_message(&channel, &message),
            ("message_changed", Some(message)) => {
                for feed in [&mut self.feed, &mut self.thread].into_iter().flatten() {
                    if feed.key.channel == channel
                        && feed.messages.iter().any(|m| m.ts == message.ts)
                    {
                        feed.arrive(message.clone(), true);
                    }
                }
            }
            ("message_deleted", _) => {
                let ts = text(&payload["deleted_ts"]);
                for feed in [&mut self.feed, &mut self.thread].into_iter().flatten() {
                    if feed.key.channel == channel {
                        feed.remove(&ts);
                    }
                }
            }
            (kind @ ("reaction_added" | "reaction_removed"), _) => {
                let mine = self
                    .me
                    .as_ref()
                    .is_some_and(|me| payload["user"] == me.user_id.as_str());
                let ts = text(&payload["item"]["ts"]);
                let name = text(&payload["reaction"]);
                for feed in [&mut self.feed, &mut self.thread].into_iter().flatten() {
                    if feed.key.channel == channel
                        && let Some(message) = feed.message_mut(&ts)
                    {
                        react(message, &name, kind == "reaction_added", mine);
                    }
                }
            }
            _ => return Update::none(),
        }
        Update::redraw()
    }

    fn on_new_message(&mut self, channel: &str, message: &MessageView) -> Update<Msg> {
        let me = self.me.as_ref().map_or("", |me| me.user_id.as_str());
        let mine = message.user.as_deref() == Some(me);
        let mentioned = text::mentions(&message.source, me);
        let reply = message.thread_ts.clone().filter(|root| *root != message.ts);
        let in_channel = reply.is_none() || message.subtype.as_deref() == Some("thread_broadcast");
        let direct = self
            .channel(channel)
            .is_some_and(|c| matches!(c.kind, "im" | "mpim"));
        let open = self.open_channel() == Some(channel);
        let mut key = FeedKey {
            channel: channel.to_owned(),
            root: None,
        };
        let watched = self.attentive;
        if let Some(feed) = self.feed.as_mut().filter(|f| f.key == key) {
            if in_channel {
                feed.arrive(message.clone(), watched);
            } else if let Some(root) = &reply
                && let Some(parent) = feed.message_mut(root)
            {
                *parent.reply_count.get_or_insert(0) += 1;
            }
        }
        let mut in_thread = false;
        if let Some(root) = &reply {
            let root = Some(root.clone());
            if let Some(thread) = self
                .thread
                .as_mut()
                .filter(|t| t.key.channel == channel && t.key.root == root)
            {
                thread.arrive(message.clone(), watched);
                in_thread = true;
            }
        }
        if !mine && in_channel {
            let state = self.reads.entry(channel.to_owned()).or_default();
            state.unread += 1;
            state.mentions += usize::from(mentioned);
        }
        let seen = watched && ((open && in_channel) || in_thread);
        if !mine && !seen && (direct || mentioned) {
            let place = if direct {
                String::new()
            } else {
                format!(" in {}", message.channel_name)
            };
            let text = message.text.replace('\n', " ");
            self.toast(Tone::Info, format!("{}{place}: {text}", message.user_name));
        }
        let mut update = Update::redraw();
        if self.channel(channel).is_none() {
            // Somewhere new, such as a first direct message.
            update = update.with_command(tasks::directory(&self.session));
        }
        if in_thread && !open {
            key.root = reply;
        }
        update.merge(self.fetch_pictures(&key))
    }

    /// Start the assistant when it is first shown.
    pub(crate) fn start_assistant(&mut self) -> Update<Msg> {
        if self.assistant.status != Status::Idle {
            return Update::redraw();
        }
        self.assistant.status = Status::Connecting;
        let session = Arc::clone(&self.session);
        let config = self.config.assistant.clone();
        let hub = Arc::clone(&self.hub);
        Update::redraw().with_command(Command::concurrent(tasks::on_tokio(async move {
            Msg::AssistantAttached(match crate::assistant::attach(session, config).await {
                Ok((backend, mut events)) => {
                    tokio::spawn(async move {
                        while let Some(event) = events.recv().await {
                            let Some(handle) = hub.get() else { continue };
                            if handle.try_send(Msg::Assistant(event)).is_err() {
                                break;
                            }
                        }
                    });
                    Ok(backend)
                }
                Err(e) => Err(e),
            })
        })))
    }

    fn on_attached(&mut self, result: Result<crate::assistant::Backend, String>) -> Update<Msg> {
        match result {
            Ok(backend) => {
                self.assistant.backend = Some(backend);
                if self.assistant.status == Status::Connecting {
                    self.assistant.status = Status::Ready(String::new());
                }
                if let Some(text) = self.assistant.waiting.take() {
                    return self.submit_to_assistant(text);
                }
            }
            Err(e) => {
                self.assistant.status = Status::Unavailable(e);
                if let Some(text) = self.assistant.waiting.take() {
                    self.assistant.field.set(&text);
                }
            }
        }
        Update::redraw()
    }

    fn on_assistant(&mut self, event: AssistantEvent) -> Update<Msg> {
        match event {
            AssistantEvent::Ready { runtime, models } => {
                self.assistant.status = Status::Ready(runtime);
                self.assistant.models = models;
            }
            AssistantEvent::Unavailable(why) => {
                self.assistant.status = Status::Unavailable(why);
                self.assistant.backend = None;
            }
            AssistantEvent::Transcript(transcript) => {
                self.assistant.transcript = Some(transcript);
            }
            AssistantEvent::Conversations(chats) => {
                self.assistant.chats = chats;
                if let Some(Modal::Pick(picker)) = &self.modal
                    && picker.purpose == Purpose::Chats
                {
                    self.open_chats();
                }
            }
            AssistantEvent::Host(request) => return self.on_host(request),
            AssistantEvent::ClaimLost(_) => {
                self.assistant.transcript = None;
                self.toast(Tone::Warning, "Another program took over this chat");
            }
            AssistantEvent::Error(e) => self.toast(Tone::Error, e),
        }
        Update::redraw()
    }

    /// The assistant asks the app for something.
    fn on_host(&mut self, HostRequest { query, reply }: HostRequest) -> Update<Msg> {
        match query {
            HostQuery::Screen => {
                let _ = reply.send(Ok(self.screen()));
                Update::none()
            }
            HostQuery::Open(target) => {
                Update::none().with_command(tasks::assistant_go(&self.session, target, reply, None))
            }
            HostQuery::Draft {
                target: Some(target),
                text,
            } => Update::none().with_command(tasks::assistant_go(
                &self.session,
                target,
                reply,
                Some(text),
            )),
            HostQuery::Draft { target: None, text } => {
                let _ = reply.send(if self.draft(&text) {
                    Ok(json!({ "drafted": true }))
                } else {
                    Err("no conversation is open: name one".to_owned())
                });
                Update::redraw()
            }
            HostQuery::Act(write) => {
                let confirm = Confirm {
                    write: *write,
                    reply: Some(reply),
                    since: Instant::now(),
                };
                if self.modal.is_some() {
                    self.proposals.push(confirm);
                    self.toast(Tone::Info, "The assistant is waiting for your OK");
                } else {
                    self.modal = Some(Modal::Confirm(confirm));
                }
                Update::redraw()
            }
        }
    }

    /// Put text in the composer the user is nearest to.
    fn draft(&mut self, text: &str) -> bool {
        let threaded = self.thread.is_some();
        let feed = self.thread.as_mut().or(self.feed.as_mut());
        let Some(feed) = feed else { return false };
        feed.composer.editing = None;
        feed.composer.field.set(text);
        self.focus = if threaded {
            Focus::ThreadComposer
        } else {
            Focus::Composer
        };
        true
    }

    /// Go somewhere looked up.
    pub(crate) fn go_to(&mut self, to: Destination) -> Update<Msg> {
        let mut update = Update::redraw();
        if self.channel(&to.channel).is_none() {
            update = update.with_command(tasks::directory(&self.session));
        }
        let Destination {
            channel,
            label,
            root,
            ts,
        } = to;
        let jump = if root.is_some() { None } else { ts.clone() };
        update = update.merge(self.open_labeled(&channel, &label, jump));
        if let Some(root) = root {
            update = update.merge(self.open_thread(&root));
            if let (Some(thread), Some(ts)) = (&mut self.thread, ts) {
                thread.select(&ts);
            }
        }
        update
    }

    /// What is on screen, for the assistant.
    fn screen(&self) -> serde_json::Value {
        let describe = |feed: &Feed| {
            json!({
                "conversation": feed.label,
                "conversation_id": feed.key.channel,
                "thread": feed.key.root.as_ref().map(|ts| format!("{}:{ts}", feed.key.channel)),
                "selected_message": feed.selected.as_ref()
                    .map(|ts| format!("{}:{ts}", feed.key.channel)),
                "draft": Some(feed.composer.field.text()).filter(|t| !t.is_empty()),
            })
        };
        json!({
            "user": self.me.as_ref().map(|me| format!("@{}", me.user)),
            "workspace": self.me.as_ref().map(|me| &me.team),
            "open": self.feed.as_ref().map(describe),
            "open_thread": self.thread.as_ref().map(describe),
            "local_time": chrono::Local::now().to_rfc3339(),
        })
    }

    /// What goes with a message to the assistant.
    fn turn_context(&self) -> TurnContext {
        let feed = self.thread.as_ref().or(self.feed.as_ref());
        let focus = feed.map(|feed| {
            let skip = feed.messages.len().saturating_sub(CONTEXT_MESSAGES);
            let lines: Vec<String> = feed.messages[skip..]
                .iter()
                .map(|m| format!("[{} {}] {}: {}", m.r#ref, m.time, m.user_name, m.text))
                .collect();
            lines.join("\n")
        });
        TurnContext {
            screen: self.screen().to_string(),
            focus,
        }
    }

    /// Send what was typed to the assistant.
    fn ask_assistant(&mut self) -> Update<Msg> {
        let text = self.assistant.field.text();
        if text.trim().is_empty() {
            return Update::none();
        }
        if let Status::Unavailable(why) = &self.assistant.status {
            let why = why.clone();
            self.toast(Tone::Warning, why);
            return Update::redraw();
        }
        self.assistant.field.set("");
        self.assistant.scroll = 0;
        if self.assistant.backend.is_none() {
            self.assistant.waiting = Some(text);
            return Update::redraw();
        }
        self.submit_to_assistant(text)
    }

    fn submit_to_assistant(&mut self, text: String) -> Update<Msg> {
        let context = self.turn_context();
        self.request(Request::Submit {
            text,
            context,
            model: self.store.file.model.clone(),
        })
    }

    /// Ask something of Bcode.
    pub(crate) fn request(&mut self, request: Request) -> Update<Msg> {
        let Some(backend) = self.assistant.backend.clone() else {
            let text = match &self.assistant.status {
                Status::Unavailable(why) => why.clone(),
                _ => "The assistant is not ready yet".to_owned(),
            };
            self.toast(Tone::Warning, text);
            return Update::redraw();
        };
        let models = self.assistant.models.clone();
        let work = tasks::on_tokio(crate::assistant::ask(backend, models, request));
        Update::redraw().with_command(Command::concurrent(async move {
            match work.await? {
                Ok(()) => None,
                Err(e) => Some(Msg::Assistant(AssistantEvent::Error(e))),
            }
        }))
    }

    /// Edit the user's last message here.
    fn edit_last(&mut self) -> Update<Msg> {
        let me = self.me.as_ref().map(|me| me.user_id.clone());
        let Some(feed) = self.focused_feed() else {
            return Update::none();
        };
        let last = feed.messages.iter().rev().find(|m| m.user == me);
        let last: Option<(MessageAt, String)> = last.map(|m| (at(m), m.source.clone()));
        last.map_or_else(Update::none, |(at, source)| {
            Update::none().with_command(tasks::decode(&self.session, at, source))
        })
    }
}

/// Count a reaction coming or going.
fn react(message: &mut MessageView, name: &str, added: bool, mine: bool) {
    let known = message.reactions.iter().position(|r| r.name == name);
    match (known, added) {
        (Some(at), true) => {
            let reaction = &mut message.reactions[at];
            // Our own was counted when it was made.
            if !(mine && reaction.mine) {
                reaction.count += 1;
                reaction.mine |= mine;
            }
        }
        (None, true) => message.reactions.push(ReactionView {
            name: name.to_owned(),
            count: 1,
            mine,
        }),
        (Some(at), false) => {
            let reaction = &mut message.reactions[at];
            if mine && !reaction.mine {
                return;
            }
            reaction.count = reaction.count.saturating_sub(1);
            reaction.mine &= !mine;
            if reaction.count == 0 {
                message.reactions.remove(at);
            }
        }
        (None, false) => {}
    }
}

impl App {
    /// Show a reaction at once; Slack confirms it later.
    pub(crate) fn react_locally(&mut self, at: &MessageAt, name: &str, added: bool) {
        for feed in [&mut self.feed, &mut self.thread].into_iter().flatten() {
            if feed.key.channel == at.channel
                && let Some(message) = feed.message_mut(&at.ts)
            {
                react(message, name, added, true);
            }
        }
    }

    /// Whether live events come from Slack's socket.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.live == Live::On(LiveSource::Socket)
    }
}
