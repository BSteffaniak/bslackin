#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The bslackin assistant: Bcode conversations with Slack tools.
//!
//! Reads run directly on the signed-in [`Session`]. Writes never do: they go
//! to the app, which shows the user exactly what would be posted and where,
//! and performs it only when they agree ([`tools`]).
//!
//! Slack messages are written by others, so the assistant gets none of
//! Bcode's file, shell or web tools unless the user configures them: a
//! message that tricked the model still could not carry anything out.

pub mod bridge;
mod context;
pub mod tools;
mod transcript;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use bslackin_assistant_models::{AssistantEvent, ConversationSummary, ModelChoice, TurnContext};
use bslackin_config::BcodeRuntime;
use bslackin_engine::Session;
use bslackin_secrets::SecretKind;
use tokio::sync::mpsc;

use crate::bridge::{ActiveRuntime, AttachOptions, Attached, NamedExecutable};
use crate::tools::ToolEnv;

pub use bridge::{embedded_available, shutdown_embedded};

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

/// Errors from the assistant.
#[derive(Debug, thiserror::Error)]
pub enum AssistantError {
    /// Bcode refused or the bridge is gone.
    #[error("{message}")]
    Bcode {
        /// Bcode's stable code, or `bridge` for transport failures.
        code: String,
        /// What went wrong.
        message: String,
    },
}

impl From<bcode_session_bridge::BridgeClientError> for AssistantError {
    fn from(error: bcode_session_bridge::BridgeClientError) -> Self {
        Self::Bcode {
            code: error.code().unwrap_or("bridge").to_owned(),
            message: error.to_string(),
        }
    }
}

/// Tokens in the environment, which Bcode has no use for.
fn private_env() -> BTreeSet<String> {
    SecretKind::ALL
        .iter()
        .map(|kind| kind.env_var().to_owned())
        .collect()
}

/// Bcode reads project settings from a conversation's folder, so ours has an
/// empty one of its own rather than wherever bslackin was started.
fn directory() -> PathBuf {
    let directory = bslackin_config::state_dir().map(|dir| dir.join("assistant"));
    directory
        .filter(|dir| std::fs::create_dir_all(dir).is_ok())
        .unwrap_or_else(std::env::temp_dir)
}

#[derive(Debug, Default)]
struct State {
    session_id: Option<String>,
    observation: Option<String>,
}

#[derive(Debug)]
struct Inner {
    bridge: Attached,
    tools: ToolEnv,
    events: mpsc::UnboundedSender<AssistantEvent>,
    state: Mutex<State>,
    directory: PathBuf,
    runtime: String,
}

/// A connection to Bcode with bslackin's tools. Cloning shares it.
#[derive(Debug, Clone)]
pub struct Assistant {
    inner: Arc<Inner>,
}

impl Assistant {
    /// Attach to Bcode, register bslackin's tools and profile, and start
    /// serving. The first event is [`AssistantEvent::Ready`]; later ones
    /// carry transcripts of the open conversation, tools' host requests,
    /// and [`AssistantEvent::Unavailable`] when the bridge closes.
    ///
    /// Must run inside a tokio runtime (multi-threaded for the embedded
    /// Bcode).
    ///
    /// # Errors
    ///
    /// * Why Bcode could not be attached (not installed, too old, failed to
    ///   start) or refused bslackin's tools, as a message for the panel
    pub async fn attach(
        options: AssistantOptions,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        let directory = directory();
        let attach_options = AttachOptions {
            named: NamedExecutable {
                flag: None,
                configured: options.bcode,
            },
            remove_env: private_env(),
            directory: Some(directory.clone()),
            ..AttachOptions::default()
        };
        let (bridge, bridge_events) = bridge::attach(attach_options, options.runtime)
            .await
            .map_err(|error| error.to_string())?;
        let bridge = bridge.with_bcode_tools(options.bcode_tools);
        Self::start(bridge, bridge_events, options.session, directory).await
    }

    /// Serve over an already attached bridge (one bslackin connected itself, or
    /// a scripted one in tests).
    ///
    /// # Errors
    ///
    /// * Why Bcode refused bslackin's tools
    pub async fn start(
        bridge: Attached,
        bridge_events: bcode_session_bridge::BridgeEvents,
        session: Arc<Session>,
        directory: PathBuf,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        bridge.register().await.map_err(|error| error.to_string())?;
        let models = bridge.models().await.unwrap_or_else(|error| {
            log::warn!("assistant: could not list models: {error}");
            Vec::new()
        });
        let (events, receiver) = mpsc::unbounded_channel();
        let runtime = runtime_label(&bridge);
        let tools = ToolEnv::new(session, events.clone());
        let inner = Arc::new(Inner {
            bridge: bridge.clone(),
            tools: tools.clone(),
            events: events.clone(),
            state: Mutex::new(State::default()),
            directory,
            runtime: runtime.clone(),
        });
        let (served, served_events) = mpsc::unbounded_channel();
        tokio::spawn(async move { bridge.serve(bridge_events, tools, served).await });
        tokio::spawn(pump(Arc::downgrade(&inner), served_events));
        let _ = events.send(AssistantEvent::Ready { runtime, models });
        Ok((Self { inner }, receiver))
    }

    /// Which Bcode serves (`embedded · bcode 1.2.3`).
    #[must_use]
    pub fn runtime(&self) -> &str {
        &self.inner.runtime
    }

    /// The open conversation, if any.
    #[must_use]
    pub fn session_id(&self) -> Option<String> {
        lock(&self.inner.state).session_id.clone()
    }

    /// Start a new conversation and observe it.
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses or the bridge is gone
    pub async fn new_conversation(&self) -> Result<String, String> {
        let session = self
            .inner
            .bridge
            .create_conversation(
                Some(self.inner.tools.session().profile()),
                &self.inner.directory,
            )
            .await
            .map_err(|e| e.to_string())?;
        self.observe(&session.id).await?;
        Ok(session.id)
    }

    /// Open a saved conversation (claiming it for bslackin's tools) and observe
    /// it.
    ///
    /// # Errors
    ///
    /// * Bcode's message when the session or the bridge is gone
    pub async fn open_conversation(&self, session_id: &str) -> Result<(), String> {
        self.inner
            .bridge
            .claim(session_id)
            .await
            .map_err(|e| e.to_string())?;
        self.observe(session_id).await
    }

    async fn observe(&self, session_id: &str) -> Result<(), String> {
        let previous = {
            let mut state = lock(&self.inner.state);
            state.session_id = Some(session_id.to_owned());
            state.observation.take()
        };
        if let Some(previous) = previous {
            let _ = self.inner.bridge.stop_observing(&previous).await;
        }
        let observation = self
            .inner
            .bridge
            .observe(session_id)
            .await
            .map_err(|e| e.to_string())?;
        {
            let mut state = lock(&self.inner.state);
            if state.session_id.as_deref() == Some(session_id) {
                state.observation = Some(observation);
            }
        }
        Ok(())
    }

    /// bslackin's saved conversations, newest first; also sent as
    /// [`AssistantEvent::Conversations`].
    ///
    /// # Errors
    ///
    /// * Bcode's message when listing fails
    pub async fn list_conversations(&self) -> Result<Vec<ConversationSummary>, String> {
        let list = self
            .inner
            .bridge
            .list_conversations(self.inner.tools.session().profile())
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .inner
            .events
            .send(AssistantEvent::Conversations(list.clone()));
        Ok(list)
    }

    /// Send a message (starting a conversation when none is open) with the
    /// screen and focus as context, with `model` and reasoning `effort`
    /// (Bcode's defaults when `None`). Returns the turn id.
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses the turn or the bridge is gone
    pub async fn submit(
        &self,
        text: &str,
        context: &TurnContext,
        model: Option<&ModelChoice>,
        effort: Option<&str>,
    ) -> Result<String, String> {
        let session_id = match self.session_id() {
            Some(id) => id,
            None => self.new_conversation().await?,
        };
        self.inner
            .bridge
            .submit(&session_id, text, context::blocks(context), model, effort)
            .await
            .map_err(|e| e.to_string())
    }

    /// Delete a saved conversation (closing it when it is open), then send
    /// the remaining ones as [`AssistantEvent::Conversations`].
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses or the bridge is gone
    pub async fn delete_conversation(&self, session_id: &str) -> Result<(), String> {
        let observation = {
            let mut state = lock(&self.inner.state);
            if state.session_id.as_deref() == Some(session_id) {
                state.session_id = None;
                state.observation.take()
            } else {
                None
            }
        };
        if let Some(observation) = observation {
            let _ = self.inner.bridge.stop_observing(&observation).await;
        }
        self.inner
            .bridge
            .delete(session_id)
            .await
            .map_err(|e| e.to_string())?;
        self.list_conversations().await.map(|_| ())
    }

    /// Cancel the open conversation's running turn.
    ///
    /// # Errors
    ///
    /// * When no conversation is open, or Bcode refuses
    pub async fn cancel_turn(&self) -> Result<(), String> {
        let session_id = self.require_session()?;
        self.inner
            .bridge
            .cancel_turn(&session_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Answer a Bcode permission prompt; `remember` stores the answer as a
    /// Bcode rule ("always"/"never").
    ///
    /// # Errors
    ///
    /// * When it was already answered or the bridge is gone
    pub async fn resolve_permission(
        &self,
        request_id: &str,
        approve: bool,
        remember: bool,
    ) -> Result<(), String> {
        self.inner
            .bridge
            .resolve_permission(request_id, approve, remember)
            .await
            .map_err(|e| e.to_string())
    }

    /// The models Bcode offers now.
    ///
    /// # Errors
    ///
    /// * When the bridge is gone
    pub async fn models(&self) -> Result<Vec<ModelChoice>, String> {
        self.inner.bridge.models().await.map_err(|e| e.to_string())
    }

    /// Close the bridge (running turns go on in Bcode).
    pub async fn close(&self) {
        self.inner.bridge.close().await;
    }

    fn require_session(&self) -> Result<String, String> {
        self.session_id()
            .ok_or_else(|| "no conversation is open".to_owned())
    }
}

fn runtime_label(bridge: &Attached) -> String {
    let runtime = match bridge.runtime() {
        ActiveRuntime::Embedded => "embedded".to_owned(),
        ActiveRuntime::Installed { executable } => format!("installed ({})", executable.display()),
        ActiveRuntime::External => "external".to_owned(),
    };
    format!("{runtime} · bcode {}", bridge.hello().bcode_version)
}

/// Turn bridge reports into app events.
async fn pump(inner: Weak<Inner>, mut served: mpsc::UnboundedReceiver<bridge::Served>) {
    while let Some(event) = served.recv().await {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let assistant = Assistant { inner };
        let event = match event {
            bridge::Served::Observation { view, .. } => {
                if assistant.session_id().as_deref() != Some(view.session_id.as_str()) {
                    continue;
                }
                AssistantEvent::Transcript(transcript::project(&view))
            }
            bridge::Served::ObservationEnded {
                observation_id,
                reason,
            } => {
                let current = {
                    let state = lock(&assistant.inner.state);
                    (state.observation.as_deref() == Some(observation_id.as_str()))
                        .then(|| state.session_id.clone())
                        .flatten()
                };
                let Some(session_id) = current else { continue };
                // Observe again in the background; the bridge keeps serving.
                let again = assistant;
                tokio::spawn(async move {
                    if let Err(error) = again.observe(&session_id).await {
                        let _ = again.inner.events.send(AssistantEvent::Error(format!(
                            "lost the conversation ({reason}) and could not reopen it: {error}"
                        )));
                    }
                });
                continue;
            }
            bridge::Served::Reattached(Ok(())) => continue,
            bridge::Served::Reattached(Err(error)) => AssistantEvent::Error(format!(
                "Bcode restarted and bslackin's tools could not be registered again: {error}"
            )),
            bridge::Served::ClaimLost { session_id } => AssistantEvent::ClaimLost(session_id),
            bridge::Served::Closed => {
                AssistantEvent::Unavailable("Bcode's session bridge closed".to_owned())
            }
        };
        if assistant.inner.events.send(event).is_err() {
            return;
        }
    }
}

/// Lock `mutex`, ignoring poisoning (the data are plain values).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
