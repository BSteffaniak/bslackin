//! The assistant's tools (`bslackin.<name>`).
//!
//! [`bslackin_tools`] plus three that need the app. A write is prepared here
//! and handed to the app, which asks the user and performs it.

use std::sync::Arc;

use bcode_session_bridge_assistant::tools::schema;
use bcode_session_bridge_assistant::{Host, ToolError, ToolSpec, Tools};
use bslackin_assistant_models::HostQuery;
use bslackin_engine::Session;
use bslackin_tools::{Call, SPECS};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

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

/// What the assistant can do in Slack. Cloning shares it.
#[derive(Debug, Clone)]
pub struct SlackTools {
    session: Arc<Session>,
    host: Host<HostQuery>,
}

impl SlackTools {
    /// Tools reading `session` and asking the app through `host`.
    #[must_use]
    pub const fn new(session: Arc<Session>, host: Host<HostQuery>) -> Self {
        Self { session, host }
    }
}

fn input<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments).map_err(|e| ToolError::new("invalid", e.to_string()))
}

impl Tools for SlackTools {
    type Query = HostQuery;

    fn specs(&self) -> Vec<ToolSpec> {
        let slack = SPECS.iter().map(|spec| ToolSpec {
            name: spec.name,
            description: spec.description,
            read_only: spec.read_only,
            schema: spec.schema,
        });
        slack.chain(APP_SPECS).collect()
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<Value, ToolError> {
        match name {
            "read_screen" => self.host.ask(HostQuery::Screen).await,
            "open" => {
                let Open { target } = input(arguments)?;
                self.host.ask(HostQuery::Open(target)).await
            }
            "draft" => {
                let Draft { text, target } = input(arguments)?;
                self.host.ask(HostQuery::Draft { target, text }).await
            }
            _ => {
                let call = bslackin_tools::prepare(&self.session, name, arguments)
                    .await
                    .map_err(|e| ToolError::new(&e.code, e.message))?;
                match call {
                    Call::Answer(value) => Ok(Value::String(bslackin_tools::render(&value))),
                    // The user's answer in the app is the only confirmation,
                    // whatever the model claims in its options.
                    Call::Write(write, _) => self.host.ask(HostQuery::Act(Box::new(write))).await,
                }
            }
        }
    }

    fn context(&self) -> Option<String> {
        Some(self.session.profile().to_owned())
    }

    fn summarize(&self, _name: &str, arguments: &Value) -> Option<String> {
        ["text", "query", "conversation", "message", "target"]
            .iter()
            .find_map(|key| arguments.get(key)?.as_str())
            .map(str::to_owned)
    }
}
