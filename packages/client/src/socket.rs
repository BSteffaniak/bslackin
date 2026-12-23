//! Socket Mode: live events over a WebSocket.
//!
//! Slack sends each event to only one of an app's open connections, so only
//! one process per app should listen.

use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use serde_json::{Value, json};
use switchy_http::ws::Message as Frame;
use switchy_http_wire::{Headers, Url};
use tokio::sync::mpsc;

use crate::ClientError;
use crate::http::Http;
use crate::models::Event;

/// Slack pings more often than this; silence means the connection is dead.
const IDLE: Duration = Duration::from_secs(90);
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Delivery IDs remembered to drop redeliveries.
const SEEN: usize = 512;

/// What the listener reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketUpdate {
    /// Connected. Events from any gap before this were missed.
    Connected,
    /// Disconnected; reconnecting.
    Disconnected(String),
    /// Something happened.
    Event(Event),
}

/// Listen until `updates` is dropped, reconnecting as needed.
///
/// # Errors
///
/// * [`ClientError::Api`] if Slack refuses the app-level token
pub async fn listen(
    base: &str,
    app_token: &str,
    updates: mpsc::Sender<SocketUpdate>,
) -> Result<(), ClientError> {
    let http = Http::new(base)?;
    let mut seen = VecDeque::new();
    let mut failures = 0u32;
    loop {
        let reason = tokio::select! {
            () = updates.closed() => return Ok(()),
            end = session(&http, app_token, &updates, &mut seen, &mut failures) => match end {
                Ok(reason) => reason,
                // Slack refusing the token will not fix itself.
                Err(error @ ClientError::Api { .. })
                    if !matches!(error.code(), Some("internal_error" | "fatal_error")) =>
                {
                    return Err(error);
                }
                Err(error) => error.to_string(),
            },
        };
        if updates
            .send(SocketUpdate::Disconnected(reason))
            .await
            .is_err()
        {
            return Ok(());
        }
        // Immediately after a healthy session, then 1, 2, 4 … 32 seconds.
        if failures > 0 {
            tokio::time::sleep(Duration::from_secs(1 << (failures - 1).min(5))).await;
        }
        failures += 1;
    }
}

/// Whether Slack accepts an app-level token for live events.
///
/// # Errors
///
/// * [`ClientError`] if Slack refuses it or cannot be reached
pub async fn check(base: &str, app_token: &str) -> Result<(), ClientError> {
    Http::new(base)?
        .call("apps.connections.open", Some(app_token), &[])
        .await
        .map(drop)
}

/// Everyone who may see an event, by the context it came with. Needs the
/// app-level scope `authorizations:read`.
///
/// # Errors
///
/// * [`ClientError`] if Slack refuses or cannot be reached
pub async fn authorized_users(
    base: &str,
    app_token: &str,
    context: &str,
) -> Result<BTreeSet<String>, ClientError> {
    let http = Http::new(base)?;
    let mut users = BTreeSet::new();
    let mut cursor = String::new();
    loop {
        let mut args = vec![("event_context", context), ("limit", "200")];
        if !cursor.is_empty() {
            args.push(("cursor", &cursor));
        }
        let page = http
            .call("apps.event.authorizations.list", Some(app_token), &args)
            .await?;
        let found = page["authorizations"].as_array().into_iter().flatten();
        users.extend(
            found
                .filter_map(|a| a["user_id"].as_str())
                .map(str::to_owned),
        );
        let next = page["response_metadata"]["next_cursor"].as_str();
        match next {
            Some(next) if !next.is_empty() && next != cursor => next.clone_into(&mut cursor),
            _ => return Ok(users),
        }
    }
}

/// One connection, until it ends. Returns why.
async fn session(
    http: &Http,
    app_token: &str,
    updates: &mpsc::Sender<SocketUpdate>,
    seen: &mut VecDeque<String>,
    failures: &mut u32,
) -> Result<String, ClientError> {
    let opened = http
        .call("apps.connections.open", Some(app_token), &[])
        .await?;
    let url = opened["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| url.scheme() == switchy_http_wire::Scheme::Wss || http.insecure())
        .ok_or_else(|| ClientError::Protocol("no usable WebSocket URL".to_owned()))?;
    let headers = Headers::new();
    let connect = http
        .client
        .websocket(&url, &[], &headers, MAX_MESSAGE, MAX_MESSAGE);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(20), connect)
        .await
        .map_err(|_| ClientError::Network("the WebSocket did not open in time".to_owned()))?
        .map_err(|e| ClientError::Network(e.to_string()))?;
    let lost = |e: switchy_http::ws::Error| ClientError::Network(e.to_string());
    loop {
        let Ok(frame) = tokio::time::timeout(IDLE, socket.next()).await else {
            return Ok("the connection went quiet".to_owned());
        };
        let text = match frame {
            None | Some(Ok(Frame::Close(_))) => return Ok("closed by Slack".to_owned()),
            Some(Err(e)) => return Err(lost(e)),
            Some(Ok(Frame::Ping(data))) => {
                socket.send(Frame::Pong(data)).await.map_err(lost)?;
                continue;
            }
            Some(Ok(Frame::Text(text))) => text,
            Some(Ok(_)) => continue,
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            log::warn!("ignoring a malformed Socket Mode message");
            continue;
        };
        match value["type"].as_str() {
            Some("hello") => {
                *failures = 0;
                if updates.send(SocketUpdate::Connected).await.is_err() {
                    return Ok(String::new());
                }
            }
            Some("disconnect") => {
                let reason = value["reason"].as_str().unwrap_or("disconnect");
                // Not an outage: Slack recycles connections.
                if reason == "warning" {
                    continue;
                }
                let _ = socket.close(None).await;
                return Ok(reason.to_owned());
            }
            _ => {
                if let Some(id) = value["envelope_id"].as_str() {
                    let ack = json!({ "envelope_id": id }).to_string();
                    socket.send(Frame::Text(ack)).await.map_err(lost)?;
                }
                if let Some(event) = parse(&value)
                    && !seen.contains(&event.id)
                {
                    seen.push_back(event.id.clone());
                    if seen.len() > SEEN {
                        seen.pop_front();
                    }
                    if updates.send(SocketUpdate::Event(event)).await.is_err() {
                        return Ok(String::new());
                    }
                }
            }
        }
    }
}

fn parse(envelope: &Value) -> Option<Event> {
    if envelope["type"] != "events_api" {
        return None;
    }
    let payload = &envelope["payload"];
    let event = &payload["event"];
    // `channel` is an ID on messages, an object on channel changes, and
    // under `item` on reactions.
    let channel = [
        &event["channel"],
        &event["channel"]["id"],
        &event["item"]["channel"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .map(str::to_owned);
    Some(Event {
        id: payload["event_id"].as_str()?.to_owned(),
        kind: event["type"].as_str()?.to_owned(),
        channel,
        authorized_user: payload["authorizations"][0]["user_id"]
            .as_str()
            .map(str::to_owned),
        context: payload["event_context"].as_str().map(str::to_owned),
        payload: event.clone(),
    })
}
