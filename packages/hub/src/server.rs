//! The hub itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bslackin_client::ClientError;
use bslackin_client::models::Event;
use bslackin_client::socket::{self, SocketUpdate};
use serde_json::{Value, json};
use switchy_http::net::TcpListener;
use switchy_http::server::{
    Acceptor as _, Reply, Request, Response, ServerConfig, serve_connection, websocket_upgrade,
};
use switchy_http::ws::{Message, WebSocket};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::{Address, Device, Devices, Frame, HubError, Notice, hash, proof, random};

/// Well within the silence a client accepts. Also how soon a revoked computer
/// is cut off.
const PING: Duration = Duration::from_secs(25);
/// How long the list of who may see a conversation is trusted.
const AUDIENCE_TTL: Duration = Duration::from_secs(30);
const LOOKUP: Duration = Duration::from_secs(10);
const JOIN_TTL: Duration = Duration::from_secs(120);
const MAX_JOINS: usize = 1000;
const MAX_CONNECTIONS: usize = 2000;
/// Frames a slow reader may fall behind before it has to catch up from Slack.
const BACKLOG: usize = 1024;

/// Who is let in.
enum Access {
    /// Other processes of this person, who can read `hash`'s token from disk.
    Local { hash: String },
    /// Everyone who proved who they are.
    Team { address: Address, devices: Devices },
}

struct Pending {
    code: String,
    since: Instant,
    user: Option<String>,
}

#[derive(Clone)]
struct Item {
    frame: Arc<Frame>,
    /// Whose it is; `None` for everyone's.
    audience: Option<Arc<BTreeSet<String>>>,
}

struct Inner {
    base: String,
    app_token: String,
    access: Access,
    items: broadcast::Sender<Item>,
    status: Mutex<Arc<Frame>>,
    joins: Mutex<BTreeMap<String, Pending>>,
    /// People with a computer connected, and how many.
    present: Mutex<BTreeMap<String, usize>>,
}

/// Holds an app's one connection to Slack and passes events on.
#[derive(Clone)]
pub struct Hub(Arc<Inner>);

impl fmt::Debug for Hub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hub")
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads frames within the hub's own process, or for one connection.
#[derive(Debug)]
pub struct Subscriber {
    items: broadcast::Receiver<Item>,
    first: Option<Arc<Frame>>,
    user: Option<String>,
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Item")
    }
}

impl Subscriber {
    /// The next frame; `None` when the hub is gone. Cancel-safe.
    pub async fn next(&mut self) -> Option<Arc<Frame>> {
        if let Some(frame) = self.first.take() {
            return Some(frame);
        }
        loop {
            match self.items.recv().await {
                Ok(item) => {
                    let mine = match (&item.audience, &self.user) {
                        (None, _) | (_, None) => true,
                        (Some(audience), Some(user)) => audience.contains(user),
                    };
                    if mine {
                        return Some(item.frame);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Down, then up, says that something was missed.
                    self.first = Some(Arc::new(Frame::Up));
                    return Some(Arc::new(Frame::Down {
                        why: "too far behind".to_owned(),
                    }));
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

impl Hub {
    fn new(base: &str, app_token: &str, access: Access) -> Self {
        Self(Arc::new(Inner {
            base: base.to_owned(),
            app_token: app_token.to_owned(),
            access,
            items: broadcast::channel(BACKLOG).0,
            status: Mutex::new(Arc::new(Frame::Connecting)),
            joins: Mutex::default(),
            present: Mutex::default(),
        }))
    }

    /// A hub for this person's own processes, which show `secret`.
    #[must_use]
    pub fn local(base: &str, app_token: &str, secret: &str) -> Self {
        let hash = hash(secret);
        Self::new(base, app_token, Access::Local { hash })
    }

    /// A hub for a team, reached at `address`.
    #[must_use]
    pub fn team(base: &str, app_token: &str, address: Address, devices: Devices) -> Self {
        Self::new(base, app_token, Access::Team { address, devices })
    }

    /// Check that Slack lets this app-level token ask who may see an event.
    ///
    /// # Errors
    ///
    /// * [`HubError::Slack`] if it does not
    pub async fn check(&self) -> Result<(), HubError> {
        match socket::authorized_users(&self.0.base, &self.0.app_token, "check").await {
            Err(e) if refuses(&e) => Err(e.into()),
            // Slack looked at the made-up event, so the token is fine.
            Ok(_) | Err(ClientError::Api { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// See what the hub passes on, unfiltered.
    #[must_use]
    pub fn subscribe(&self) -> Subscriber {
        self.subscriber(None)
    }

    fn subscriber(&self, user: Option<String>) -> Subscriber {
        // In this order, so that no change of status is missed.
        let items = self.0.items.subscribe();
        let first = Some(Arc::clone(&lock(&self.0.status)));
        Subscriber { items, first, user }
    }

    /// Stay connected to Slack.
    ///
    /// # Errors
    ///
    /// * [`HubError::Slack`] if Slack refuses the token
    pub async fn run(&self) -> Result<(), HubError> {
        let (tx, mut rx) = mpsc::channel(256);
        let pass_on = async {
            let mut audiences = BTreeMap::new();
            while let Some(update) = rx.recv().await {
                match update {
                    SocketUpdate::Connected => self.set_status(Frame::Up),
                    SocketUpdate::Disconnected(why) => self.set_status(Frame::Down { why }),
                    SocketUpdate::Event(event) => self.on_event(event, &mut audiences).await,
                }
            }
        };
        let (listened, ()) =
            tokio::join!(socket::listen(&self.0.base, &self.0.app_token, tx), pass_on);
        Ok(listened?)
    }

    fn set_status(&self, frame: Frame) {
        let frame = Arc::new(frame);
        *lock(&self.0.status) = Arc::clone(&frame);
        self.send(frame, None);
    }

    fn send(&self, frame: Arc<Frame>, audience: Option<Arc<BTreeSet<String>>>) {
        // Fails when nobody listens, which is fine.
        let _ = self.0.items.send(Item { frame, audience });
    }

    async fn on_event(&self, event: Event, audiences: &mut Audiences) {
        if matches!(self.0.access, Access::Local { .. }) {
            let event = Box::new(event);
            return self.send(Arc::new(Frame::Event { event }), None);
        }
        self.see_proof(&event);
        let Some(notice) = Notice::of(&event) else {
            return;
        };
        let audience = self.audience(&event, &notice.channel, audiences).await;
        if !audience.is_empty() {
            self.send(Arc::new(Frame::Notice { notice }), Some(audience));
        }
    }

    /// Who may know about an event. Slack names one person with the event and
    /// has to be asked for the others.
    async fn audience(
        &self,
        event: &Event,
        channel: &str,
        audiences: &mut Audiences,
    ) -> Arc<BTreeSet<String>> {
        let named: BTreeSet<String> = event.authorized_user.iter().cloned().collect();
        let present: BTreeSet<String> = lock(&self.0.present).keys().cloned().collect();
        if present.is_subset(&named) {
            return Arc::new(named);
        }
        if let Some((since, audience)) = audiences.get(channel)
            && since.elapsed() < AUDIENCE_TTL
            && named.is_subset(audience)
        {
            return Arc::clone(audience);
        }
        let Some(context) = &event.context else {
            return Arc::new(named);
        };
        let asking = socket::authorized_users(&self.0.base, &self.0.app_token, context);
        match tokio::time::timeout(LOOKUP, asking).await {
            Ok(Ok(mut users)) => {
                users.extend(named);
                let users = Arc::new(users);
                audiences.retain(|_, (since, _)| since.elapsed() < AUDIENCE_TTL);
                audiences.insert(channel.to_owned(), (Instant::now(), Arc::clone(&users)));
                users
            }
            // Never guess: the others miss this one.
            failed => {
                let why = match failed {
                    Ok(Err(e)) => e.to_string(),
                    _ => "Slack did not answer in time".to_owned(),
                };
                log::warn!("cannot tell who may see an event: {why}");
                Arc::new(named)
            }
        }
    }

    /// Recognize a joining person's code in a direct message.
    fn see_proof(&self, event: &Event) {
        let payload = &event.payload;
        let direct = event.channel.as_deref().is_some_and(|c| c.starts_with('D'));
        if event.kind != "message" || !direct || !payload["subtype"].is_null() {
            return;
        }
        let (Some(text), Some(user)) = (payload["text"].as_str(), payload["user"].as_str()) else {
            return;
        };
        let mut joins = lock(&self.0.joins);
        for pending in joins.values_mut() {
            if text.contains(&pending.code) && pending.user.is_none() {
                pending.user = Some(user.to_owned());
            }
        }
    }

    /// Accept connections until dropped.
    ///
    /// # Errors
    ///
    /// * [`HubError::Io`] if accepting fails
    pub async fn serve(&self, listener: &TcpListener) -> Result<(), HubError> {
        let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        // Dropping it ends every connection.
        let mut connections = JoinSet::new();
        let config = ServerConfig {
            max_body: 4096,
            ..ServerConfig::default()
        };
        loop {
            let place = Arc::clone(&places)
                .acquire_owned()
                .await
                .map_err(|e| HubError::Io(e.to_string()))?;
            let (connection, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    // Such as too many open files: others may still finish.
                    log::warn!("cannot accept a connection: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            while connections.try_join_next().is_some() {}
            let hub = self.clone();
            connections.spawn(async move {
                let handler = |request: Request| {
                    let reply = hub.answer(&request);
                    async move { reply }
                };
                let _ = serve_connection(connection, peer, config, &handler).await;
                drop(place);
            });
        }
    }

    fn answer(&self, request: &Request) -> Reply {
        // Programs do not send this; a web page trying its luck does.
        if request.header("origin").is_some() {
            return Response::status(403).into();
        }
        let team = match &self.0.access {
            Access::Team { address, devices } => Some((address, devices)),
            Access::Local { .. } => None,
        };
        // A proxy may serve the hub under a path of its own.
        let path = request.path();
        let is = |end: &str| path.ends_with(end);
        match (request.method(), team) {
            ("GET", _) if is("/v1/events") => self.events(request),
            ("GET", Some(_)) if is("/healthz") => {
                let up = matches!(**lock(&self.0.status), Frame::Up);
                Response::json(if up { 200 } else { 503 }, &json!({ "slack": up })).into()
            }
            ("POST", Some((address, _))) if is("/v1/join") => self.join(address),
            ("POST", Some((_, devices))) if is("/v1/claim") => self.claim(request, devices),
            _ => Response::status(404).into(),
        }
    }

    fn join(&self, address: &Address) -> Reply {
        let (Ok(claim), Ok(nonce)) = (random(), random()) else {
            return Response::status(500).into();
        };
        let mut joins = lock(&self.0.joins);
        joins.retain(|_, p| p.since.elapsed() < JOIN_TTL);
        if joins.len() >= MAX_JOINS {
            return Response::status(429).into();
        }
        let pending = Pending {
            code: proof(address, &nonce),
            since: Instant::now(),
            user: None,
        };
        joins.insert(hash(&claim), pending);
        drop(joins);
        Response::json(200, &json!({ "claim": claim, "nonce": nonce })).into()
    }

    fn claim(&self, request: &Request, devices: &Devices) -> Reply {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let key = hash(body["claim"].as_str().unwrap_or_default());
        let user = {
            let mut joins = lock(&self.0.joins);
            joins.retain(|_, p| p.since.elapsed() < JOIN_TTL);
            match joins.get(&key) {
                None => return Response::status(404).into(),
                Some(Pending { user: None, .. }) => {
                    return Response::json(202, &json!({})).into();
                }
                Some(_) => joins.remove(&key).and_then(|p| p.user),
            }
        };
        let Some(user) = user else {
            return Response::status(404).into();
        };
        match devices.add(&user) {
            Ok((device, token)) => {
                log::info!("{user} connected a computer ({})", device.id);
                Response::json(200, &json!({ "token": token, "user": user })).into()
            }
            Err(e) => {
                log::error!("{e}");
                Response::status(500).into()
            }
        }
    }

    fn events(&self, request: &Request) -> Reply {
        let token = request
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default();
        let device = match &self.0.access {
            Access::Local { hash: known } => {
                if hash(token) != *known {
                    return Response::status(401).into();
                }
                None
            }
            Access::Team { devices, .. } => match devices.find(token) {
                Ok(Some(device)) => Some(device),
                Ok(None) => return Response::status(401).into(),
                Err(e) => {
                    log::error!("{e}");
                    return Response::status(500).into();
                }
            },
        };
        let upgrade = match websocket_upgrade(request) {
            Ok(upgrade) => upgrade,
            Err(response) => return response.into(),
        };
        let hub = self.clone();
        Reply::Upgrade {
            upgrade,
            protocol: None,
            // Readers only answer pings.
            max_frame: 1024,
            max_message: 1024,
            on_upgrade: Box::new(move |socket| {
                Box::pin(async move { hub.deliver(socket, device).await })
            }),
        }
    }

    async fn deliver<S>(&self, mut socket: WebSocket<S>, device: Option<Device>)
    where
        S: switchy_http::server::Stream,
    {
        let user = device.as_ref().map(|d| d.user.clone());
        let _present = user.clone().map(|user| Present::new(self, user));
        let mut frames = self.subscriber(user);
        let mut ping = tokio::time::interval(PING);
        loop {
            let message = tokio::select! {
                frame = frames.next() => {
                    let Some(frame) = frame else { break };
                    match serde_json::to_string(&*frame) {
                        Ok(text) => Message::Text(text),
                        Err(_) => continue,
                    }
                }
                received = socket.next() => match received {
                    Some(Ok(_)) => continue,
                    _ => break,
                },
                _ = ping.tick() => {
                    if !self.admits(device.as_ref()) {
                        break;
                    }
                    Message::Ping(Vec::new())
                }
            };
            // A reader that stopped reading must not keep its place forever.
            let sent = tokio::time::timeout(PING, socket.send(message)).await;
            if !matches!(sent, Ok(Ok(()))) {
                return;
            }
        }
        let _ = tokio::time::timeout(PING, socket.close(None)).await;
    }

    /// Whether a connected computer may stay.
    fn admits(&self, device: Option<&Device>) -> bool {
        match (&self.0.access, device) {
            (Access::Team { devices, .. }, Some(device)) => devices.has(device).unwrap_or(false),
            _ => true,
        }
    }
}

type Audiences = BTreeMap<String, (Instant, Arc<BTreeSet<String>>)>;

/// Counts a person as connected while it exists.
struct Present<'a> {
    hub: &'a Hub,
    user: String,
}

impl<'a> Present<'a> {
    fn new(hub: &'a Hub, user: String) -> Self {
        *lock(&hub.0.present).entry(user.clone()).or_insert(0) += 1;
        Self { hub, user }
    }
}

impl Drop for Present<'_> {
    fn drop(&mut self) {
        let mut present = lock(&self.hub.0.present);
        if let Some(count) = present.get_mut(&self.user) {
            *count -= 1;
            if *count == 0 {
                present.remove(&self.user);
            }
        }
    }
}

/// Whether Slack refuses the token rather than the made-up event.
fn refuses(error: &ClientError) -> bool {
    error.is_auth()
        || matches!(
            error.code(),
            Some("missing_scope" | "not_allowed_token_type" | "no_permission")
        )
}
