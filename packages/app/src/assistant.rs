//! The assistant panel's state, and its connection to Bcode.

use bslackin_assistant_models::{
    ConversationSummary, ModelChoice, Transcript, TranscriptItem, TurnContext,
};

use crate::field::Field;

/// Whether the assistant can be talked to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    /// Not started: it starts when the panel opens.
    #[default]
    Idle,
    /// Starting.
    Connecting,
    /// Connected, and to which Bcode.
    Ready(String),
    /// It cannot start, and why.
    Unavailable(String),
}

/// The panel.
#[derive(Debug, Default)]
pub struct Assistant {
    /// Whether it is open.
    pub open: bool,
    /// The connection's state.
    pub status: Status,
    /// The connection.
    pub backend: Option<Backend>,
    /// The chat.
    pub transcript: Option<Transcript>,
    /// Text typed before the connection was up.
    pub waiting: Option<String>,
    /// The composer.
    pub field: Field,
    /// Rows scrolled up from the end.
    pub scroll: usize,
    /// Models to choose from.
    pub models: Vec<ModelChoice>,
    /// Earlier chats.
    pub chats: Vec<ConversationSummary>,
}

impl Assistant {
    /// Whether it is working.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.transcript.as_ref().is_some_and(|t| t.turn_active)
    }

    /// The permission request waiting for an answer.
    #[must_use]
    pub fn permission(&self) -> Option<&str> {
        let items = &self.transcript.as_ref()?.items;
        items.iter().rev().find_map(|item| match item {
            TranscriptItem::Permission { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
    }
}

/// Something to ask of Bcode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Send a message.
    Submit {
        /// The message.
        text: String,
        /// What is on screen.
        context: TurnContext,
        /// `provider/model`, or Bcode's default.
        model: Option<String>,
    },
    /// Stop.
    Stop,
    /// Answer a permission request.
    Resolve(String, bool),
    /// Start over.
    New,
    /// List earlier chats.
    Chats,
    /// Open one.
    Open(String),
    /// Delete one.
    Delete(String),
}

#[cfg(feature = "assistant")]
mod backend {
    use std::path::PathBuf;
    use std::sync::Arc;

    use bslackin_assistant::{Assistant, AssistantOptions, blocks};
    use bslackin_assistant_models::{AssistantEvent, ModelChoice};
    use bslackin_config::Assistant as Config;
    use bslackin_engine::Session;
    use tokio::sync::mpsc;

    use super::Request;

    /// A connection to Bcode.
    pub type Backend = Assistant;

    fn expand(path: &str) -> PathBuf {
        match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
            _ => PathBuf::from(path),
        }
    }

    pub async fn attach(
        session: Arc<Session>,
        config: Config,
    ) -> Result<(Backend, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        bslackin_assistant::attach(AssistantOptions {
            session,
            runtime: config.runtime,
            bcode: config.bcode.as_deref().map(expand),
            bcode_tools: config.bcode_tools,
        })
        .await
    }

    pub async fn ask(
        backend: Backend,
        models: Vec<ModelChoice>,
        request: Request,
    ) -> Result<(), String> {
        match request {
            Request::Submit {
                text,
                context,
                model,
            } => {
                let model = models.iter().find(|m| Some(m.id()) == model);
                let context = blocks(&context);
                backend.submit(&text, context, model, None).await.map(drop)
            }
            Request::Stop => backend.cancel_turn().await,
            Request::Resolve(id, approve) => backend.resolve_permission(&id, approve, false).await,
            Request::New => backend.new_conversation().await.map(drop),
            Request::Chats => backend.list_conversations().await.map(drop),
            Request::Open(id) => backend.open_conversation(&id).await,
            Request::Delete(id) => backend.delete_conversation(&id).await,
        }
    }
}

#[cfg(not(feature = "assistant"))]
#[allow(clippy::unused_async)] // the same signatures as with the assistant
mod backend {
    use std::sync::Arc;

    use bslackin_assistant_models::{AssistantEvent, ModelChoice};
    use bslackin_config::Assistant as Config;
    use bslackin_engine::Session;
    use tokio::sync::mpsc;

    use super::Request;

    /// Never made: this build has no assistant.
    #[derive(Debug, Clone)]
    pub struct Backend(std::convert::Infallible);

    const NONE: &str = "This bslackin was built without the assistant";

    pub async fn attach(
        _session: Arc<Session>,
        _config: Config,
    ) -> Result<(Backend, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        Err(NONE.to_owned())
    }

    pub async fn ask(
        backend: Backend,
        _models: Vec<ModelChoice>,
        _request: Request,
    ) -> Result<(), String> {
        match backend.0 {}
    }
}

pub use backend::{Backend, ask, attach};
