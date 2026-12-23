//! Live events through a team's hub, which says only which messages changed.
//! They are read here, with the signed-in user's own token.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bslackin_client::HistoryQuery;
use bslackin_client::models::Message;
use bslackin_hub::{Address, Frame, HubError, Joining, Kind, Notice, follow};
use bslackin_secrets::{Secret, SecretKind};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::{
    Caller, EngineError, ListenOptions, LiveEvent, LiveSource, LiveUpdate, MessageAt, Session,
    Target, Write, WriteOptions,
};

/// Notices this close together are read together.
const GATHER: Duration = Duration::from_millis(150);
const MOST: usize = 200;
/// Reads allowed at once, and then one every `REFILL`: Slack allows about 50 a
/// minute, which the rest of bslackin needs too.
const BURST: u32 = 15;
const REFILL: Duration = Duration::from_millis(2000);

/// Limits how fast messages are read.
struct Pace {
    left: u32,
    since: Instant,
}

impl Pace {
    async fn step(&mut self) {
        loop {
            while self.left < BURST && self.since.elapsed() >= REFILL {
                self.left += 1;
                self.since += REFILL;
            }
            if self.left == BURST {
                self.since = Instant::now();
            }
            if self.left > 0 {
                self.left -= 1;
                return;
            }
            tokio::time::sleep(REFILL.saturating_sub(self.since.elapsed())).await;
        }
    }
}

impl Session {
    /// Connect this computer to a team's hub.
    ///
    /// Proves who is signed in by posting a one-time code to the user's own
    /// direct messages, which the hub sees Slack report. The message is
    /// deleted again. The hub never gets a Slack token.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Policy`] unless a person is at the terminal
    /// * [`EngineError::Hub`] if the hub cannot be reached or does not see it
    /// * [`EngineError`] if posting fails
    pub async fn connect_hub(&self, address: &Address) -> Result<(), EngineError> {
        if self.caller != Caller::Interactive {
            return Err(EngineError::Policy(
                "connecting to a hub takes a person at a terminal".to_owned(),
            ));
        }
        let me = self.whoami().await?.user_id;
        let to = self.place(&Target::User(me.clone())).await?;
        let joining = Joining::start(address).await?;
        let text = format!(
            "bslackin is connecting this computer to the hub at `{}` for live updates. This \
             message deletes itself.\n`{}`",
            address.host(),
            joining.code()
        );
        let post = Write::Send {
            to: to.clone(),
            text,
            thread_ts: None,
            broadcast: false,
        };
        let posted = self.write(post, WriteOptions::default()).await?;
        let finished = joining.finish().await;
        let posted = posted.r#ref.as_deref().and_then(|at| at.split_once(':'));
        if let Some((channel, ts)) = posted {
            let at = MessageAt {
                place: to,
                channel: channel.to_owned(),
                ts: ts.to_owned(),
                thread_ts: None,
            };
            let confirmed = WriteOptions {
                confirmed: true,
                ..WriteOptions::default()
            };
            if let Err(e) = self.write(Write::Delete { at }, confirmed).await {
                log::warn!("cannot delete the hub's code: {e}");
            }
        }
        let (token, user) = finished?;
        if user != me {
            return Err(HubError::Unavailable("it took you for someone else".to_owned()).into());
        }
        let token = Secret::new(token);
        Ok(self.store.set(self.profile(), SecretKind::Hub, &token)?)
    }

    pub(crate) async fn listen_to_team(
        &self,
        address: &str,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let address = Address::parse(address)?;
        let token = self
            .store
            .get(self.profile(), SecretKind::Hub)?
            .ok_or(HubError::Refused)?;
        let (tx, frames) = mpsc::channel(1024);
        let (followed, read) = tokio::join!(
            stay_connected(&address, token.expose(), tx),
            self.read_notices(frames, options, &updates)
        );
        read?;
        followed
    }

    async fn read_notices(
        &self,
        mut frames: mpsc::Receiver<Frame>,
        options: &ListenOptions,
        updates: &mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let mut pace = Pace {
            left: BURST,
            since: Instant::now(),
        };
        let mut held = None;
        loop {
            let frame = if held.is_some() {
                held.take()
            } else {
                tokio::select! {
                    () = updates.closed() => return Ok(()),
                    frame = frames.recv() => frame,
                }
            };
            let update = match frame {
                None => return Ok(()),
                Some(Frame::Up) => LiveUpdate::Connected(LiveSource::Socket),
                Some(Frame::Down { why }) => LiveUpdate::Disconnected(why),
                Some(Frame::Connecting | Frame::Event { .. }) => continue,
                Some(Frame::Notice { notice }) => {
                    let mut notices = vec![notice];
                    let until = Instant::now() + GATHER;
                    while notices.len() < MOST
                        && let Ok(Some(frame)) = tokio::time::timeout_at(until, frames.recv()).await
                    {
                        if let Frame::Notice { notice } = frame {
                            notices.push(notice);
                        } else {
                            held = Some(frame);
                            break;
                        }
                    }
                    notices.retain(|n| options.wants(Some(&n.channel)));
                    let gone = match self.read_changes(&notices, &mut pace, updates).await {
                        Ok(gone) => gone,
                        Err(e) => {
                            // Something was missed, as after an outage.
                            log::warn!("cannot read what changed: {e}");
                            let down = LiveUpdate::Disconnected(e.to_string());
                            let up = LiveUpdate::Connected(LiveSource::Socket);
                            updates.send(down).await.is_err() || updates.send(up).await.is_err()
                        }
                    };
                    if gone {
                        return Ok(());
                    }
                    continue;
                }
            };
            if updates.send(update).await.is_err() {
                return Ok(());
            }
        }
    }

    /// Read and pass on what `notices` are about. Returns whether the reader
    /// is gone.
    async fn read_changes(
        &self,
        notices: &[Notice],
        pace: &mut Pace,
        updates: &mpsc::Sender<LiveUpdate>,
    ) -> Result<bool, EngineError> {
        // New messages by conversation, or by thread for replies.
        let mut new: BTreeMap<(&str, Option<&str>), BTreeSet<&str>> = BTreeMap::new();
        let mut changed = BTreeSet::new();
        for n in notices {
            match n.kind {
                Kind::New => {
                    let root = n.thread_ts.as_deref().filter(|root| *root != n.ts);
                    new.entry((&n.channel, root)).or_default().insert(&n.ts);
                }
                Kind::Changed => {
                    changed.insert((n.channel.as_str(), n.ts.as_str()));
                }
                Kind::Deleted => {}
            }
        }
        for ((channel, root), wanted) in new {
            pace.step().await;
            let found = self.at(channel, root, &wanted).await?;
            if self.emit("message", channel, found, updates).await? {
                return Ok(true);
            }
        }
        for (channel, ts) in changed {
            pace.step().await;
            // Asked for as a thread, any message is found, even a reply.
            let found = self.at(channel, Some(ts), &BTreeSet::from([ts])).await?;
            if self
                .emit("message_changed", channel, found, updates)
                .await?
            {
                return Ok(true);
            }
        }
        for n in notices.iter().filter(|n| n.kind == Kind::Deleted) {
            let event = LiveEvent {
                event: "message_deleted".to_owned(),
                channel: Some(n.channel.clone()),
                channel_name: Some(self.directory().await?.label_of(&n.channel)),
                message: None,
                payload: Some(json!({
                    "type": "message",
                    "subtype": "message_deleted",
                    "channel": n.channel,
                    "deleted_ts": n.ts,
                })),
            };
            if updates
                .send(LiveUpdate::Event(Box::new(event)))
                .await
                .is_err()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The `wanted` messages of a conversation or of a thread in it, oldest
    /// first. Ones that are already gone are left out.
    async fn at(
        &self,
        channel: &str,
        root: Option<&str>,
        wanted: &BTreeSet<&str>,
    ) -> Result<Vec<Message>, EngineError> {
        let query = HistoryQuery {
            oldest: wanted.first().map(|ts| (*ts).to_owned()),
            latest: wanted.last().map(|ts| (*ts).to_owned()),
            inclusive: true,
            limit: MOST,
            cursor: None,
        };
        let page = match root {
            Some(root) => self.client.replies(channel, root, &query).await,
            None => self.client.history(channel, &query).await,
        };
        let mut found = match page {
            Ok(page) => page.items,
            Err(e) if e.is_not_found() => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        found.retain(|m| wanted.contains(m.ts.as_str()));
        found.sort_by(|a, b| a.ts.cmp(&b.ts));
        Ok(found)
    }

    async fn emit(
        &self,
        kind: &str,
        channel: &str,
        messages: Vec<Message>,
        updates: &mpsc::Sender<LiveUpdate>,
    ) -> Result<bool, EngineError> {
        let messages: Vec<_> = messages
            .into_iter()
            .map(|m| (channel.to_owned(), m))
            .collect();
        for message in self.present(&messages).await? {
            let event = LiveEvent {
                event: kind.to_owned(),
                channel: Some(message.channel.clone()),
                channel_name: Some(message.channel_name.clone()),
                message: Some(message),
                payload: None,
            };
            if updates
                .send(LiveUpdate::Event(Box::new(event)))
                .await
                .is_err()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Follow the hub until `frames` is dropped, reconnecting as needed.
async fn stay_connected(
    address: &Address,
    token: &str,
    frames: mpsc::Sender<Frame>,
) -> Result<(), EngineError> {
    let mut failures = 0u32;
    while !frames.is_closed() {
        let why = match follow(address, token, &frames).await {
            Ok(why) => {
                failures = 0;
                why
            }
            Err(HubError::Refused) => return Err(HubError::Refused.into()),
            Err(e) => e.to_string(),
        };
        if frames.send(Frame::Down { why }).await.is_err() {
            break;
        }
        // 1, 2, 4 … 32 seconds.
        let pause = Duration::from_secs(1 << failures.min(5));
        failures += 1;
        tokio::select! {
            () = frames.closed() => break,
            () = tokio::time::sleep(pause) => {}
        }
    }
    Ok(())
}
