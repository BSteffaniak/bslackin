//! The MCP server against a fake Slack.

use std::sync::Arc;

use bslackin_client::testing::FakeSlack;
use bslackin_config::Profile;
use bslackin_engine::{Paths, Session, SessionOptions};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use serde_json::{Value, json};

async fn talk(fake: &FakeSlack, messages: &[Value]) -> Vec<Value> {
    let store = MemoryStore::default();
    store
        .set("work", SecretKind::User, &Secret::new("xoxp-1"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut options = SessionOptions::new(Paths {
        config: dir.path().join("config"),
        cache: dir.path().join("cache"),
    });
    options.base = fake.base();
    let session =
        Session::with_store("work", &Profile::default(), Arc::new(store), options).unwrap();
    let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
    let mut output = Vec::new();
    bslackin_mcp::serve(Arc::new(session), input.as_bytes(), &mut output)
        .await
        .unwrap();
    let mut replies: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    replies.sort_by_key(|reply| reply["id"].as_i64());
    replies
}

#[tokio::test]
async fn a_client_can_list_and_call_tools() {
    let fake = FakeSlack::start().await;
    fake.on(
        "auth.test",
        json!({ "user_id": "U0000000001", "user": "me", "team": "Acme" }),
    );
    fake.on("users.list", json!({ "members": [] }));
    fake.on(
        "users.conversations",
        json!({ "channels": [{ "id": "C0000000001", "name": "general" }] }),
    );
    let replies = talk(&fake, &[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "whoami" } }),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": "send_message", "arguments": { "conversation": "#general", "text": "hi" },
        } }),
        json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "nope" } }),
        json!({ "jsonrpc": "2.0", "id": 6, "method": "resources/list" }),
    ])
    .await;
    assert_eq!(replies.len(), 6);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        replies[1]["result"]["tools"].as_array().unwrap().len(),
        bslackin_tools::SPECS.len()
    );
    assert_eq!(replies[2]["result"]["isError"], false);
    assert!(
        replies[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Acme")
    );
    // A new profile is read-only, and the model is told why it was refused.
    assert_eq!(replies[3]["result"]["isError"], true);
    assert!(
        replies[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("read-only")
    );
    assert!(fake.calls_to("chat.postMessage").is_empty());
    assert_eq!(replies[4]["error"]["code"], -32602);
    assert_eq!(replies[5]["error"]["code"], -32601);
}

#[tokio::test]
async fn garbage_does_not_end_the_session() {
    let fake = FakeSlack::start().await;
    let replies = talk(
        &fake,
        &[
            json!("a string"),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
        ],
    )
    .await;
    assert_eq!(replies.last().unwrap()["result"], json!({}));
}
