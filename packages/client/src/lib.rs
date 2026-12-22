#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Slack's Web API and Socket Mode, over `switchy_http`.
//!
//! [`SlackClient`] calls methods with a user token and waits out rate limits.
//! [`socket::listen`] streams live events with an app-level token.

mod api;
mod error;
mod http;
pub mod socket;
#[cfg(feature = "testing")]
pub mod testing;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use api::{HistoryQuery, NewMessage, SearchPage, Upload, authorize_url, oauth_access};
pub use bslackin_client_models as models;
pub use error::ClientError;
use http::Http;

/// Slack's API root.
pub const SLACK_API: &str = "https://slack.com/api";

/// A boxed future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Supplies the user token for each request, refreshing it when needed.
pub trait TokenSource: Send + Sync {
    /// A token that is valid now.
    fn token(&self) -> BoxFuture<'_, Result<String, ClientError>>;
}

/// A token that never changes.
#[derive(Clone)]
pub struct StaticToken(String);

impl StaticToken {
    /// Wrap a token.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }
}

impl std::fmt::Debug for StaticToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StaticToken(<redacted>)")
    }
}

impl TokenSource for StaticToken {
    fn token(&self) -> BoxFuture<'_, Result<String, ClientError>> {
        let token = self.0.clone();
        Box::pin(async move { Ok(token) })
    }
}

/// A Slack Web API client. Cloning shares connections.
#[derive(Clone)]
pub struct SlackClient {
    http: Http,
    tokens: Arc<dyn TokenSource>,
}

impl std::fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackClient")
            .field("http", &self.http)
            .finish_non_exhaustive()
    }
}

impl SlackClient {
    /// A client for the API at `base` (normally [`SLACK_API`]).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Network`] if TLS cannot be set up
    pub fn new(base: &str, tokens: Arc<dyn TokenSource>) -> Result<Self, ClientError> {
        Ok(Self {
            http: Http::new(base)?,
            tokens,
        })
    }
}
