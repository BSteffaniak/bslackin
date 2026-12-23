//! The assistant's tools (`bslackin.<name>`).
//!
//! [`bslackin_tools`] plus three that need the app. A write is prepared here
//! and handed to the app, which asks the user and performs it.

use std::sync::Arc;

use bcode_session_bridge::models::{
    HOST_CONFIRMED_PROTOCOL_VERSION, ToolDescriptor, ToolOutcome, ToolPolicy,
};
use bslackin_assistant_models::{AssistantEvent, HostQuery, HostRequest};
use bslackin_engine::Session;
use bslackin_tools::{Call, SPECS, ToolError, ToolSpec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// The namespace of the tools in Bcode.
pub const TOOL_PREFIX: &str = "bslackin.";
/// Longest a read may take.
const READ_DEADLINE_MS: u32 = 2 * 60 * 1000;
/// Longest a write may take: it waits for the user.
const WRITE_DEADLINE_MS: u32 = 10 * 60 * 1000;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Open {
    /// `#channel`, `@handle`, a Slack link or a message's `ref`.
    target: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Draft {
    /// The text.
    text: String,
    /// The conversation, or the message to answer in its thread. Leave out
    /// for what is open.
    target: Option<String>,
}

/// The schema of a tool without input.
fn nothing() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn schema<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }))
}

const APP_SPECS: [ToolSpec; 3] = [
    ToolSpec {
        name: "read_screen",
        description: "What the user is looking at in bslackin now.",
        read_only: true,
        schema: nothing,
    },
    ToolSpec {
        name: "open",
        description: "Show the user a conversation or message in bslackin.",
        read_only: true,
        schema: schema::<Open>,
    },
    ToolSpec {
        name: "draft",
        description: "Put a message in the user's composer for them to edit and send. Nothing \
                      is posted. Use this to propose replies.",
        read_only: true,
        schema: schema::<Draft>,
    },
];

/// The tools for a bridge that negotiated `version`.
///
/// Writes are confirmed in bslackin's own dialog, so a Bcode that knows
/// host-confirmed tools does not ask as well.
#[must_use]
pub fn descriptors(version: u32) -> Vec<ToolDescriptor> {
    let write = if version >= HOST_CONFIRMED_PROTOCOL_VERSION {
        ToolPolicy::HostConfirmed
    } else {
        ToolPolicy::Mutating
    };
    SPECS
        .iter()
        .chain(&APP_SPECS)
        .map(|spec| ToolDescriptor {
            name: format!("{TOOL_PREFIX}{}", spec.name),
            description: spec.description.to_owned(),
            input_schema: (spec.schema)(),
            policy: if spec.read_only {
                ToolPolicy::ReadOnly
            } else {
                write
            },
            max_duration_ms: if spec.read_only {
                READ_DEADLINE_MS
            } else {
                WRITE_DEADLINE_MS
            },
        })
        .collect()
}

/// What the tools need. Cloning shares it.
#[derive(Debug, Clone)]
pub struct ToolEnv {
    session: Arc<Session>,
    events: mpsc::UnboundedSender<AssistantEvent>,
}

impl ToolEnv {
    /// Tools reading `session` and asking the app through `events`.
    #[must_use]
    pub const fn new(session: Arc<Session>, events: mpsc::UnboundedSender<AssistantEvent>) -> Self {
        Self { session, events }
    }

    /// The signed-in profile.
    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    async fn host(&self, query: HostQuery) -> Result<Value, ToolError> {
        let gone = || ToolError {
            code: "unavailable".to_owned(),
            message: "bslackin did not answer".to_owned(),
        };
        let (reply, answer) = oneshot::channel();
        self.events
            .send(AssistantEvent::Host(HostRequest { query, reply }))
            .map_err(|_| gone())?;
        answer
            .await
            .map_err(|_| gone())?
            .map_err(|message| ToolError {
                code: "declined".to_owned(),
                message,
            })
    }
}

fn input<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments).map_err(|e| ToolError {
        code: "invalid".to_owned(),
        message: e.to_string(),
    })
}

async fn call(env: &ToolEnv, name: &str, arguments: Value) -> Result<Value, ToolError> {
    match name {
        "read_screen" => env.host(HostQuery::Screen).await,
        "open" => {
            let Open { target } = input(arguments)?;
            env.host(HostQuery::Open(target)).await
        }
        "draft" => {
            let Draft { text, target } = input(arguments)?;
            env.host(HostQuery::Draft { target, text }).await
        }
        _ => match bslackin_tools::prepare(&env.session, name, arguments).await? {
            Call::Answer(value) => Ok(value),
            // The user's answer in the app is the only confirmation, whatever
            // the model claims in its options.
            Call::Write(write, _) => env.host(HostQuery::Act(Box::new(write))).await,
        },
    }
}

/// Answer a tool call.
pub async fn invoke(env: &ToolEnv, tool_name: &str, arguments: &str) -> ToolOutcome {
    let name = tool_name.strip_prefix(TOOL_PREFIX).unwrap_or(tool_name);
    let arguments = if arguments.trim().is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_str(arguments).map_err(|e| ToolError {
            code: "invalid".to_owned(),
            message: e.to_string(),
        })
    };
    let result = match arguments {
        Ok(arguments) => call(env, name, arguments).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(value) => ToolOutcome::Completed {
            content: bslackin_tools::render(&value),
        },
        Err(error) => ToolOutcome::Failed {
            code: error.code,
            message: error.message,
        },
    }
}
