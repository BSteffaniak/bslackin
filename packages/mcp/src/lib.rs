#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! bslackin as an MCP server: JSON-RPC, one message per line.
//!
//! It offers [`bslackin_tools`] and nothing else. The caller is headless, so
//! the profile's write policy applies.

use std::collections::BTreeMap;
use std::sync::Arc;

use bslackin_engine::Session;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

/// Protocol versions spoken, newest first.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

fn result(id: &Value, result: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let version = VERSIONS
        .into_iter()
        .find(|version| *version == asked)
        .unwrap_or(VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "bslackin", "version": env!("CARGO_PKG_VERSION") },
        "instructions": bslackin_tools::INSTRUCTIONS,
    })
}

fn tools() -> Value {
    let tools: Vec<Value> = bslackin_tools::SPECS
        .iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": (spec.schema)(),
                "annotations": {
                    "readOnlyHint": spec.read_only,
                    "destructiveHint": matches!(spec.name, "delete_message" | "edit_message"),
                    "openWorldHint": true,
                },
            })
        })
        .collect();
    json!({ "tools": tools })
}

/// Run a tool. Its failures are results, so the model sees them.
async fn call(session: &Session, params: Value) -> Value {
    let name = params["name"].as_str().unwrap_or_default();
    let (text, failed) =
        match bslackin_tools::invoke(session, name, params["arguments"].clone()).await {
            Ok(value) => (bslackin_tools::render(&value), false),
            Err(e) => (format!("{}: {}", e.code, e.message), true),
        };
    json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
}

/// Serve until `input` ends.
///
/// # Errors
///
/// * [`std::io::Error`] if reading or writing fails
pub async fn serve(
    session: Arc<Session>,
    input: impl AsyncBufRead + Unpin + Send,
    mut output: impl AsyncWrite + Unpin + Send,
) -> std::io::Result<()> {
    let mut lines = input.lines();
    let (replies, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let mut calls = JoinSet::new();
    let mut running: BTreeMap<String, AbortHandle> = BTreeMap::new();
    let mut open = true;
    while open || !calls.is_empty() || !outgoing.is_empty() {
        tokio::select! {
            line = lines.next_line(), if open => {
                let Some(line) = line? else {
                    open = false;
                    continue;
                };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    let _ = replies.send(error(&Value::Null, PARSE_ERROR, "not JSON"));
                    continue;
                };
                running.retain(|_, call| !call.is_finished());
                if message["method"] == "tools/call" && !message["id"].is_null() {
                    let id = message["id"].clone();
                    let known = message["params"]["name"]
                        .as_str()
                        .is_some_and(|name| bslackin_tools::spec(name).is_some());
                    if !known {
                        let _ = replies.send(error(&id, INVALID_PARAMS, "unknown tool"));
                        continue;
                    }
                    let (session, replies) = (Arc::clone(&session), replies.clone());
                    let params = message["params"].clone();
                    let key = id.to_string();
                    let task = calls.spawn(async move {
                        let _ = replies.send(result(&id, &call(&session, params).await));
                    });
                    running.insert(key, task);
                } else if message["method"] == "notifications/cancelled" {
                    if let Some(task) = running.remove(&message["params"]["requestId"].to_string()) {
                        task.abort();
                    }
                } else if let Some(reply) = answer(&message) {
                    let _ = replies.send(reply);
                }
            }
            Some(reply) = outgoing.recv() => {
                output.write_all(format!("{reply}\n").as_bytes()).await?;
                output.flush().await?;
            }
            Some(_) = calls.join_next(), if !calls.is_empty() => {}
        }
    }
    Ok(())
}

/// Answer anything but a tool call. Notifications get no answer.
fn answer(message: &Value) -> Option<Value> {
    let id = message.get("id").filter(|id| !id.is_null())?;
    let Some(method) = message["method"].as_str() else {
        // An answer to a request we never make, or nonsense.
        let is_response = message.get("result").is_some() || message.get("error").is_some();
        return (!is_response).then(|| error(id, INVALID_REQUEST, "no method"));
    };
    Some(match method {
        "initialize" => result(id, &initialize(&message["params"])),
        "ping" => result(id, &json!({})),
        "tools/list" => result(id, &tools()),
        _ => error(id, METHOD_NOT_FOUND, &format!("unknown method {method}")),
    })
}
