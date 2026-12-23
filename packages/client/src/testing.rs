//! A fake Slack over real HTTP and `WebSocket`s, for tests.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use switchy_http::net::TcpListener;
use switchy_http::server::{
    Acceptor as _, Reply, Request, Response, ServerConfig, serve_connection, websocket_upgrade,
};
use switchy_http::ws::Message as Frame;

/// A call the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The method (`chat.postMessage`), or a raw path outside the API.
    pub method: String,
    /// Form arguments.
    pub args: BTreeMap<String, String>,
    /// The bearer token.
    pub token: Option<String>,
    /// The raw body.
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Answer {
    Json(Value),
    RateLimited(u64),
    Bytes(Vec<u8>),
}

#[derive(Debug, Default)]
struct State {
    /// The last answer of a method repeats.
    answers: BTreeMap<String, VecDeque<Answer>>,
    calls: Vec<Call>,
    /// One script per connection; each ends with the connection closing.
    sockets: VecDeque<Vec<Value>>,
    acks: Vec<String>,
}

/// The fake. Unknown methods answer `unknown_method`.
#[derive(Debug, Clone)]
pub struct FakeSlack {
    origin: String,
    state: Arc<Mutex<State>>,
}

impl FakeSlack {
    /// Start on a free local port, on the current Tokio runtime.
    ///
    /// # Panics
    ///
    /// * If no local port can be bound
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local address").port();
        let fake = Self {
            origin: format!("127.0.0.1:{port}"),
            state: Arc::default(),
        };
        let served = fake.clone();
        tokio::spawn(async move {
            while let Ok((connection, peer)) = listener.accept().await {
                let fake = served.clone();
                tokio::spawn(async move {
                    let handler = |request: Request| {
                        let reply = fake.handle(&request);
                        async move { reply }
                    };
                    let _ =
                        serve_connection(connection, peer, ServerConfig::default(), &handler).await;
                });
            }
        });
        fake
    }

    /// The API root to point a client at.
    #[must_use]
    pub fn base(&self) -> String {
        format!("http://{}/api", self.origin)
    }

    /// A URL on the fake outside the API.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.origin)
    }

    /// Answer `method` with `value` (plus `ok: true` unless it says).
    /// Repeated calls queue answers; the last one repeats.
    pub fn on(&self, method: &str, mut value: Value) {
        if value.get("ok").is_none() {
            value["ok"] = json!(true);
        }
        self.queue(method, Answer::Json(value));
    }

    /// Refuse `method` with an error code.
    pub fn fail(&self, method: &str, code: &str) {
        self.on(method, json!({ "ok": false, "error": code }));
    }

    /// Answer one call of `method` with 429.
    pub fn rate_limit(&self, method: &str, seconds: u64) {
        self.queue(method, Answer::RateLimited(seconds));
    }

    /// Serve bytes at a path outside the API.
    pub fn serve(&self, path: &str, bytes: &[u8]) {
        self.queue(path, Answer::Bytes(bytes.to_vec()));
    }

    /// Script the next Socket Mode connection.
    pub fn socket(&self, messages: Vec<Value>) {
        self.lock().sockets.push_back(messages);
        self.on(
            "apps.connections.open",
            json!({ "url": format!("ws://{}/socket", self.origin) }),
        );
    }

    /// Every call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// Calls of one method.
    #[must_use]
    pub fn calls_to(&self, method: &str) -> Vec<Call> {
        let mut calls = self.calls();
        calls.retain(|call| call.method == method);
        calls
    }

    /// Acknowledged envelope IDs.
    #[must_use]
    pub fn acks(&self) -> Vec<String> {
        self.lock().acks.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn queue(&self, method: &str, answer: Answer) {
        self.lock()
            .answers
            .entry(method.to_owned())
            .or_default()
            .push_back(answer);
    }

    fn handle(&self, request: &Request) -> Reply {
        if request.path() == "/socket" {
            return self.upgrade(request);
        }
        let path = request.path().trim_start_matches('/');
        let method = path.strip_prefix("api/").unwrap_or(path).to_owned();
        let args = parse_form(&String::from_utf8_lossy(&request.body));
        let mut state = self.lock();
        state.calls.push(Call {
            method: method.clone(),
            args,
            token: request
                .header("authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::to_owned),
            body: request.body.clone(),
        });
        let answer = state.answers.get_mut(&method).and_then(|queue| {
            if queue.len() > 1 {
                queue.pop_front()
            } else {
                queue.front().cloned()
            }
        });
        drop(state);
        match answer {
            Some(Answer::Json(value)) => Response::json(200, &value),
            Some(Answer::RateLimited(seconds)) => {
                Response::status(429).header("Retry-After", &seconds.to_string())
            }
            Some(Answer::Bytes(bytes)) => Response::body(200, "application/octet-stream", bytes),
            None => Response::json(200, &json!({ "ok": false, "error": "unknown_method" })),
        }
        .into()
    }

    fn upgrade(&self, request: &Request) -> Reply {
        let upgrade = match websocket_upgrade(request) {
            Ok(upgrade) => upgrade,
            Err(response) => return response.into(),
        };
        let fake = self.clone();
        Reply::Upgrade {
            upgrade,
            protocol: None,
            max_frame: 1 << 20,
            max_message: 1 << 20,
            on_upgrade: Box::new(move |mut socket| {
                Box::pin(async move {
                    // Silent until something is scripted.
                    let script = loop {
                        let script = fake.lock().sockets.pop_front();
                        if let Some(script) = script {
                            break script;
                        }
                        tokio::select! {
                            received = socket.next() => match received {
                                Some(Ok(_)) => {}
                                _ => return,
                            },
                            () = tokio::time::sleep(Duration::from_millis(20)) => {}
                        }
                    };
                    for message in script {
                        let wants_ack = message.get("envelope_id").is_some();
                        let _ = socket.send(Frame::Text(message.to_string())).await;
                        if wants_ack
                            && let Some(Ok(Frame::Text(ack))) = socket.next().await
                            && let Ok(ack) = serde_json::from_str::<Value>(&ack)
                            && let Some(id) = ack["envelope_id"].as_str()
                        {
                            fake.lock().acks.push(id.to_owned());
                        }
                    }
                    let _ = socket.close(None).await;
                })
            }),
        }
    }
}

fn parse_form(body: &str) -> BTreeMap<String, String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (decode(name), decode(value)))
        .collect()
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => out.push(b' '),
            b'%' => {
                let hex: Vec<u8> = bytes.by_ref().take(2).collect();
                let hex = std::str::from_utf8(&hex).unwrap_or_default();
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
            }
            other => out.push(other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An event envelope for [`FakeSlack::socket`].
#[must_use]
pub fn event(id: &str, user: &str, event: &Value) -> Value {
    json!({
        "type": "events_api",
        "envelope_id": format!("env-{id}"),
        "payload": {
            "event_id": id,
            "event": event,
            "event_context": format!("context-{id}"),
            "authorizations": [{ "user_id": user }],
        },
    })
}
