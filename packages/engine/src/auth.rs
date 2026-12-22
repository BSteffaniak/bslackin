//! Stored tokens and refreshing them.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bslackin_client::models::OAuthTokens;
use bslackin_client::{BoxFuture, ClientError, TokenSource, oauth_access};
use bslackin_secrets::{Secret, SecretKind, SecretStore};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::now;

/// Refresh this long before expiry.
const MARGIN: i64 = 300;

/// The user token as stored.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix time; absent for tokens that do not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl StoredToken {
    /// Read a stored value: our JSON, or a bare token.
    pub fn parse(value: &str) -> Self {
        serde_json::from_str(value).unwrap_or_else(|_| Self {
            access_token: value.trim().to_owned(),
            refresh_token: None,
            expires_at: None,
        })
    }

    pub fn from_oauth(tokens: OAuthTokens) -> Self {
        Self {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens.expires_in.map(|seconds| now() + seconds),
        }
    }

    pub fn to_secret(&self) -> Secret {
        Secret::new(serde_json::to_string(self).unwrap_or_default())
    }

    fn is_fresh(&self) -> bool {
        self.expires_at.is_none_or(|at| at - now() > MARGIN)
    }
}

/// The profile's token, refreshed when it is about to expire.
pub struct ProfileToken {
    pub store: Arc<dyn SecretStore>,
    pub profile: String,
    pub client_id: Option<String>,
    pub base: String,
    pub lock: PathBuf,
    pub current: Mutex<StoredToken>,
}

impl TokenSource for ProfileToken {
    fn token(&self) -> BoxFuture<'_, Result<String, ClientError>> {
        Box::pin(async move {
            let mut current = self.current.lock().await;
            if !current.is_fresh() {
                *current = self.refresh(&current).await?;
            }
            Ok(current.access_token.clone())
        })
    }
}

impl ProfileToken {
    /// Refresh under a lock shared by every bslackin process: a refresh token
    /// works once, so two processes must not both redeem it.
    async fn refresh(&self, current: &StoredToken) -> Result<StoredToken, ClientError> {
        let _lock = lock(&self.lock).await?;
        let read = |e: bslackin_secrets::SecretError| ClientError::Token(e.to_string());
        let stored = self
            .store
            .get(&self.profile, SecretKind::User)
            .map_err(read)?
            .map_or_else(|| current.clone(), |s| StoredToken::parse(s.expose()));
        if stored.is_fresh() {
            return Ok(stored);
        }
        let (Some(refresh), Some(client_id)) = (&stored.refresh_token, &self.client_id) else {
            return Err(ClientError::Token(
                "the sign-in expired and cannot be renewed; run `bslackin login`".to_owned(),
            ));
        };
        let tokens = oauth_access(
            &self.base,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", client_id),
            ],
        )
        .await?;
        let mut renewed = StoredToken::from_oauth(tokens);
        if renewed.refresh_token.is_none() {
            renewed.refresh_token = stored.refresh_token;
        }
        self.store
            .set(&self.profile, SecretKind::User, &renewed.to_secret())
            .map_err(read)?;
        Ok(renewed)
    }
}

async fn lock(path: &Path) -> Result<File, ClientError> {
    let failed = |e: std::io::Error| ClientError::Token(format!("{}: {e}", path.display()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let file = File::create(path).map_err(failed)?;
    for _ in 0..300 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(100)).await,
            Err(TryLockError::Error(e)) => return Err(failed(e)),
        }
    }
    Err(ClientError::Token(
        "another bslackin process is still renewing the sign-in".to_owned(),
    ))
}
