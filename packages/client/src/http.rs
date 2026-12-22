//! Requests to Slack: encoding, rate limits, and where tokens may go.

use std::time::Duration;

use serde_json::Value;
use switchy_http::native::{Client, Error, Response};
use switchy_http_wire::{Scheme, Url};

use crate::ClientError;

/// Longest single wait for a rate limit.
const MAX_WAIT: u64 = 60;
/// Attempts per call, including the first.
const ATTEMPTS: u32 = 4;
/// Largest API answer read.
const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Http {
    pub client: Client,
    base: String,
}

impl Http {
    pub fn new(base: &str) -> Result<Self, ClientError> {
        let client = Client::builder()
            .user_agent(concat!("bslackin/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| network(&e))?;
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// Whether this client talks to plain-HTTP Slack (tests only).
    pub fn insecure(&self) -> bool {
        self.base.starts_with("http://")
    }

    /// Call `method` with form arguments, waiting out rate limits.
    ///
    /// Only rate-limited calls are repeated: Slack did not process those. A
    /// call that failed on the network is not, since a write may have landed.
    pub async fn call(
        &self,
        method: &str,
        token: Option<&str>,
        args: &[(&str, &str)],
    ) -> Result<Value, ClientError> {
        let body = form(args);
        let mut attempt = 1;
        loop {
            let mut request = self
                .client
                .post(&format!("{}/{method}", self.base))
                .header(
                    "Content-Type",
                    "application/x-www-form-urlencoded; charset=utf-8",
                )
                .body(body.clone());
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let response = request.send().await.map_err(|e| network(&e))?;
            if response.status() == 429 {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(5);
                if attempt >= ATTEMPTS || retry_after > MAX_WAIT {
                    return Err(ClientError::RateLimited {
                        method: method.to_owned(),
                        retry_after,
                    });
                }
                log::info!("{method}: rate limited, waiting {retry_after}s");
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(retry_after)).await;
                continue;
            }
            return answer(method, response).await;
        }
    }

    /// Download a file. The token is only ever sent to Slack.
    pub async fn download(&self, url: &str, token: &str) -> Result<Response, ClientError> {
        let parsed = Url::parse(url).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let own = Url::parse(&self.base).is_ok_and(|base| base.same_origin(&parsed));
        let host = parsed.host_str().to_ascii_lowercase();
        let slack = parsed.scheme() == Scheme::Https
            && (host == "slack.com" || host.ends_with(".slack.com"));
        if !(own || slack) {
            return Err(ClientError::Protocol(format!(
                "refusing to send the Slack token to {host}: the file is hosted elsewhere"
            )));
        }
        let response = self
            .client
            .request_to("GET", parsed)
            .bearer_auth(token)
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| network(&e))?;
        if response.status() != 200 {
            return Err(ClientError::Protocol(format!(
                "the download answered with status {}",
                response.status()
            )));
        }
        // Without file access Slack serves its sign-in page with status 200.
        let html = response
            .headers()
            .get("content-type")
            .is_some_and(|t| t.starts_with("text/html"));
        if html && !url.to_ascii_lowercase().contains(".htm") {
            return Err(ClientError::Protocol(
                "Slack served a web page instead of the file (is `files:read` granted?)".to_owned(),
            ));
        }
        Ok(response)
    }

    /// Send bytes to an upload URL from Slack (which carries its own ticket).
    pub async fn upload(&self, url: &str, bytes: Vec<u8>) -> Result<(), ClientError> {
        if !url.starts_with("https://") && !self.insecure() {
            return Err(ClientError::Protocol("insecure upload URL".to_owned()));
        }
        let response = self
            .client
            .post(url)
            .header("Content-Type", "application/octet-stream")
            .body(bytes)
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| network(&e))?;
        if response.status() == 200 {
            Ok(())
        } else {
            Err(ClientError::Protocol(format!(
                "the upload answered with status {}",
                response.status()
            )))
        }
    }
}

async fn answer(method: &str, response: Response) -> Result<Value, ClientError> {
    let status = response.status();
    let bytes = response
        .bytes_limited(MAX_BODY)
        .await
        .map_err(|e| network(&e))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ClientError::Protocol(format!("{method} answered with status {status}")))?;
    if value["ok"] == true {
        return Ok(value);
    }
    Err(ClientError::Api {
        method: method.to_owned(),
        code: value["error"]
            .as_str()
            .unwrap_or("unknown_error")
            .to_owned(),
        needed: value["needed"].as_str().map(str::to_owned),
    })
}

pub fn network(error: &Error) -> ClientError {
    ClientError::Network(error.to_string())
}

/// `application/x-www-form-urlencoded`.
pub fn form(args: &[(&str, &str)]) -> String {
    let mut url = Url::parse("http://form/").expect("a constant URL");
    for (name, value) in args {
        url.append_query_pair(name, value);
    }
    url.query().unwrap_or_default().to_owned()
}
