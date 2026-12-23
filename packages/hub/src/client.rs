//! Talking to a hub.

use std::fmt;
use std::time::Duration;

use serde_json::{Value, json};
use switchy_http::native::{Client, WsConnectError};
use switchy_http::ws::Message;
use switchy_http_wire::{Headers, Scheme, Url};
use tokio::sync::mpsc;

use crate::{Frame, HubError, proof};

/// A hub pings more often than this; silence means the connection is dead.
const IDLE: Duration = Duration::from_secs(75);
const CONNECT: Duration = Duration::from_secs(20);
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// Where a hub is, in one spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address(Url);

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.0.scheme() == Scheme::Https {
            "https"
        } else {
            "http"
        };
        write!(
            f,
            "{scheme}://{}{}",
            self.0.authority().to_ascii_lowercase(),
            self.0.path().trim_end_matches('/')
        )
    }
}

impl Address {
    /// Parse `https://hub.example.com`. Plain HTTP is only for this computer.
    ///
    /// # Errors
    ///
    /// * [`HubError::Address`] if it is anything else
    pub fn parse(text: &str) -> Result<Self, HubError> {
        let bad = || {
            HubError::Address(format!(
                "`{text}` is not a hub's address (they look like https://hub.example.com)"
            ))
        };
        let url = Url::parse(text.trim()).map_err(|_| bad())?;
        let safe =
            url.scheme() == Scheme::Https || (url.scheme() == Scheme::Http && url.is_loopback());
        let plain = url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none();
        if safe && plain {
            Ok(Self(url))
        } else {
            Err(bad())
        }
    }

    /// The host, for people.
    #[must_use]
    pub fn host(&self) -> String {
        self.0.host_str()
    }

    fn socket(&self) -> Result<Url, HubError> {
        let mut url = Url::parse(&format!("{self}/v1/events"))
            .map_err(|e| HubError::Address(e.to_string()))?;
        let secure = url.scheme() == Scheme::Https;
        url = url.with_scheme(if secure { Scheme::Wss } else { Scheme::Ws });
        Ok(url)
    }

    async fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), HubError> {
        let response = client()?
            .post(&format!("{self}/v1/{path}"))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| HubError::Unavailable(e.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes_limited(64 * 1024)
            .await
            .map_err(|e| HubError::Unavailable(e.to_string()))?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
    }
}

fn client() -> Result<Client, HubError> {
    Client::builder()
        .user_agent(concat!("bslackin/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(CONNECT)
        .build()
        .map_err(|e| HubError::Unavailable(e.to_string()))
}

/// Pass on what the hub says until it stops. Returns why it did.
///
/// # Errors
///
/// * [`HubError::Refused`] if the hub does not accept `token`
/// * [`HubError::Unavailable`] if it cannot be reached
pub async fn follow(
    address: &Address,
    token: &str,
    frames: &mpsc::Sender<Frame>,
) -> Result<String, HubError> {
    let lost = |e: &dyn fmt::Display| HubError::Unavailable(e.to_string());
    let client = client()?;
    let url = address.socket()?;
    let mut headers = Headers::new();
    headers
        .append("Authorization", format!("Bearer {token}"))
        .map_err(|e| lost(&e))?;
    let connecting = client.websocket(&url, &[], &headers, MAX_MESSAGE, MAX_MESSAGE);
    let (mut socket, _) = tokio::time::timeout(CONNECT, connecting)
        .await
        .map_err(|_| lost(&"it did not answer in time"))?
        .map_err(|e| match e {
            WsConnectError::Rejected(401) => HubError::Refused,
            other => lost(&other),
        })?;
    loop {
        let received = tokio::select! {
            () = frames.closed() => return Ok(String::new()),
            received = tokio::time::timeout(IDLE, socket.next()) => received,
        };
        let Ok(message) = received else {
            return Ok("the hub went quiet".to_owned());
        };
        match message {
            None | Some(Ok(Message::Close(_))) => return Ok("the hub closed".to_owned()),
            Some(Err(e)) => return Err(lost(&e)),
            Some(Ok(Message::Ping(data))) => {
                socket
                    .send(Message::Pong(data))
                    .await
                    .map_err(|e| lost(&e))?;
            }
            // A newer hub may say more than this version knows.
            Some(Ok(Message::Text(text))) => {
                if let Ok(frame) = serde_json::from_str(&text)
                    && frames.send(frame).await.is_err()
                {
                    return Ok(String::new());
                }
            }
            Some(Ok(_)) => {}
        }
    }
}

/// A computer being connected to a hub.
#[derive(Clone)]
pub struct Joining {
    address: Address,
    claim: String,
    code: String,
}

impl fmt::Debug for Joining {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Joining")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Joining {
    /// Ask to join.
    ///
    /// # Errors
    ///
    /// * [`HubError::Unavailable`] if the hub cannot be reached
    pub async fn start(address: &Address) -> Result<Self, HubError> {
        let (status, answer) = address.post("join", &json!({})).await?;
        match (status, answer["claim"].as_str(), answer["nonce"].as_str()) {
            (200, Some(claim), Some(nonce)) => Ok(Self {
                address: address.clone(),
                claim: claim.to_owned(),
                code: proof(address, nonce),
            }),
            _ => Err(HubError::Unavailable(format!(
                "it answered with status {status}"
            ))),
        }
    }

    /// The code the joining person must post to Slack.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Wait until the hub has seen the code. Returns this computer's token
    /// and the ID of the person the hub takes it for.
    ///
    /// # Errors
    ///
    /// * [`HubError::Unavailable`] if it does not see it in time
    pub async fn finish(&self) -> Result<(String, String), HubError> {
        for _ in 0..60 {
            let (status, answer) = self
                .address
                .post("claim", &json!({ "claim": self.claim }))
                .await?;
            match (status, answer["token"].as_str(), answer["user"].as_str()) {
                (200, Some(token), Some(user)) => return Ok((token.to_owned(), user.to_owned())),
                (202, ..) => tokio::time::sleep(Duration::from_millis(500)).await,
                _ => {
                    return Err(HubError::Unavailable(format!(
                        "it answered with status {status}"
                    )));
                }
            }
        }
        Err(HubError::Unavailable(
            "it did not see the code in Slack in time; is it running with this app's token?"
                .to_owned(),
        ))
    }
}
