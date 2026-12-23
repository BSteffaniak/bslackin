#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration types for `bslackin`. Pure data: no I/O, no secrets.
//!
//! ```toml
//! default-profile = "acme"
//!
//! [profiles.acme]
//! client-id = "123.456"
//! secret-store = "keychain"
//!
//! [profiles.acme.policy]
//! read-only = false
//! channels = ["#bot-playground", "@someone"]
//! operations = ["send", "react"]
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Config {
    /// Profile used when none is named.
    pub default_profile: Option<String>,
    /// Named profiles, one per workspace and account.
    pub profiles: BTreeMap<String, Profile>,
    /// How the terminal UI looks and behaves.
    pub ui: Ui,
    /// The docked assistant.
    pub assistant: Assistant,
    /// Key bindings: scope to key to action (`[keys.global] "ctrl+k" = "switch"`).
    pub keys: BTreeMap<String, BTreeMap<String, String>>,
}

impl Config {
    /// The profile to use: the named one, else the default, else the only one.
    #[must_use]
    pub fn resolve_profile<'a>(&'a self, name: Option<&'a str>) -> Option<(&'a str, &'a Profile)> {
        let name = name.or(self.default_profile.as_deref()).or_else(|| {
            (self.profiles.len() == 1)
                .then(|| self.profiles.keys().next().map(String::as_str))
                .flatten()
        })?;
        self.profiles.get(name).map(|profile| (name, profile))
    }
}

/// `[ui]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Ui {
    /// Theme name.
    pub theme: Option<String>,
    /// Show images in terminals that can.
    pub images: bool,
    /// Mark a conversation as read when its newest message is on screen.
    pub mark_read: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            theme: None,
            images: true,
            mark_read: true,
        }
    }
}

/// `[assistant]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Assistant {
    /// Which Bcode runs conversations.
    pub runtime: BcodeRuntime,
    /// An installed Bcode's executable.
    pub bcode: Option<String>,
    /// Bcode's own tools it may also use (`web.search`, `web.fetch`). None
    /// by default: Slack messages are written by others, and a tool that
    /// reaches the network could carry them out.
    pub bcode_tools: Vec<String>,
}

/// Which Bcode runs the assistant's conversations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BcodeRuntime {
    /// The one named, else the built-in one, else an installed one.
    #[default]
    Auto,
    /// An installed one.
    Installed,
    /// The built-in one.
    Embedded,
}

/// Where a profile's tokens are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretBackend {
    /// The OS credential store.
    #[default]
    Keychain,
    /// An sshenv vault (encrypted file).
    Vault,
    /// Environment variables (read-only; CI).
    Env,
}

/// One account in one workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Profile {
    /// Workspace name (informational; set at login).
    pub team: Option<String>,
    /// Signed-in handle (informational; set at login).
    pub user: Option<String>,
    /// The Slack app's client ID. Not a secret: teammates can share it.
    pub client_id: Option<String>,
    /// The team hub that live updates come from.
    pub hub: Option<String>,
    /// Where tokens are stored.
    pub secret_store: SecretBackend,
    /// What headless callers may write.
    pub policy: Policy,
}

/// What headless callers (CLI, MCP, plugin) may write. Reads are not limited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct Policy {
    /// Refuse every write. The default.
    pub read_only: bool,
    /// Conversations that may be written to: `#name`, `@handle` or an ID.
    /// Absent allows all; an empty list allows none.
    pub channels: Option<BTreeSet<String>>,
    /// Allowed operations. Absent allows all.
    pub operations: Option<BTreeSet<WriteOp>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            read_only: true,
            channels: None,
            operations: None,
        }
    }
}

/// A kind of write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteOp {
    /// Post a message or reply.
    Send,
    /// Edit a message.
    Edit,
    /// Delete a message.
    Delete,
    /// Add or remove a reaction.
    React,
    /// Upload a file.
    Upload,
    /// Move the read cursor.
    MarkRead,
    /// Change the account's status.
    Status,
}

impl WriteOp {
    /// Every operation.
    pub const ALL: [Self; 7] = [
        Self::Send,
        Self::Edit,
        Self::Delete,
        Self::React,
        Self::Upload,
        Self::MarkRead,
        Self::Status,
    ];

    /// The name used in the configuration.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::React => "react",
            Self::Upload => "upload",
            Self::MarkRead => "mark-read",
            Self::Status => "status",
        }
    }
}

impl fmt::Display for WriteOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_read_only_unless_told_otherwise() {
        let config: Config = toml::from_str("[profiles.a]\nclient-id = \"1.2\"").unwrap();
        assert!(config.profiles["a"].policy.read_only);
        // A policy that only names channels must not switch writes on.
        let config: Config = toml::from_str("[profiles.a.policy]\nchannels = [\"#x\"]").unwrap();
        assert!(config.profiles["a"].policy.read_only);
    }

    #[test]
    fn a_misspelled_policy_key_is_an_error() {
        assert!(toml::from_str::<Config>("[profiles.a.policy]\nchanels = []").is_err());
    }

    #[test]
    fn operation_names_match_the_file_format() {
        for op in WriteOp::ALL {
            let policy: Policy =
                toml::from_str(&format!("operations = [\"{}\"]", op.name())).unwrap();
            assert_eq!(policy.operations, Some(BTreeSet::from([op])));
        }
    }
}
