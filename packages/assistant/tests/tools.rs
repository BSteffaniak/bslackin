//! The assistant's tools: writes always go through the app.

use std::sync::Arc;

use bcode_session_bridge::models::{ToolOutcome, ToolPolicy};
use bslackin_assistant::bridge;
use bslackin_assistant::tools::{ToolEnv, descriptors, invoke};
use bslackin_assistant_models::{AssistantEvent, HostQuery};
use bslackin_client::testing::FakeSlack;
use bslackin_config::Profile;
use bslackin_engine::{Caller, Paths, Session, SessionOptions, Write};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use serde_json::json;
use tokio::sync::mpsc;

async fn world() -> (
    FakeSlack,
    ToolEnv,
    mpsc::UnboundedReceiver<AssistantEvent>,
    tempfile::TempDir,
) {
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
    // The app's session, which the policy does not bind.
    options.caller = Caller::Interactive;
    let session =
        Session::with_store("work", &Profile::default(), Arc::new(store), options).unwrap();
    let (events, receiver) = mpsc::unbounded_channel();
    (fake, ToolEnv::new(Arc::new(session), events), receiver, dir)
}

#[tokio::test]
async fn a_declined_write_posts_nothing() {
    let (fake, env, mut events, _dir) = world().await;
    let arguments = r##"{"conversation":"#general","text":"hi"}"##;
    let app = async {
        let Some(AssistantEvent::Host(request)) = events.recv().await else {
            panic!("the app was not asked");
        };
        assert!(matches!(&request.query, HostQuery::Act(w) if matches!(**w, Write::Send { .. })));
        request.reply.send(Err("the user declined".into())).unwrap();
    };
    let (outcome, ()) = tokio::join!(invoke(&env, "bslackin.send_message", arguments), app);
    assert!(matches!(outcome, ToolOutcome::Failed { code, .. } if code == "declined"));
    assert!(fake.calls_to("chat.postMessage").is_empty());
}

#[tokio::test]
async fn a_model_cannot_confirm_a_deletion_itself() {
    let (fake, env, mut events, _dir) = world().await;
    let arguments = r#"{"message":"C0000000001:5.000001","confirmed":true}"#;
    let app = async {
        let Some(AssistantEvent::Host(request)) = events.recv().await else {
            panic!("the app was not asked");
        };
        drop(request);
    };
    let (outcome, ()) = tokio::join!(invoke(&env, "bslackin.delete_message", arguments), app);
    assert!(matches!(outcome, ToolOutcome::Failed { code, .. } if code == "unavailable"));
    assert!(fake.calls_to("chat.delete").is_empty());
}

#[test]
fn the_agent_gets_only_slack_tools_unless_configured() {
    let profile = bridge::profile(&[]);
    assert!(
        profile
            .tools
            .iter()
            .all(|tool| tool.starts_with("bslackin."))
    );
    let more = bridge::profile(&["web.search".to_owned()]);
    assert_eq!(more.tools.len(), profile.tools.len() + 1);
}

#[test]
fn every_write_waits_for_the_app() {
    let tools = descriptors(u32::MAX);
    let policy = |name: &str| tools.iter().find(|t| t.name == name).map(|t| t.policy);
    assert_eq!(
        policy("bslackin.send_message"),
        Some(ToolPolicy::HostConfirmed)
    );
    assert_eq!(policy("bslackin.draft"), Some(ToolPolicy::ReadOnly));
}

#[test]
fn bcode_accepts_the_tools() {
    use bcode_tool::client_tool::{ClientToolDescriptor, validate_client_tool_registration};
    let tools: Vec<ClientToolDescriptor> = descriptors(u32::MAX)
        .iter()
        .map(|tool| serde_json::from_value(serde_json::to_value(tool).unwrap()).unwrap())
        .collect();
    validate_client_tool_registration(bridge::APP_ID, &tools).unwrap();
}

#[test]
fn the_instructions_name_real_tools() {
    let tools = descriptors(u32::MAX);
    let profile = bridge::profile(&[]);
    let text = serde_json::to_string(&profile).unwrap();
    let named = text.split("bslackin.").skip(1).map(|rest| {
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '_'));
        &rest[..end.unwrap_or(rest.len())]
    });
    for name in named.filter(|name| *name != "slack") {
        assert!(
            tools.iter().any(|t| t.name == format!("bslackin.{name}")),
            "{name}"
        );
    }
}

/// Some providers reject the whole turn over one loose schema.
#[test]
fn every_schema_passes_strict_mode() {
    for tool in descriptors(u32::MAX) {
        let strict = bcode_openai_responses::strict_schema(&tool.input_schema);
        assert!(strict.is_ok(), "{}: {strict:?}", tool.name);
    }
}
