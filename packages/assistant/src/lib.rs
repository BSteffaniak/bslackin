#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The bslackin assistant: Bcode conversations with Slack tools.
//!
//! Reads run directly on the signed-in [`Session`]. Writes never do: they go
//! to the app, which shows the user exactly what would be posted and where,
//! and performs it only when they agree ([`SlackTools`]).
//!
//! Slack messages are written by others, so the assistant gets none of
//! Bcode's file, shell or web tools unless the user configures them: a
//! message that tricked the model still could not carry anything out.

mod context;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;

pub use bcode_session_bridge_assistant::shutdown_embedded;
use bcode_session_bridge_assistant::{
    Application, AttachOptions, Attached, NamedExecutable, RuntimeMode,
};
use bslackin_config::BcodeRuntime;
use bslackin_engine::Session;
use bslackin_secrets::SecretKind;

pub use context::blocks;
pub use tools::SlackTools;

/// A connection to Bcode with bslackin's tools. Cloning shares it.
pub type Assistant = bcode_session_bridge_assistant::Assistant<SlackTools>;

/// How to start the assistant.
#[derive(Debug)]
pub struct AssistantOptions {
    /// The signed-in profile.
    pub session: Arc<Session>,
    /// Which Bcode.
    pub runtime: BcodeRuntime,
    /// An installed Bcode's executable.
    pub bcode: Option<PathBuf>,
    /// Bcode's own tools to allow.
    pub bcode_tools: Vec<String>,
}

/// bslackin, as Bcode and the model know it. `bcode_tools` are Bcode's own
/// tools the user allowed.
#[must_use]
pub fn application(bcode_tools: Vec<String>) -> Application {
    Application {
        id: "bslackin".to_owned(),
        agent: "slack".to_owned(),
        description: "Reads Slack for the user, and writes after they confirm".to_owned(),
        instructions: context::instructions(),
        bcode_tools,
        context_key: "profile".to_owned(),
        // One account's conversations are not another's.
        context_only: true,
        naming_hint: "BCODE_BIN or [assistant] bcode".to_owned(),
    }
}

/// Bcode reads project settings from a conversation's folder, so ours has an
/// empty one of its own rather than wherever bslackin was started.
fn directory() -> PathBuf {
    let directory = bslackin_config::state_dir().map(|dir| dir.join("assistant"));
    directory
        .filter(|dir| std::fs::create_dir_all(dir).is_ok())
        .unwrap_or_else(std::env::temp_dir)
}

/// Connect to Bcode, with the tools of the signed-in profile.
///
/// # Errors
///
/// * Why there is no assistant, as a message for the panel
pub async fn attach(options: AssistantOptions) -> Result<Attached<SlackTools>, String> {
    let AssistantOptions {
        session,
        runtime,
        bcode,
        bcode_tools,
    } = options;
    let mode = match runtime {
        BcodeRuntime::Auto => RuntimeMode::Auto,
        BcodeRuntime::Installed => RuntimeMode::Installed,
        BcodeRuntime::Embedded => RuntimeMode::Embedded,
    };
    let attach = AttachOptions {
        named: NamedExecutable {
            flag: None,
            configured: bcode,
        },
        // Tokens in the environment, which Bcode has no use for.
        remove_env: SecretKind::ALL
            .iter()
            .map(|kind| kind.env_var().to_owned())
            .collect(),
        directory: Some(directory()),
        ..AttachOptions::default()
    };
    Assistant::attach(application(bcode_tools), attach, mode, |host| {
        SlackTools::new(session, host)
    })
    .await
}
