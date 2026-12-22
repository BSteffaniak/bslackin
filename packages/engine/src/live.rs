//! Live events: Socket Mode when possible, else polling.

use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::time::Duration;

use bslackin_client::models::{Event, Message};
use bslackin_client::socket::{self, SocketUpdate};
use bslackin_client::{ClientError, HistoryQuery};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::session::key;
use crate::{EngineError, MessageView, Place, Session, now};

/// Polling stays under Slack's 50 history requests a minute.
const POLL_EACH: Duration = Duration::from_millis(1500);
const POLL_MIN: Duration = Duration::from_secs(4);

/// Where live events come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSource {
    /// Socket Mode: immediate, everything.
    Socket,
    /// Polling: new messages only, some seconds late.
    Polling,
}

/// What to listen to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenOptions {
    /// Only these conversations; empty for all (Socket Mode only).
    pub places: Vec<Place>,
}

/// Something that happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveEvent {
    /// `message`, `message_changed`, `message_deleted`, `reaction_added`, …
    pub event: String,
    /// Conversation ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// `#name` or `@handle`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    /// The message, for new and changed ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageView>,
    /// Slack's event, for everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// What a listener reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveUpdate {
    /// Listening. After a reconnect, events in between were missed.
    Connected(LiveSource),
    /// Lost the connection; retrying.
    Disconnected(String),
    /// Something happened.
    Event(Box<LiveEvent>),
}

/// The app an app-level token belongs to: `xapp-1-<app ID>-…`.
fn app_of(token: &str) -> &str {
    token.split('-').nth(2).unwrap_or(token)
}

impl Session {
    /// Listen until `updates` is dropped.
    ///
    /// Slack gives each event to only one of an app's connections, so a
    /// single process per app holds the socket; others poll.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if polling is needed but no conversation
    ///   was named
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn listen(
        &self,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let why = match self.app_token()? {
            None => "there is no app-level token (`bslackin login --app-token` adds one)",
            Some(token) => {
                let path = self.paths.lock(&key(app_of(token.expose())));
                match claim(&path)? {
                    Some(_lock) => {
                        return Box::pin(self.stream(token.expose(), options, updates)).await;
                    }
                    None => "another bslackin process holds the live connection",
                }
            }
        };
        if options.places.is_empty() {
            return Err(EngineError::Invalid(format!(
                "{why}, so name the conversations to poll with --in"
            )));
        }
        log::info!("{why}; polling instead");
        self.poll(options, updates).await
    }

    async fn stream(
        &self,
        token: &str,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let me = self.me().await?.user_id;
        let wanted: BTreeSet<&str> = options
            .places
            .iter()
            .filter_map(|p| p.id.as_deref())
            .collect();
        let (tx, mut rx) = mpsc::channel(256);
        let translate = async {
            loop {
                // On a quiet connection only this notices the reader leaving.
                let received = tokio::select! {
                    () = updates.closed() => break,
                    received = rx.recv() => received,
                };
                let Some(update) = received else { break };
                let update = match update {
                    SocketUpdate::Connected => LiveUpdate::Connected(LiveSource::Socket),
                    SocketUpdate::Disconnected(why) => LiveUpdate::Disconnected(why),
                    SocketUpdate::Event(event) => {
                        let place = event.channel.as_deref();
                        if !(wanted.is_empty() || place.is_some_and(|c| wanted.contains(c)))
                            || !self.is_mine(&event, &me).await?
                        {
                            continue;
                        }
                        LiveUpdate::Event(Box::new(self.live_event(event).await?))
                    }
                };
                if updates.send(update).await.is_err() {
                    break;
                }
            }
            drop(rx);
            Ok::<_, EngineError>(())
        };
        let (listened, translated) = tokio::join!(socket::listen(&self.base, token, tx), translate);
        translated?;
        Ok(listened?)
    }

    /// Whether the signed-in user may see an event. An app several people
    /// installed delivers all their events, including others' DMs.
    async fn is_mine(&self, event: &Event, me: &str) -> Result<bool, EngineError> {
        if event.authorized_user.as_deref() == Some(me) {
            return Ok(true);
        }
        let Some(channel) = &event.channel else {
            return Ok(false);
        };
        Ok(self.directory().await?.conversations.contains_key(channel))
    }

    async fn live_event(&self, event: Event) -> Result<LiveEvent, EngineError> {
        let subtype = event.payload["subtype"].as_str();
        let (kind, source) = match (event.kind.as_str(), subtype) {
            ("message", Some(kind @ "message_changed")) => (kind, Some(&event.payload["message"])),
            ("message", Some(kind @ "message_deleted")) => (kind, None),
            ("message", _) => ("message", Some(&event.payload)),
            (kind, _) => (kind, None),
        };
        // A message event's `channel` is a string where search results have
        // an object, so it is left out of the message.
        let message = source.and_then(|value| {
            let mut value = value.clone();
            value.as_object_mut()?.remove("channel");
            serde_json::from_value::<Message>(value).ok()
        });
        let channel = event.channel.clone();
        let message = match (message, &channel) {
            (Some(message), Some(channel)) => {
                self.present(&[(channel.clone(), message)]).await?.pop()
            }
            _ => None,
        };
        let channel_name = match &channel {
            Some(id) => Some(self.directory().await?.label_of(id)),
            None => None,
        };
        Ok(LiveEvent {
            event: kind.to_owned(),
            channel,
            channel_name,
            payload: message.is_none().then(|| event.payload.clone()),
            message,
        })
    }

    async fn poll(
        &self,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let start = format!("{}.000000", now());
        let mut seen: Vec<(&str, String)> = options
            .places
            .iter()
            .filter_map(|p| Some((p.id.as_deref()?, start.clone())))
            .collect();
        if seen.is_empty() {
            return Err(EngineError::Invalid(
                "none of those conversations exist yet".to_owned(),
            ));
        }
        let count = u32::try_from(seen.len()).unwrap_or(u32::MAX);
        let pause = POLL_EACH.saturating_mul(count).max(POLL_MIN);
        if updates
            .send(LiveUpdate::Connected(LiveSource::Polling))
            .await
            .is_err()
        {
            return Ok(());
        }
        let mut down = false;
        loop {
            for (channel, last) in &mut seen {
                let query = HistoryQuery {
                    oldest: Some(last.clone()),
                    limit: 200,
                    ..HistoryQuery::default()
                };
                let page = match self.client.history(channel, &query).await {
                    Ok(page) => page,
                    Err(e @ (ClientError::Network(_) | ClientError::RateLimited { .. })) => {
                        down = true;
                        if updates
                            .send(LiveUpdate::Disconnected(e.to_string()))
                            .await
                            .is_err()
                        {
                            return Ok(());
                        }
                        break;
                    }
                    Err(e) => return Err(e.into()),
                };
                if std::mem::take(&mut down) {
                    let up = LiveUpdate::Connected(LiveSource::Polling);
                    if updates.send(up).await.is_err() {
                        return Ok(());
                    }
                }
                if let Some(newest) = page.items.first() {
                    last.clone_from(&newest.ts);
                }
                let messages: Vec<_> = page
                    .items
                    .into_iter()
                    .rev()
                    .map(|m| ((*channel).to_owned(), m))
                    .collect();
                for message in self.present(&messages).await? {
                    let event = LiveEvent {
                        event: "message".to_owned(),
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
                        return Ok(());
                    }
                }
            }
            tokio::select! {
                () = updates.closed() => return Ok(()),
                () = tokio::time::sleep(pause) => {}
            }
        }
    }
}

/// Take the lock file, or `None` if another process has it.
fn claim(path: &std::path::Path) -> Result<Option<File>, EngineError> {
    let failed = |e: std::io::Error| EngineError::Io(format!("{}: {e}", path.display()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let file = File::create(path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(failed(e)),
    }
}
