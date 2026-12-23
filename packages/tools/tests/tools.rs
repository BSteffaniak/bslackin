//! The tools against a fake Slack.

use std::sync::Arc;

use bslackin_client::testing::FakeSlack;
use bslackin_config::{Policy, Profile};
use bslackin_engine::{Caller, Paths, Session, SessionOptions};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use bslackin_tools::{Call, invoke, prepare};
use serde_json::json;

async fn world(read_only: bool) -> (FakeSlack, Session, tempfile::TempDir) {
    let fake = FakeSlack::start().await;
    fake.on(
        "auth.test",
        json!({ "user_id": "U0000000001", "user": "me", "team": "Acme" }),
    );
    fake.on(
        "users.list",
        json!({ "members": [{ "id": "U0000000002", "name": "ann" }] }),
    );
    fake.on(
        "users.conversations",
        json!({ "channels": [{ "id": "C0000000001", "name": "general" }] }),
    );
    fake.on("chat.postMessage", json!({ "ts": "5.000001" }));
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
    options.caller = Caller::Headless;
    let profile = Profile {
        policy: Policy {
            read_only,
            ..Policy::default()
        },
        ..Profile::default()
    };
    let session = Session::with_store("work", &profile, Arc::new(store), options).unwrap();
    (fake, session, dir)
}

#[tokio::test]
async fn writes_obey_the_policy() {
    let (fake, session, _dir) = world(true).await;
    let arguments = json!({ "conversation": "#general", "text": "hi" });
    let error = invoke(&session, "send_message", arguments)
        .await
        .unwrap_err();
    assert_eq!(error.code, "policy");
    assert!(fake.calls_to("chat.postMessage").is_empty());
}

#[tokio::test]
async fn mentions_in_a_sent_message_notify() {
    let (fake, session, _dir) = world(false).await;
    let arguments = json!({ "conversation": "#general", "text": "hi @ann" });
    let done = invoke(&session, "send_message", arguments).await.unwrap();
    assert_eq!(done["ref"], "C0000000001:5.000001");
    assert_eq!(
        fake.calls_to("chat.postMessage")[0].args["text"],
        "hi <@U0000000002>"
    );
}

#[tokio::test]
async fn preparing_a_write_performs_nothing() {
    let (fake, session, _dir) = world(false).await;
    let arguments = json!({ "conversation": "#general", "text": "hi" });
    let call = prepare(&session, "send_message", arguments).await.unwrap();
    assert!(matches!(call, Call::Write(..)));
    assert!(fake.calls_to("chat.postMessage").is_empty());
}

#[tokio::test]
async fn deleting_needs_the_users_word() {
    let (fake, session, _dir) = world(false).await;
    let arguments = json!({ "message": "C0000000001:5.000001", "confirmed": false });
    let error = invoke(&session, "delete_message", arguments)
        .await
        .unwrap_err();
    assert_eq!(error.code, "policy");
    assert!(fake.calls_to("chat.delete").is_empty());
}

#[tokio::test]
async fn bad_input_is_explained() {
    let (_fake, session, _dir) = world(false).await;
    let error = invoke(&session, "read_history", json!({ "channel": "x" }))
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid");
    let error = invoke(&session, "nope", json!({})).await.unwrap_err();
    assert_eq!(error.code, "unknown_tool");
}
