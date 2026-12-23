//! Errors.

use bslackin_client::ClientError;
use bslackin_config::ConfigError;
use bslackin_hub::HubError;
use bslackin_secrets::SecretError;

/// What went wrong, for exit codes and machine-readable output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Anything else.
    Other,
    /// Bad input.
    Invalid,
    /// Not signed in, or the sign-in ended.
    Auth,
    /// The policy refused a write, or it needs confirmation.
    Policy,
    /// No such channel, person, message or file.
    NotFound,
    /// Rate limited or unreachable: worth retrying later.
    Unavailable,
}

impl ErrorKind {
    /// A stable name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Other => "error",
            Self::Invalid => "invalid",
            Self::Auth => "auth",
            Self::Policy => "policy",
            Self::NotFound => "not_found",
            Self::Unavailable => "unavailable",
        }
    }
}

/// An engine failure.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// Slack failed or refused.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The secret store failed.
    #[error(transparent)]
    Secret(#[from] SecretError),
    /// The configuration is unusable.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The team hub failed.
    #[error(transparent)]
    Hub(#[from] HubError),
    /// No usable sign-in.
    #[error("{0}")]
    NotSignedIn(String),
    /// Refused by the write policy.
    #[error("{0}")]
    Policy(String),
    /// Nothing matches.
    #[error("{0}")]
    NotFound(String),
    /// Bad input.
    #[error("{0}")]
    Invalid(String),
    /// Local I/O.
    #[error("{0}")]
    Io(String),
}

impl EngineError {
    /// The kind of failure.
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Client(e) if e.is_auth() => ErrorKind::Auth,
            Self::Client(e) if e.is_not_found() => ErrorKind::NotFound,
            Self::Client(ClientError::RateLimited { .. } | ClientError::Network(_)) => {
                ErrorKind::Unavailable
            }
            Self::Hub(HubError::Refused) | Self::NotSignedIn(_) => ErrorKind::Auth,
            Self::Hub(HubError::Unavailable(_)) => ErrorKind::Unavailable,
            Self::Policy(_) => ErrorKind::Policy,
            Self::NotFound(_) => ErrorKind::NotFound,
            Self::Hub(HubError::Address(_)) | Self::Invalid(_) => ErrorKind::Invalid,
            Self::Client(_) | Self::Hub(_) | Self::Secret(_) | Self::Config(_) | Self::Io(_) => {
                ErrorKind::Other
            }
        }
    }
}
