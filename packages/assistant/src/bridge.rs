//! Conversations as Bcode sessions, through Bcode's session bridge.
//!
//! [`attach`] starts the bridge of the Bcode `[assistant] runtime` selects: an
//! installed one's process, or the one built in. bslackin registers its tools
//! and the `bslackin.slack` agent profile, creates, lists and observes its
//! sessions, and answers the tool calls Bcode sends ([`Attached::serve`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bcode_session_bridge::models::{
    AgentProfile, BridgeEvent, BridgeRequest, BridgeResponse, ContextBlock, Hello,
    ModelChoice as BridgeModel, Origin, OriginFilter, SessionSummary, SessionView, ToolOutcome,
    VersionRange, bounded_text,
};
use bcode_session_bridge::{BridgeClient, BridgeEvents};
pub use bcode_session_bridge_runtime::{ActiveRuntime, AttachError, NamedExecutable};
use bcode_session_bridge_runtime::{AutoPreference, RuntimeMode, RuntimeOptions};
use bslackin_assistant_models::{ConversationSummary, ModelChoice};
use bslackin_config::BcodeRuntime;
use tokio::sync::mpsc;

use crate::AssistantError;
use crate::tools::ToolEnv;

/// bslackin's application id in Bcode: the origin of its sessions and the
/// namespace of its tools and agent profile.
pub const APP_ID: &str = "bslackin";
/// The agent profile bslackin's conversations use.
pub const PROFILE_ID: &str = "bslackin.slack";
/// Origin context key naming the profile a conversation belongs to.
pub const PROFILE_KEY: &str = "profile";
/// Longest origin context value Bcode accepts.
const MAX_CONTEXT_VALUE: usize = 256;
/// Most transcript items in each observed snapshot.
const OBSERVED_ITEMS: u32 = 200;
/// Sessions listed per page.
const LIST_PAGE: u32 = 100;
/// How long [`Attached::close`] waits for the bridge to exit.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How users name an installed Bcode, for messages.
const NAMING_HINT: &str = "`--bcode`, BCODE_BIN, or `[assistant] bcode`";

/// How to start the session bridge.
#[derive(Debug, Clone)]
pub struct AttachOptions {
    /// The installed Bcode named by `--bcode` and by `[assistant] bcode`;
    /// `BCODE_BIN` ranks between them.
    pub named: NamedExecutable,
    /// Environment variables removed before the bridge starts, so tokens
    /// never reach Bcode or what it runs.
    pub remove_env: BTreeSet<String>,
    /// Environment variables set for an installed Bcode's bridge.
    pub env: BTreeMap<String, String>,
    /// Bridge protocol versions to offer.
    pub versions: VersionRange,
    /// Working directory of an installed Bcode's bridge (Bcode reads project
    /// configuration from there); bslackin's own when `None`.
    pub directory: Option<PathBuf>,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            named: NamedExecutable::default(),
            remove_env: BTreeSet::new(),
            env: BTreeMap::new(),
            versions: VersionRange::supported(),
            directory: None,
        }
    }
}

impl AttachOptions {
    /// The runtime crate's options for `runtime`. `auto` prefers the Bcode
    /// embedded in bslackin: a `bcode` that merely happens to be on `PATH` is
    /// used only by a bslackin built without one.
    fn runtime_options(self, runtime: BcodeRuntime) -> RuntimeOptions {
        RuntimeOptions {
            app: APP_ID.to_owned(),
            mode: match runtime {
                BcodeRuntime::Auto => RuntimeMode::Auto,
                BcodeRuntime::Installed => RuntimeMode::Installed,
                BcodeRuntime::Embedded => RuntimeMode::Embedded,
            },
            auto_preference: AutoPreference::Embedded,
            named: self.named,
            naming_hint: NAMING_HINT.to_owned(),
            private_env: self.remove_env,
            env: self.env,
            directory: self.directory,
            versions: self.versions,
            #[cfg(feature = "embedded-bcode")]
            embedded: Some(bcode_session_bridge_embedded::embedded()),
            #[cfg(not(feature = "embedded-bcode"))]
            embedded: None,
        }
    }
}

/// Something the bridge reported.
#[derive(Debug)]
pub enum Served {
    /// A complete snapshot of an observed session.
    Observation {
        /// The observation.
        observation_id: String,
        /// The snapshot.
        view: Box<SessionView>,
    },
    /// An observation ended; observe again to continue.
    ObservationEnded {
        /// The observation.
        observation_id: String,
        /// Why.
        reason: String,
    },
    /// The tools were lost (the daemon restarted) and registered again, or
    /// why that failed.
    Reattached(Result<(), String>),
    /// Another bslackin claimed a session; its tool calls go there now.
    ClaimLost {
        /// The session.
        session_id: String,
    },
    /// The bridge closed.
    Closed,
}

/// A connection to Bcode. Cloning shares it.
#[derive(Debug, Clone)]
pub struct Attached {
    client: BridgeClient,
    claimed: Arc<Mutex<BTreeSet<String>>>,
    runtime: Arc<ActiveRuntime>,
    /// Bcode's own tools the profile adds.
    bcode_tools: Arc<[String]>,
}

/// The origin of a conversation of the profile `name`.
#[must_use]
pub fn origin(name: Option<&str>) -> Origin {
    Origin {
        app_id: APP_ID.to_owned(),
        display_name: Some(APP_ID.to_owned()),
        context: name
            .filter(|name| !name.is_empty())
            .map(|name| {
                (
                    PROFILE_KEY.to_owned(),
                    bounded_text(name, MAX_CONTEXT_VALUE),
                )
            })
            .into_iter()
            .collect(),
        background: false,
    }
}

/// The `bslackin.slack` agent profile: bslackin's tools, `bcode_tools` (Bcode's
/// own, only when the user configured them) and bslackin's instructions.
#[must_use]
pub fn profile(bcode_tools: &[String]) -> AgentProfile {
    // Bcode rejects a profile that names a tool twice.
    let mut tools: Vec<String> = crate::tools::descriptors(0)
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    for tool in bcode_tools {
        if !tools.contains(tool) {
            tools.push(tool.clone());
        }
    }
    AgentProfile {
        id: PROFILE_ID.to_owned(),
        name: "bslackin".to_owned(),
        description: "Reads Slack for the user, and writes after they confirm".to_owned(),
        base_agent: "build".to_owned(),
        instructions: crate::context::instructions(),
        tools,
    }
}

/// A Bcode session as the history list shows it.
#[must_use]
pub fn conversation_summary(session: &SessionSummary) -> ConversationSummary {
    #[allow(clippy::cast_precision_loss)] // Millisecond epochs fit f64's mantissa.
    let updated = session.updated_at_ms as f64 / 1000.0;
    ConversationSummary {
        session_id: session.id.clone(),
        title: session
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "New conversation".to_owned()),
        updated,
    }
}

/// Attach to the Bcode `runtime` selects.
///
/// `auto` uses an installed Bcode named explicitly (`--bcode`, then
/// `BCODE_BIN`, then `[assistant] bcode`), which is then never replaced, and
/// otherwise the Bcode embedded in bslackin.
///
/// # Errors
///
/// * [`AttachError::Unavailable`] when the selected Bcode does not exist
/// * [`AttachError::VersionMismatch`] when the Bcode shares no bridge
///   protocol version with bslackin
/// * [`AttachError::Failed`] when the bridge cannot start or answer
pub async fn attach(
    options: AttachOptions,
    runtime: BcodeRuntime,
) -> Result<(Attached, BridgeEvents), AttachError> {
    let attached = bcode_session_bridge_runtime::attach(&options.runtime_options(runtime)).await?;
    log::info!(
        "bslackin's assistant uses the {} ({})",
        attached.runtime().label(),
        attached.reason()
    );
    Ok(Attached::wrap(attached))
}

/// Stop the Bcode embedded in bslackin, if it runs, waiting up to `wait` for it
/// to release its conversations and plugins.
pub async fn shutdown_embedded(wait: Duration) {
    #[cfg(feature = "embedded-bcode")]
    bcode_session_bridge_embedded::shutdown(wait).await;
    #[cfg(not(feature = "embedded-bcode"))]
    let _ = wait;
}

/// Whether this bslackin was built with the embedded Bcode.
#[must_use]
pub const fn embedded_available() -> bool {
    cfg!(feature = "embedded-bcode")
}

impl Attached {
    /// Speak the bridge protocol over `reader` and `writer` (a bridge bslackin
    /// did not start itself, or a scripted one in tests).
    ///
    /// # Errors
    ///
    /// * [`AttachError::VersionMismatch`] when the bridge shares no protocol
    ///   version with `versions`
    /// * [`AttachError::Failed`] when the transport fails
    pub async fn connect<R, W>(
        reader: R,
        writer: W,
        versions: VersionRange,
    ) -> Result<(Self, BridgeEvents), AttachError>
    where
        R: tokio::io::AsyncRead + Send + Unpin + 'static,
        W: tokio::io::AsyncWrite + Send + Unpin + 'static,
    {
        let attached =
            bcode_session_bridge_runtime::Attached::connect(reader, writer, APP_ID, versions)
                .await?;
        Ok(Self::wrap(attached))
    }

    fn wrap(attached: bcode_session_bridge_runtime::Attached) -> (Self, BridgeEvents) {
        let runtime = attached.runtime().clone();
        (
            Self {
                client: attached.client,
                claimed: Arc::new(Mutex::new(BTreeSet::new())),
                runtime: Arc::new(runtime),
                bcode_tools: Arc::from(Vec::new()),
            },
            attached.events,
        )
    }

    /// Which Bcode serves this connection.
    #[must_use]
    pub fn runtime(&self) -> &ActiveRuntime {
        &self.runtime
    }

    /// What the bridge negotiated.
    #[must_use]
    pub const fn hello(&self) -> &Hello {
        self.client.hello()
    }

    /// Let the profile use these of Bcode's own tools (file, shell, web).
    #[must_use]
    pub fn with_bcode_tools(mut self, tools: Vec<String>) -> Self {
        self.bcode_tools = Arc::from(tools);
        self
    }

    /// Register bslackin's tools and the `bslackin.slack` profile.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode rejects the registration or
    ///   the bridge is gone
    pub async fn register(&self) -> Result<(), AssistantError> {
        self.client
            .register_tools(
                APP_ID,
                crate::tools::descriptors(self.client.hello().version),
                vec![profile(&self.bcode_tools)],
            )
            .await?;
        Ok(())
    }

    /// Create a conversation in `directory` (absolute), for the profile
    /// `name`. It is claimed for bslackin's tools.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode rejects it or the bridge is gone
    pub async fn create_conversation(
        &self,
        name: Option<&str>,
        directory: &Path,
    ) -> Result<SessionSummary, AssistantError> {
        let session = self
            .client
            .create_session(
                None,
                directory.display().to_string(),
                Some(origin(name)),
                Some(PROFILE_ID.to_owned()),
                None,
            )
            .await?;
        lock(&self.claimed).insert(session.id.clone());
        Ok(session)
    }

    /// Offer bslackin's tools in `session_id` from its next turn on.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the session or the bridge is gone
    pub async fn claim(&self, session_id: &str) -> Result<(), AssistantError> {
        self.client.claim_session(session_id).await?;
        lock(&self.claimed).insert(session_id.to_owned());
        Ok(())
    }

    /// The profile's conversations, newest activity first.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when listing fails or the bridge is gone
    pub async fn list_conversations(
        &self,
        name: &str,
    ) -> Result<Vec<ConversationSummary>, AssistantError> {
        let filter = OriginFilter {
            app_id: Some(APP_ID.to_owned()),
            context: BTreeMap::from([(
                PROFILE_KEY.to_owned(),
                bounded_text(name, MAX_CONTEXT_VALUE),
            )]),
        };
        let page = self
            .client
            .list_sessions(Some(filter), None, None, LIST_PAGE)
            .await?;
        Ok(page.sessions.iter().map(conversation_summary).collect())
    }

    /// Observe a conversation; snapshots arrive as
    /// [`Served::Observation`] with the returned id.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the session or the bridge is gone
    pub async fn observe(&self, session_id: &str) -> Result<String, AssistantError> {
        Ok(self.client.observe(session_id, OBSERVED_ITEMS).await?)
    }

    /// Stop an observation.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the bridge is gone
    pub async fn stop_observing(&self, observation_id: &str) -> Result<(), AssistantError> {
        Ok(self.client.stop_observing(observation_id).await?)
    }

    /// Send a message with its context blocks, as the `bslackin.slack` agent, with
    /// `choice`'s model (Bcode's default when `None`). Unclaimed
    /// conversations are claimed first. Returns the turn id.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses the claim or the turn,
    ///   or the bridge is gone
    pub async fn submit(
        &self,
        session_id: &str,
        text: &str,
        context: Vec<ContextBlock>,
        choice: Option<&ModelChoice>,
        effort: Option<&str>,
    ) -> Result<String, AssistantError> {
        if !lock(&self.claimed).contains(session_id) {
            self.claim(session_id).await?;
        }
        let request = BridgeRequest::Submit {
            session_id: session_id.to_owned(),
            text: text.to_owned(),
            context,
            model: choice.map(|choice| BridgeModel {
                provider: Some(choice.provider.clone()).filter(|provider| !provider.is_empty()),
                model: choice.model.clone(),
            }),
            effort: effort.map(str::to_owned),
            agent: Some(PROFILE_ID.to_owned()),
        };
        match self.client.request(request).await? {
            BridgeResponse::Submitted { turn_id, .. } => Ok(turn_id),
            _ => Err(AssistantError::Bcode {
                code: "unexpected_response".to_owned(),
                message: "Bcode's session bridge sent an unexpected response".to_owned(),
            }),
        }
    }

    /// Cancel a conversation's running turn.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses or the bridge is gone
    pub async fn cancel_turn(&self, session_id: &str) -> Result<(), AssistantError> {
        Ok(self.client.cancel_turn(session_id).await?)
    }

    /// Answer a Bcode permission request; `remember` stores the answer as a
    /// Bcode rule.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when it was already answered or the bridge
    ///   is gone
    pub async fn resolve_permission(
        &self,
        permission_id: &str,
        approve: bool,
        remember: bool,
    ) -> Result<(), AssistantError> {
        Ok(self
            .client
            .resolve_permission(permission_id, approve, remember)
            .await?)
    }

    /// The models Bcode offers.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the bridge is gone
    pub async fn models(&self) -> Result<Vec<ModelChoice>, AssistantError> {
        Ok(self
            .client
            .list_models()
            .await?
            .into_iter()
            .map(|model| ModelChoice {
                label: model.display_name.unwrap_or_else(|| model.model.clone()),
                provider: model.provider,
                model: model.model,
                efforts: model.efforts,
                input_usd_per_million: model.input_usd_per_million,
                output_usd_per_million: model.output_usd_per_million,
            })
            .collect())
    }

    /// Delete a conversation.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses or the bridge is gone
    pub async fn delete(&self, session_id: &str) -> Result<(), AssistantError> {
        self.client.delete(session_id).await?;
        lock(&self.claimed).remove(session_id);
        Ok(())
    }

    /// Close the bridge (which drops bslackin's tools; running turns go on) and
    /// wait briefly for it to exit.
    pub async fn close(&self) {
        let _ = tokio::time::timeout(CLOSE_WAIT, self.client.close()).await;
    }

    /// Handle the bridge's events until it closes: snapshots go to `sink`,
    /// tool calls run concurrently against `tools` (each until it answers,
    /// its deadline passes, or Bcode cancels it), and after `tools_lost` the
    /// tools are registered again and the conversations claimed again.
    pub async fn serve(
        &self,
        mut events: BridgeEvents,
        tools: ToolEnv,
        sink: mpsc::UnboundedSender<Served>,
    ) {
        let mut running: BTreeMap<String, tokio::task::AbortHandle> = BTreeMap::new();
        while let Some(event) = events.recv().await {
            running.retain(|_, call| !call.is_finished());
            let forwarded = match event {
                BridgeEvent::Observation {
                    observation_id,
                    view,
                    ..
                } => sink.send(Served::Observation {
                    observation_id,
                    view,
                }),
                BridgeEvent::ObservationEnded {
                    observation_id,
                    reason,
                } => sink.send(Served::ObservationEnded {
                    observation_id,
                    reason,
                }),
                BridgeEvent::ToolInvoke(call) => {
                    let invocation_id = call.invocation_id.clone();
                    let task = tokio::spawn(answer_call(self.client.clone(), call, tools.clone()));
                    running.insert(invocation_id, task.abort_handle());
                    Ok(())
                }
                BridgeEvent::ToolCancel { invocation_id } => {
                    if let Some(call) = running.remove(&invocation_id) {
                        call.abort();
                    }
                    Ok(())
                }
                BridgeEvent::ClaimLost { session_id } => {
                    lock(&self.claimed).remove(&session_id);
                    sink.send(Served::ClaimLost { session_id })
                }
                BridgeEvent::ToolsLost { reason } => {
                    log::info!(
                        "assistant: Bcode dropped bslackin's tools ({reason}); registering again"
                    );
                    // Registering waits for responses, which the bridge
                    // delivers only while its events keep being read.
                    let attached = self.clone();
                    let sink = sink.clone();
                    tokio::spawn(async move {
                        let _ = sink.send(Served::Reattached(attached.reattach().await));
                    });
                    Ok(())
                }
            };
            if forwarded.is_err() {
                break;
            }
        }
        for call in running.values() {
            call.abort();
        }
        let _ = sink.send(Served::Closed);
    }

    /// Register again and claim every conversation claimed before.
    async fn reattach(&self) -> Result<(), String> {
        self.register().await.map_err(|error| error.to_string())?;
        let claimed: Vec<String> = lock(&self.claimed).iter().cloned().collect();
        for session_id in claimed {
            if let Err(error) = self.client.claim_session(&session_id).await {
                log::warn!("assistant: could not claim {session_id} again: {error}");
                lock(&self.claimed).remove(&session_id);
            }
        }
        Ok(())
    }
}

/// Run one tool call and answer it.
async fn answer_call(
    client: BridgeClient,
    call: bcode_session_bridge::models::ToolInvocation,
    tools: ToolEnv,
) {
    let deadline = Duration::from_millis(u64::from(call.deadline_ms));
    let outcome = tokio::time::timeout(
        deadline,
        crate::tools::invoke(&tools, &call.tool_name, &call.arguments_json),
    )
    .await
    .unwrap_or_else(|_| ToolOutcome::Failed {
        code: "TIMEOUT".to_owned(),
        message: "bslackin did not finish the call in time".to_owned(),
    });
    if let Err(error) = client.tool_result(&call.invocation_id, outcome).await {
        log::warn!("assistant: could not answer a tool call: {error}");
    }
}

/// Lock `mutex`, ignoring poisoning (the data are plain values).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
