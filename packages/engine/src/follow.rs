//! Everything someone looking at Slack should hear about, as it happens.
//!
//! [`Session::follow`] is one stream of [`Happening`]s. Slack sends some of
//! them ([`Session::listen`]) and has to be asked about the rest: how far
//! conversations are read, who is active, and without live events even what
//! is new. That difference stays in here, and so does keeping to Slack's
//! limits: the caller only says what is on screen ([`View`]) and whether
//! anyone is looking.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bmux_feeds::{Attention, Feed, Wake, Wakes, generate};
use tokio::sync::{mpsc, watch};

use crate::{
    EngineError, HistoryOptions, HistoryView, ListenOptions, LiveUpdate, MessageAt, Place,
    ReadState, Session,
};

/// How often Slack is asked about what it does not send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// How soon new messages in an open conversation are known without live
    /// events.
    pub newest: Duration,
    /// Between two conversations asked how far they are read.
    pub reads: Duration,
    /// Between two people asked whether they are active.
    pub presence: Duration,
}

impl Default for Pace {
    /// Well within the fifty requests of a kind Slack allows a minute.
    fn default() -> Self {
        Self {
            newest: Duration::from_secs(5),
            reads: Duration::from_secs(3),
            presence: Duration::from_secs(10),
        }
    }
}

/// Messages asked for at a time.
const PAGE: usize = 60;
/// Pages of a thread loaded at most.
const THREAD_PAGES: usize = 5;

/// An open conversation, or a thread in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Open {
    /// The conversation's ID.
    pub channel: String,
    /// The thread's first message.
    pub root: Option<String>,
}

/// What is on screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    /// Open conversations and threads.
    pub open: Vec<Open>,
    /// Conversations listed, the ones that matter most first.
    pub conversations: Vec<String>,
    /// People listed.
    pub people: Vec<String>,
}

/// The follower's say: what is on screen, and whether anyone is looking.
/// Following ends when it is dropped.
#[derive(Debug)]
pub struct Viewer {
    view: watch::Sender<View>,
    newest: Attention,
    presence: Attention,
    reads: Duration,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new(Pace::default())
    }
}

impl Viewer {
    /// Nothing on screen yet, and someone looking.
    #[must_use]
    pub fn new(pace: Pace) -> Self {
        Self {
            view: watch::Sender::default(),
            newest: Attention::new(pace.newest),
            presence: Attention::new(pace.presence),
            reads: pace.reads,
        }
    }

    /// What is on screen now. Cheap when nothing changed.
    pub fn show(&self, view: View) {
        self.view.send_if_modified(|shown| {
            let changed = *shown != view;
            *shown = view;
            changed
        });
    }

    /// Whether anyone is looking. Unread messages are kept track of anyway.
    pub fn set_looking(&self, looking: bool) {
        self.newest.set_looking(looking);
        self.presence.set_looking(looking);
    }

    /// Ask for what is new in the open conversations now.
    pub fn check(&self) {
        self.newest.check();
    }
}

/// Something that happened.
#[derive(Debug)]
pub enum Happening {
    /// A live event, or news of the connection they come from.
    Live(LiveUpdate),
    /// There are no live events, and why. What is new is still told, as
    /// [`Self::Newest`], some seconds late.
    NotLive(EngineError),
    /// The newest messages of an open conversation or thread, when they are
    /// not the ones told before.
    Newest(Open, HistoryView),
    /// How far a conversation is read.
    Reads(String, ReadState),
    /// Whether someone is active, when that changed.
    Presence(String, bool),
}

/// Nobody is following any more.
struct Gone;

type Told = mpsc::Sender<Happening>;

impl Session {
    /// Follow what happens until `viewer` is dropped.
    pub fn follow(self: Arc<Self>, viewer: &Viewer) -> Feed<Happening> {
        let view = viewer.view.subscribe();
        // The caller loads what it opens itself; this is for what comes after.
        let mut newest = Wakes::new(&viewer.newest, None);
        newest.looked();
        let presence = Wakes::new(&viewer.presence, None);
        let (session, pace) = (self, viewer.reads);
        // The channel bmux_feeds hands out is its own; pass on through ours.
        generate(move |out| async move {
            let (tx, mut rx) = mpsc::channel(64);
            let (live, is_live) = watch::channel(false);
            let pass_on = async {
                while let Some(happening) = rx.recv().await {
                    out.send(happening).await.map_err(|_| Gone)?;
                }
                Ok(())
            };
            // Each ends only when nobody follows any more.
            let _ = tokio::try_join!(
                pass_on,
                session.follow_live(live, tx.clone()),
                session.follow_newest(newest, view.clone(), is_live.clone(), tx.clone()),
                session.follow_reads(pace, view.clone(), is_live, tx.clone()),
                session.follow_presence(presence, view, tx),
            );
        })
    }

    async fn follow_live(&self, live: watch::Sender<bool>, tx: Told) -> Result<(), Gone> {
        let (events, mut updates) = mpsc::channel(64);
        let pass_on = async {
            while let Some(update) = updates.recv().await {
                match &update {
                    LiveUpdate::Connected(_) => _ = live.send(true),
                    LiveUpdate::Disconnected(_) => _ = live.send(false),
                    LiveUpdate::Event(_) => {}
                }
                tx.send(Happening::Live(update)).await.map_err(|_| Gone)?;
            }
            Ok(())
        };
        let options = ListenOptions::default();
        let listen = async { Ok(self.listen(&options, events).await) };
        let (listened, ()) = tokio::try_join!(listen, pass_on)?;
        let _ = live.send(false);
        if let Err(why) = listened {
            tx.send(Happening::NotLive(why)).await.map_err(|_| Gone)?;
        }
        // Whoever waits for this to change waits for good.
        tx.closed().await;
        Err(Gone)
    }

    /// Ask for the newest messages of what is open: every few seconds
    /// without live events, and with them now and then, as one can be missed.
    async fn follow_newest(
        &self,
        mut wakes: Wakes,
        view: watch::Receiver<View>,
        mut live: watch::Receiver<bool>,
        tx: Told,
    ) -> Result<(), Gone> {
        let mut told: BTreeMap<Open, HistoryView> = BTreeMap::new();
        loop {
            wakes.set_pushed(*live.borrow_and_update());
            let wake = tokio::select! {
                wake = wakes.next() => wake.ok_or(Gone)?,
                changed = live.changed() => {
                    changed.map_err(|_| Gone)?;
                    continue;
                }
            };
            let open = view.borrow().open.clone();
            told.retain(|known, _| open.contains(known));
            for place in open {
                match self.newest(&place).await {
                    Ok(newest) => {
                        let news = told.get(&place) != Some(&newest);
                        if news || wake == Wake::Asked {
                            told.insert(place.clone(), newest.clone());
                            let happening = Happening::Newest(place, newest);
                            tx.send(happening).await.map_err(|_| Gone)?;
                        }
                    }
                    Err(e) => log::info!("cannot ask what is new: {e}"),
                }
            }
            wakes.looked();
        }
    }

    /// Ask how far each conversation is read, one at a time: once with live
    /// events, which tell the rest, and over and over without. After those
    /// were interrupted, all of them again.
    async fn follow_reads(
        &self,
        pace: Duration,
        mut view: watch::Receiver<View>,
        mut live: watch::Receiver<bool>,
        tx: Told,
    ) -> Result<(), Gone> {
        let mut known: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut was_live = false;
        let mut interrupted = false;
        loop {
            let conversations = view.borrow_and_update().conversations.clone();
            let is_live = *live.borrow_and_update();
            let listed: BTreeSet<String> = conversations.iter().cloned().collect();
            let again = if is_live {
                std::mem::take(&mut interrupted)
            } else {
                interrupted |= was_live;
                queue.is_empty()
            };
            was_live = is_live;
            if known != listed || again {
                known = listed;
                queue = conversations.into();
            }
            let Some(channel) = queue.pop_front() else {
                tokio::select! {
                    changed = view.changed() => changed.map_err(|_| Gone)?,
                    changed = live.changed() => changed.map_err(|_| Gone)?,
                }
                continue;
            };
            tokio::select! {
                () = tx.closed() => return Err(Gone),
                () = tokio::time::sleep(pace) => {}
            }
            match self.read_state(&channel).await {
                Ok(state) => {
                    let happening = Happening::Reads(channel, state);
                    tx.send(happening).await.map_err(|_| Gone)?;
                }
                Err(e) => log::info!("cannot tell what is unread: {e}"),
            }
        }
    }

    /// Ask whether people are active, one at a time, new faces first.
    async fn follow_presence(
        &self,
        mut wakes: Wakes,
        mut view: watch::Receiver<View>,
        tx: Told,
    ) -> Result<(), Gone> {
        let mut told: BTreeMap<String, bool> = BTreeMap::new();
        let mut turn = 0;
        loop {
            wakes.next().await.ok_or(Gone)?;
            let people = view.borrow_and_update().people.clone();
            if people.is_empty() {
                view.changed().await.map_err(|_| Gone)?;
                continue;
            }
            wakes.looked();
            let new = people.iter().find(|p| !told.contains_key(*p));
            let user = new.unwrap_or(&people[turn % people.len()]).clone();
            turn += 1;
            let active = self.is_active(&user).await.unwrap_or(false);
            if told.insert(user.clone(), active) != Some(active) {
                let happening = Happening::Presence(user, active);
                tx.send(happening).await.map_err(|_| Gone)?;
            }
        }
    }

    /// The newest messages of a conversation, or a whole thread.
    async fn newest(&self, open: &Open) -> Result<HistoryView, EngineError> {
        if let Some(root) = &open.root {
            return self.whole_thread(&open.channel, root).await;
        }
        let place = Place {
            id: Some(open.channel.clone()),
            user: None,
            label: open.channel.clone(),
        };
        let options = HistoryOptions {
            limit: PAGE,
            ..HistoryOptions::default()
        };
        self.history(&place, &options).await
    }

    /// A thread from its first message on (very long ones are cut off).
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if Slack refuses or cannot be reached
    pub async fn whole_thread(
        &self,
        channel: &str,
        root: &str,
    ) -> Result<HistoryView, EngineError> {
        let at = MessageAt {
            place: Place {
                id: Some(channel.to_owned()),
                user: None,
                label: channel.to_owned(),
            },
            channel: channel.to_owned(),
            ts: root.to_owned(),
            thread_ts: Some(root.to_owned()),
        };
        let mut all = HistoryView::default();
        for _ in 0..THREAD_PAGES {
            let options = HistoryOptions {
                limit: 200,
                cursor: all.next_cursor.take(),
                ..HistoryOptions::default()
            };
            let page = self.thread(&at, &options).await?;
            all.messages.extend(page.messages);
            all.next_cursor = page.next_cursor;
            if all.next_cursor.is_none() {
                break;
            }
        }
        all.next_cursor = None;
        Ok(all)
    }
}
