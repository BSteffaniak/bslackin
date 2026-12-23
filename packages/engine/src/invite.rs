//! Join codes: all a teammate needs to sign in, in one word.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bslackin_hub::Address;
use serde::{Deserialize, Serialize};

use crate::{EngineError, login};

/// What a join code says. None of it is secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    /// The Slack app to sign in to.
    pub client_id: String,
    /// The team's hub, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<String>,
}

impl Invite {
    /// The code.
    #[must_use]
    pub fn code(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).unwrap_or_default())
    }

    /// Read a code.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if it is not one
    pub fn parse(code: &str) -> Result<Self, EngineError> {
        let read = || {
            let bytes = URL_SAFE_NO_PAD.decode(code.trim()).ok()?;
            let invite: Self = serde_json::from_slice(&bytes).ok()?;
            let hub = invite.hub.as_deref().map(Address::parse).transpose().ok()?;
            login::is_client_id(&invite.client_id).then(|| Self {
                client_id: invite.client_id,
                hub: hub.map(|hub| hub.to_string()),
            })
        };
        read().ok_or_else(|| {
            EngineError::Invalid(
                "that is not a join code; ask a teammate to run `bslackin invite`".to_owned(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Invite;

    #[test]
    fn codes_survive_being_sent_and_bad_ones_are_refused() {
        let mut invite = Invite {
            client_id: "123.456".to_owned(),
            hub: Some("https://hub.example.com".to_owned()),
        };
        let code = invite.code();
        assert!(!code.contains(['=', '+', '/', ' ']));
        assert_eq!(Invite::parse(&format!(" {code}\n")).unwrap(), invite);
        invite.hub = None;
        assert_eq!(Invite::parse(&invite.code()).unwrap(), invite);
        invite.hub = Some("http://hub.example.com".to_owned());
        assert!(Invite::parse(&invite.code()).is_err(), "not encrypted");
        assert!(Invite::parse("hello").is_err());
    }
}
