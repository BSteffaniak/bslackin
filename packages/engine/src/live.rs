//! Live events: a shared connection or the team's hub, else polling.

use std::collections::BTreeSet;
use std::time::Duration;

use bslackin_client::models::{Event, Message};
use bslackin_client::{ClientError, HistoryQuery};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::{EngineError, MessageView, Place, Session, now};

/// Polling stays under Slack's 50 history requests a minute.
const POLL_EACH: Duration = Duration::from_millis(1500);
const POLL_MIN: Duration = Duration::from_secs(4);

/// Where live events come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSource {
    /// Slack sends them: immediate, everything.
    Socket,
    /// Polling: new messages only, some seconds late.
    Polling,
}

/// What to listen to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenOptions {
    /// Only these conversations; empty for all (not when polling).
    pub places: Vec<Place>,
}

impl ListenOptions {
    /// Whether something in `channel` is wanted.
    pub(crate) fn wants(&self, channel: Option<&str>) -> bool {
        let ids: BTreeSet<&str> = self.places.iter().filter_map(|p| p.id.as_deref()).collect();
        self.places.is_empty() || channel.is_some_and(|c| ids.contains(c))
    }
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

impl Session {
    /// Listen until `updates` is dropped.
    ///
    /// Events come from the team's hub when the profile has one, else from a
    /// connection shared by every bslackin process on this computer. Without
    /// either, the named conversations are polled.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if polling is needed but no conversation
    ///   was named
    /// * [`EngineError::Hub`] if the team's hub does not know this computer
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn listen(
        &self,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        if let Some(address) = &self.hub {
            return Box::pin(self.listen_to_team(address, options, updates)).await;
        }
        if let Some(token) = self.app_token()? {
            return Box::pin(self.listen_shared(token.expose(), options, updates)).await;
        }
        let why = "there is no app-level token (`bslackin login --app-token` adds one)";
        if options.places.is_empty() {
            return Err(EngineError::Invalid(format!(
                "{why}, so name the conversations to poll with --in"
            )));
        }
        log::info!("{why}; polling instead");
        self.poll(options, updates).await
    }

    /// Whether the signed-in user may see an event. An app several people
    /// installed delivers all their events, including others' DMs.
    pub(crate) async fn is_mine(&self, event: &Event, me: &str) -> Result<bool, EngineError> {
        if event.authorized_user.as_deref() == Some(me) {
            return Ok(true);
        }
        let Some(channel) = &event.channel else {
            return Ok(false);
        };
        Ok(self.directory().await?.conversations.contains_key(channel))
    }

    pub(crate) async fn live_event(&self, event: Event) -> Result<LiveEvent, EngineError> {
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
