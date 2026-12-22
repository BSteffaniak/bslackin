//! Errors.

/// Why a Slack call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    /// Slack refused the call.
    #[error("{method}: {}", describe(code, needed.as_deref()))]
    Api {
        /// The method called.
        method: String,
        /// Slack's error code, such as `channel_not_found`.
        code: String,
        /// The missing scope, for `missing_scope`.
        needed: Option<String>,
    },
    /// Still rate limited after waiting.
    #[error("{method}: rate limited by Slack; retry in {retry_after}s")]
    RateLimited {
        /// The method called.
        method: String,
        /// Seconds to wait.
        retry_after: u64,
    },
    /// Slack could not be reached. A write may or may not have happened.
    #[error("cannot reach Slack: {0}")]
    Network(String),
    /// Slack answered something unexpected.
    #[error("unexpected answer from Slack: {0}")]
    Protocol(String),
    /// The token could not be read or refreshed.
    #[error("{0}")]
    Token(String),
    /// Writing downloaded data failed.
    #[error("{0}")]
    Local(String),
}

impl ClientError {
    /// Slack's error code, if Slack refused the call.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => Some(code),
            _ => None,
        }
    }

    /// Whether signing in again is the fix.
    #[must_use]
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::Token(_))
            || self.code().is_some_and(|code| {
                matches!(
                    code,
                    "invalid_auth"
                        | "not_authed"
                        | "account_inactive"
                        | "token_revoked"
                        | "token_expired"
                        | "invalid_refresh_token"
                )
            })
    }

    /// Whether the target does not exist, or is not visible to the user.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.code().is_some_and(|code| code.ends_with("_not_found"))
    }
}

fn describe(code: &str, needed: Option<&str>) -> String {
    match (code, needed) {
        ("missing_scope", Some(scope)) => {
            format!("the Slack app is missing the `{scope}` scope; add it and sign in again")
        }
        ("invalid_auth" | "not_authed" | "token_revoked" | "token_expired", _) => {
            format!("the sign-in is no longer valid ({code}); run `bslackin login`")
        }
        _ => code.to_owned(),
    }
}
