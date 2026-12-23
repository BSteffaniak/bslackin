#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! One live connection to Slack, shared.
//!
//! Slack gives each event to only one of an app's connections, so a single
//! [`Hub`] holds the connection and passes events on over `WebSocket`s:
//!
//! * A *local* hub serves the other bslackin processes of the same person on
//!   the same computer. It sends whole events.
//! * A *team* hub runs on a server for everyone who signed in to the app. It
//!   sends each person only [`Notice`]s (which message changed, not what it
//!   says) about conversations Slack says they may see. bslackin then reads
//!   the message with the person's own token.
//!
//! Slack sends a team hub the text of messages. The hub keeps it in memory only
//! long enough to make the notice.
//!
//! A team hub never receives anyone's Slack token. To connect a computer, the
//! person's bslackin posts a one-time code to a direct message, and Slack's
//! event about it tells the hub who that was. See [`proof`].

mod client;
mod devices;
mod server;
mod wire;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};

pub use client::{Address, Joining, follow};
pub use devices::write_private;
pub use devices::{Device, Devices};
pub use server::{Hub, Subscriber};
pub use wire::{Frame, Kind, Notice};

/// A hub failure.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    /// Slack refused the app-level token, or could not be reached.
    #[error(transparent)]
    Slack(#[from] bslackin_client::ClientError),
    /// The address is not usable.
    #[error("{0}")]
    Address(String),
    /// The hub no longer knows this computer.
    #[error("the hub does not know this computer; run `bslackin hub connect` again")]
    Refused,
    /// The hub cannot be reached or answered nonsense.
    #[error("the hub: {0}")]
    Unavailable(String),
    /// Local files or sockets.
    #[error("{0}")]
    Io(String),
}

/// 256 random bits as text.
///
/// # Errors
///
/// * [`HubError::Io`] if the system has no secure random numbers
pub fn random() -> Result<String, HubError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| HubError::Io(format!("no secure random numbers: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The code to post to prove who is joining the hub at `address`.
///
/// It covers the address the joining computer used, so a hostile hub cannot
/// pass on another hub's nonce and be let in there as its victim.
#[must_use]
pub fn proof(address: &Address, nonce: &str) -> String {
    hash(&format!("bslackin hub\0{address}\0{nonce}"))
}

fn hash(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}
