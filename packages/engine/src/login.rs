//! Signing in: the Slack app's manifest and browser sign-in with PKCE.
//!
//! Every workspace uses its own internal app. Slack limits apps distributed
//! outside its marketplace to one history request a minute, so bslackin does
//! not ship a shared one. The client ID is not a secret; PKCE replaces the
//! client secret, so teammates only need the ID.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bslackin_client::models::Identity;
use bslackin_client::{SlackClient, StaticToken, authorize_url, oauth_access};
use bslackin_config::Profile;
use bslackin_secrets::{Secret, SecretKind, SecretStore};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use crate::auth::StoredToken;
use crate::session::key;
use crate::{EngineError, Paths};

/// Where the browser returns. The port is fixed because Slack compares the
/// whole address with the app's.
const PORT: u16 = 17653;
/// The redirect address in the app's settings.
pub const REDIRECT: &str = "http://localhost:17653/callback";

/// What bslackin asks for, all on behalf of the user.
pub const SCOPES: &[&str] = &[
    "channels:history",
    "channels:read",
    "channels:write",
    "chat:write",
    "emoji:read",
    "files:read",
    "files:write",
    "groups:history",
    "groups:read",
    "groups:write",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "mpim:read",
    "mpim:write",
    "reactions:read",
    "reactions:write",
    "search:read",
    "users.profile:write",
    "users:read",
];

/// Events streamed over Socket Mode.
const EVENTS: &[&str] = &[
    "message.channels",
    "message.groups",
    "message.im",
    "message.mpim",
    "reaction_added",
    "reaction_removed",
];

/// The Slack app's manifest, as JSON.
#[must_use]
pub fn manifest() -> String {
    json!({
        "display_information": {
            "name": "bslackin",
            "description": "Slack from the terminal",
        },
        "oauth_config": {
            "redirect_urls": [REDIRECT],
            "scopes": { "user": SCOPES },
            "pkce_enabled": true,
        },
        "settings": {
            "event_subscriptions": { "user_events": EVENTS },
            "org_deploy_enabled": false,
            "socket_mode_enabled": true,
            "token_rotation_enabled": false,
        },
    })
    .to_string()
}

/// Slack's create-app page with the manifest filled in.
#[must_use]
pub fn create_app_url() -> String {
    let query = authorize_url(&[("new_app", "1"), ("manifest_json", &manifest())]);
    let (_, query) = query.split_once('?').unwrap_or_default();
    format!("https://api.slack.com/apps?{query}")
}

/// Whether `text` looks like a client ID (`123.456`).
#[must_use]
pub fn is_client_id(text: &str) -> bool {
    crate::target::is_ts(text)
}

/// Whether something copied is surely a client ID, not another number.
#[must_use]
pub fn is_copied_client_id(text: &str) -> bool {
    is_client_id(text)
        && text
            .split('.')
            .all(|part| part.len() >= 8 && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `text` looks like an app-level token.
#[must_use]
pub fn is_app_token(text: &str) -> bool {
    text.starts_with("xapp-")
        && text.len() > 20
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// One browser sign-in.
pub struct SignIn {
    client_id: String,
    verifier: String,
    state: String,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

fn random() -> Result<String, EngineError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| EngineError::Io(format!("no secure random numbers: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

impl SignIn {
    /// Prepare a sign-in to the app `client_id`.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Io`] if the system has no secure random numbers
    pub fn new(client_id: &str) -> Result<Self, EngineError> {
        Ok(Self {
            client_id: client_id.to_owned(),
            verifier: random()?,
            state: random()?,
        })
    }

    /// The page to open.
    #[must_use]
    pub fn url(&self) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        authorize_url(&[
            ("client_id", &self.client_id),
            ("scope", ""),
            ("user_scope", &SCOPES.join(",")),
            ("redirect_uri", REDIRECT),
            ("state", &self.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
    }

    /// The code in the address the browser returned to.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if it is not from this sign-in
    /// * [`EngineError::NotSignedIn`] if the user or an admin declined
    pub fn code(&self, address: &str) -> Result<String, EngineError> {
        let query = address.split_once('?').map_or("", |(_, q)| q);
        let query = query.split('#').next().unwrap_or(query);
        let get = |name: &str| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find_map(|(key, value)| (key == name).then_some(value))
        };
        if get("state") != Some(&self.state) {
            return Err(EngineError::Invalid(
                "that address is not from this sign-in; start again".to_owned(),
            ));
        }
        if let Some(error) = get("error") {
            return Err(EngineError::NotSignedIn(format!("Slack declined: {error}")));
        }
        get("code")
            .filter(|code| !code.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| EngineError::Invalid("the address has no code".to_owned()))
    }

    /// Exchange the code for tokens.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn finish(&self, base: &str, code: &str) -> Result<Tokens, EngineError> {
        let tokens = oauth_access(
            base,
            &[
                ("client_id", &self.client_id),
                ("code", code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await?;
        let app_id = tokens.app_id.clone();
        Ok(Tokens {
            token: StoredToken::from_oauth(tokens),
            app_id,
        })
    }
}

/// Tokens from a sign-in, not yet saved.
#[derive(Clone)]
pub struct Tokens {
    token: StoredToken,
    app_id: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens(<redacted>)")
    }
}

impl Tokens {
    /// A token copied from the app's settings page.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if it is not a user token
    pub fn pasted(token: &str) -> Result<Self, EngineError> {
        let token = token.trim();
        if token.starts_with("xoxp-") || token.starts_with("xoxe.xoxp-") {
            Ok(Self {
                token: StoredToken::parse(token),
                app_id: None,
            })
        } else {
            Err(EngineError::Invalid(
                "that is not a User OAuth Token (they start with xoxp-)".to_owned(),
            ))
        }
    }

    /// The app they were issued to, when Slack said.
    #[must_use]
    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// Ask Slack whose they are, which also proves they work.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack refuses them
    pub async fn identity(&self, base: &str) -> Result<Identity, EngineError> {
        let token = StaticToken::new(self.token.access_token.clone());
        Ok(SlackClient::new(base, Arc::new(token))?.identity().await?)
    }

    /// Save them for `profile` and forget the previous account's cache.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Secret`] if the store fails
    pub fn save(
        &self,
        store: &dyn SecretStore,
        profile: &str,
        paths: &Paths,
    ) -> Result<(), EngineError> {
        store.set(profile, SecretKind::User, &self.token.to_secret())?;
        let _ = std::fs::remove_file(paths.directory(&key(profile)));
        Ok(())
    }
}

/// Where to generate an app-level token: the app's settings, or the list of
/// apps when the app is not known.
#[must_use]
pub fn app_settings_url(app_id: Option<&str>) -> String {
    let known = app_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()));
    known.map_or_else(
        || "https://api.slack.com/apps".to_owned(),
        |id| format!("https://api.slack.com/apps/{id}/general"),
    )
}

/// Save an app-level token once Slack has accepted it.
///
/// # Errors
///
/// * [`EngineError::Invalid`] if it is not one
/// * [`EngineError::Client`] if Slack refuses it
/// * [`EngineError::Secret`] if the store fails
pub async fn save_app_token(
    base: &str,
    store: &dyn SecretStore,
    profile: &str,
    token: &str,
) -> Result<(), EngineError> {
    let token = token.trim();
    if !token.starts_with("xapp-") {
        return Err(EngineError::Invalid(
            "that is not an app-level token (they start with xapp-)".to_owned(),
        ));
    }
    bslackin_client::socket::check(base, token).await?;
    Ok(store.set(profile, SecretKind::App, &Secret::new(token))?)
}

/// Remove a profile's tokens and cache.
///
/// # Errors
///
/// * [`EngineError::Secret`] if the store fails
pub fn forget(name: &str, profile: &Profile, paths: &Paths) -> Result<(), EngineError> {
    if profile.secret_store != bslackin_config::SecretBackend::Env {
        bslackin_secrets::open(profile.secret_store, &paths.config).delete_profile(name)?;
    }
    let _ = std::fs::remove_file(paths.directory(&key(name)));
    Ok(())
}

/// Waits for the browser to return. Listens on this machine only.
#[derive(Debug)]
pub struct Callback {
    listeners: Vec<TcpListener>,
}

impl Callback {
    /// Start listening.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Io`] if the port is taken
    pub async fn listen() -> Result<Self, EngineError> {
        // Browsers may resolve `localhost` to either address.
        let mut listeners = Vec::new();
        let mut failure = None;
        for address in ["127.0.0.1", "::1"] {
            match TcpListener::bind((address, PORT)).await {
                Ok(listener) => listeners.push(listener),
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => failure = Some(e),
                Err(e) => log::info!("not listening on {address}: {e}"),
            }
        }
        if listeners.is_empty() || failure.is_some() {
            return Err(EngineError::Io(format!(
                "cannot listen on port {PORT} (is another `bslackin login` running?); \
                 use --no-browser"
            )));
        }
        Ok(Self { listeners })
    }

    /// Wait for the browser and answer it; returns the code.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Io`] after five minutes
    /// * As [`SignIn::code`]
    pub async fn wait(self, sign_in: &SignIn) -> Result<String, EngineError> {
        let mut listeners = self.listeners.into_iter();
        let (first, second) = (listeners.next(), listeners.next());
        let accept = |listener: Option<TcpListener>| async move {
            let Some(listener) = listener else {
                return std::future::pending().await;
            };
            loop {
                if let Ok((stream, _)) = listener.accept().await
                    && let Some(code) = answer(stream, sign_in).await
                {
                    return code;
                }
            }
        };
        tokio::select! {
            code = accept(first) => code,
            code = accept(second) => code,
            () = tokio::time::sleep(Duration::from_secs(300)) => Err(EngineError::Io(
                "no answer from the browser after five minutes".to_owned(),
            )),
        }
    }
}

/// Answer one request. `None` if it was not this sign-in's callback: other
/// pages can reach this port, and must not be able to end the wait.
async fn answer(mut stream: TcpStream, sign_in: &SignIn) -> Option<Result<String, EngineError>> {
    let mut request = Vec::new();
    let read = async {
        let mut chunk = [0; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 32 * 1024 {
            match stream.read(&mut chunk).await {
                Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                _ => break,
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await;
    let request = String::from_utf8_lossy(&request);
    let path = request.strip_prefix("GET ")?.split(' ').next()?;
    let result = if path.starts_with("/callback?") {
        Some(sign_in.code(path)).filter(|r| !matches!(r, Err(EngineError::Invalid(_))))
    } else {
        None
    };
    let (status, text) = match &result {
        Some(Ok(_)) => ("200 OK", "Signed in to bslackin. You can close this tab."),
        Some(Err(_)) => ("200 OK", "Slack declined the sign-in. See the terminal."),
        None => ("404 Not Found", "Not found."),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_url_carries_the_challenge_not_the_verifier() {
        let sign_in = SignIn::new("12.34").unwrap();
        let url = sign_in.url();
        assert!(url.starts_with("https://slack.com/oauth/v2/authorize?client_id=12.34&"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(!url.contains(&sign_in.verifier));
        // Slack's documented example pair.
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(b"secretpassword")),
            "ldMBaaWcQYtSATMV_IG8mf3wp7A6EW80arYoSW80ntU"
        );
    }

    #[test]
    fn only_this_sign_ins_answer_is_accepted() {
        let sign_in = SignIn::new("12.34").unwrap();
        let state = &sign_in.state;
        let good = format!("{REDIRECT}?code=abc&state={state}");
        assert_eq!(sign_in.code(&good).unwrap(), "abc");
        assert!(
            sign_in
                .code(&format!("{REDIRECT}?code=abc&state=x"))
                .is_err()
        );
        assert!(sign_in.code(&format!("{REDIRECT}?code=abc")).is_err());
        let declined = sign_in.code(&format!("{REDIRECT}?error=access_denied&state={state}"));
        assert!(matches!(declined, Err(EngineError::NotSignedIn(_))));
    }

    #[test]
    fn the_app_link_contains_the_manifest() {
        let url = create_app_url();
        assert!(url.starts_with("https://api.slack.com/apps?new_app=1&manifest_json=%7B"));
        assert!(!url.contains(' '));
    }

    #[test]
    fn only_user_tokens_can_be_pasted() {
        assert!(Tokens::pasted(" xoxp-1 ").is_ok());
        assert!(Tokens::pasted("xoxb-1").is_err());
    }
}
