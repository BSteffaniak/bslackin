//! Bcode session snapshots as [`Transcript`]s for the panel.
//!
//! Snapshots are complete, so a transcript is a function of the latest one.

use bcode_session_bridge::models::{
    SessionView, ToolCallStatus, ToolCallView, TurnOutcome, ViewItem, ViewItemKind,
};
use bslackin_assistant_models::{Transcript, TranscriptItem};

/// Longest one-line summary.
const SUMMARY_CHARS: usize = 120;
/// Longest result excerpt (characters).
const MAX_EXCERPT: usize = 2048;

/// The transcript for `view`.
#[must_use]
pub fn project(view: &SessionView) -> Transcript {
    let mut items: Vec<TranscriptItem> = view.items.iter().filter_map(item).collect();
    if !view.turn_active
        && let Some(turn) = &view.last_turn
    {
        let message = turn.message.clone().filter(|text| !text.trim().is_empty());
        let notice = |text: String, error: bool| TranscriptItem::Notice { text, error };
        let ended = match turn.outcome {
            TurnOutcome::Completed => None,
            TurnOutcome::Cancelled => Some(notice("Stopped.".to_owned(), false)),
            TurnOutcome::ProviderUnavailable => Some(notice(
                message.unwrap_or_else(|| {
                    "No model could answer. Check the model Bcode uses (`bcode tui`, or \
                     `bcode.toml`) and its sign-in (`bcode auth login`)."
                        .to_owned()
                }),
                true,
            )),
            TurnOutcome::ToolRoundLimit => Some(notice(
                message.unwrap_or_else(|| {
                    "Stopped at Bcode's limit of tool rounds. Ask the assistant to continue."
                        .to_owned()
                }),
                true,
            )),
            TurnOutcome::TimedOut => Some(notice(
                message.unwrap_or_else(|| "The model stopped answering.".to_owned()),
                true,
            )),
            TurnOutcome::Failed | TurnOutcome::Other => Some(notice(
                message.unwrap_or_else(|| "The answer failed.".to_owned()),
                true,
            )),
        };
        items.extend(ended);
    }
    let mut pending_permissions = Vec::new();
    for permission in &view.pending_permissions {
        pending_permissions.push(permission.permission_id.clone());
        let arguments =
            serde_json::from_str(&permission.arguments).unwrap_or(serde_json::Value::Null);
        items.push(TranscriptItem::Permission {
            request_id: permission.permission_id.clone(),
            tool: permission.tool_name.clone(),
            summary: permission
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| call_summary(&arguments)),
        });
    }
    Transcript {
        session_id: view.session_id.clone(),
        title: view.title.clone(),
        items,
        turn_active: view.turn_active,
        thinking: view
            .thinking
            .clone()
            .filter(|text| view.turn_active && !text.is_empty()),
        model: view.model.clone(),
        pending_permissions,
        cost: view.usage.cost_usd.map(|cost| format!("${cost:.2}")),
        error: view.error.clone(),
    }
}

fn item(item: &ViewItem) -> Option<TranscriptItem> {
    let blank = item.text.trim().is_empty();
    match item.kind {
        ViewItemKind::User => Some(TranscriptItem::User {
            text: item.text.clone(),
        }),
        // Pending prompts come from the snapshot's permission list.
        ViewItemKind::Permission | ViewItemKind::Interaction => None,
        ViewItemKind::Assistant
        | ViewItemKind::Reasoning
        | ViewItemKind::Notice
        | ViewItemKind::Other
            if blank =>
        {
            None
        }
        ViewItemKind::Assistant => Some(TranscriptItem::Assistant {
            text: item.text.clone(),
            streaming: item.streaming,
        }),
        ViewItemKind::Reasoning => Some(TranscriptItem::Reasoning {
            text: item.text.clone(),
        }),
        ViewItemKind::Tool => item.tool.as_ref().map(tool),
        ViewItemKind::Notice | ViewItemKind::Other => Some(TranscriptItem::Notice {
            text: item.text.clone(),
            error: false,
        }),
    }
}

fn tool(call: &ToolCallView) -> TranscriptItem {
    let arguments = call
        .arguments
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(serde_json::Value::Null);
    let text = call.result.as_deref().unwrap_or("");
    let failed = call.is_error || call.status == ToolCallStatus::Failed;
    let (status, result) = match call.status {
        ToolCallStatus::Requested | ToolCallStatus::Running => ("running", None),
        ToolCallStatus::Waiting => ("waiting", None),
        ToolCallStatus::Cancelled => ("error", Some("cancelled".to_owned())),
        ToolCallStatus::Finished | ToolCallStatus::Failed | ToolCallStatus::Other => {
            let status = if failed && text.to_ascii_lowercase().contains("denied") {
                "denied"
            } else if failed {
                "error"
            } else {
                "done"
            };
            (status, Some(excerpt(text)))
        }
    };
    TranscriptItem::Tool {
        name: call.name.clone(),
        status: status.to_owned(),
        summary: call_summary(&arguments),
        result: result.filter(|text| !text.is_empty()),
    }
}

/// A tool result for the panel.
fn excerpt(output: &str) -> String {
    let summary = result_summary(output);
    let body: String = output.trim().chars().take(MAX_EXCERPT).collect();
    if body.is_empty() || body == summary {
        summary
    } else {
        format!(
            "{summary}
{body}"
        )
    }
}

/// A one-line description of a tool call's arguments.
#[must_use]
pub fn call_summary(arguments: &serde_json::Value) -> String {
    let field = |key: &str| arguments.get(key).and_then(serde_json::Value::as_str);
    let text = ["text", "query", "conversation", "message", "target", "url"]
        .iter()
        .find_map(|key| field(key))
        .map_or_else(|| compact_arguments(arguments), str::to_owned);
    first_line(&text, SUMMARY_CHARS)
}

/// A one-line description of a tool's output: a count for JSON lists (or
/// objects holding one), the first line of anything else.
#[must_use]
pub fn result_summary(output: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return first_line(output, SUMMARY_CHARS);
    };
    let count = |items: &[serde_json::Value], noun: &str| match items.len() {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    };
    match &value {
        serde_json::Value::Array(items) => count(items, "item"),
        serde_json::Value::Object(map) => {
            for (key, noun) in [("messages", "message"), ("channels", "conversation")] {
                if let Some(serde_json::Value::Array(items)) = map.get(key) {
                    return count(items, noun);
                }
            }
            for key in [
                "error", "message", "status", "result", "preview", "path", "title",
            ] {
                if let Some(serde_json::Value::String(text)) = map.get(key) {
                    return first_line(&format!("{key}: {text}"), SUMMARY_CHARS);
                }
            }
            first_line(&compact_arguments(&value), SUMMARY_CHARS)
        }
        other => first_line(&other.to_string(), SUMMARY_CHARS),
    }
}

/// Arguments as compact `key=value` pairs.
fn compact_arguments(arguments: &serde_json::Value) -> String {
    arguments.as_object().map_or_else(String::new, |map| {
        map.iter()
            .map(|(key, value)| match value {
                serde_json::Value::String(text) => format!("{key}={text}"),
                other => format!("{key}={other}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// The first line of `text`, cut to `max` characters.
#[must_use]
pub fn first_line(text: &str, max: usize) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() > max {
        let mut cut: String = line.chars().take(max).collect();
        cut.push('…');
        cut
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calls_and_results_fit_on_a_line() {
        assert_eq!(
            call_summary(&json!({ "limit": 5, "conversation": "#general" })),
            "#general"
        );
        assert_eq!(result_summary(r#"{"messages":[{},{}]}"#), "2 messages");
        assert_eq!(result_summary("policy: no\nmore"), "policy: no");
    }
}
