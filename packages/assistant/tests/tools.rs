//! The assistant's tools: writes always go through the app.

use std::sync::Arc;

use bcode_session_bridge_assistant::testing::{scripted, tool_call};
use bcode_session_bridge_assistant::tools::descriptors;
use bcode_session_bridge_assistant::{Host, Tools as _};
use bslackin_assistant::{Assistant, SlackTools, application};
use bslackin_assistant_models::{AssistantEvent, HostQuery};
use bslackin_client::testing::FakeSlack;
use bslackin_config::Profile;
use bslackin_engine::{Caller, Paths, Session, SessionOptions, Write};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use serde_json::json;
use tokio::sync::mpsc;

async fn world() -> (
    FakeSlack,
    SlackTools,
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
    (
        fake,
        SlackTools::new(Arc::new(session), Host::new(events)),
        receiver,
        dir,
    )
}

#[tokio::test]
async fn a_declined_write_posts_nothing() {
    let (fake, env, mut events, _dir) = world().await;
    let arguments = json!({ "conversation": "#general", "text": "hi" });
    let app = async {
        let Some(AssistantEvent::Host(request)) = events.recv().await else {
            panic!("the app was not asked");
        };
        assert!(matches!(&request.query, HostQuery::Act(w) if matches!(**w, Write::Send { .. })));
        request.reply.send(Err("the user declined".into())).unwrap();
    };
    let (outcome, ()) = tokio::join!(env.call("send_message", arguments), app);
    assert_eq!(outcome.unwrap_err().message, "the user declined");
    assert!(fake.calls_to("chat.postMessage").is_empty());
}

#[tokio::test]
async fn a_model_cannot_confirm_a_deletion_itself() {
    let (fake, env, mut events, _dir) = world().await;
    let arguments = json!({ "message": "C0000000001:5.000001", "confirmed": true });
    let app = async {
        let Some(AssistantEvent::Host(request)) = events.recv().await else {
            panic!("the app was not asked");
        };
        drop(request);
    };
    let (outcome, ()) = tokio::join!(env.call("delete_message", arguments), app);
    assert_eq!(outcome.unwrap_err().code, "UNAVAILABLE");
    assert!(fake.calls_to("chat.delete").is_empty());
}

/// What bslackin tells Bcode when it connects.
#[tokio::test]
async fn bcode_is_told_of_slack_tools_only() {
    let (_fake, env, _events, dir) = world().await;
    let call = tool_call(
        "c1",
        "bslackin.search_messages",
        &json!({ "query": "launch", "count": 1 }),
    );
    let (bridge, events, requests) = scripted(application(Vec::new()), move |op, _| {
        if op == "submit" {
            vec![call.clone()]
        } else {
            Vec::new()
        }
    })
    .await;
    let (assistant, _) = Assistant::start(bridge, events, dir.path().to_path_buf(), |_| env)
        .await
        .unwrap();
    assistant
        .submit("hi", Vec::new(), None, None)
        .await
        .unwrap();
    let requests = requests.lock().unwrap().clone();
    let find = |op: &str| requests.iter().find(|r| r["op"] == op).unwrap();
    let profile = &find("register_tools")["profiles"][0];
    assert_eq!(profile["id"], "bslackin.slack");
    let tools = profile["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    assert!(
        tools
            .iter()
            .all(|tool| tool.as_str().unwrap().starts_with("bslackin."))
    );
    // Its conversations are the signed-in profile's.
    assert_eq!(
        find("create_session")["origin"]["context"]["profile"],
        "work"
    );
}

#[tokio::test]
async fn every_write_waits_for_the_app() {
    let (_fake, env, _events, _dir) = world().await;
    for tool in descriptors("bslackin", &env.specs(), u32::MAX) {
        let spec = env
            .specs()
            .into_iter()
            .find(|spec| tool.name == format!("bslackin.{}", spec.name))
            .unwrap();
        let policy = serde_json::to_value(tool.policy).unwrap();
        assert_eq!(policy == "read_only", spec.read_only, "{}", tool.name);
    }
    let writes = |name: &str| env.specs().iter().any(|s| s.name == name && !s.read_only);
    assert!(writes("send_message") && !writes("draft"));
}

#[tokio::test]
async fn bcode_accepts_the_tools() {
    use bcode_tool::client_tool::{ClientToolDescriptor, validate_client_tool_registration};
    let (_fake, env, _events, _dir) = world().await;
    let tools: Vec<ClientToolDescriptor> = descriptors("bslackin", &env.specs(), u32::MAX)
        .iter()
        .map(|tool| serde_json::from_value(serde_json::to_value(tool).unwrap()).unwrap())
        .collect();
    validate_client_tool_registration("bslackin", &tools).unwrap();
}

#[tokio::test]
async fn the_instructions_name_real_tools() {
    let (_fake, env, _events, _dir) = world().await;
    let text = application(Vec::new()).instructions;
    let named: Vec<&str> = text
        .split("bslackin.")
        .skip(1)
        .map(|rest| {
            let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '_'));
            &rest[..end.unwrap_or(rest.len())]
        })
        .collect();
    assert!(!named.is_empty());
    for name in named {
        assert!(env.specs().iter().any(|spec| spec.name == name), "{name}");
    }
}

/// Some providers reject the whole turn over one loose schema.
#[tokio::test]
async fn every_schema_passes_strict_mode() {
    let (_fake, env, _events, _dir) = world().await;
    for spec in env.specs() {
        let strict = bcode_openai_responses::strict_schema(&(spec.schema)());
        assert!(strict.is_ok(), "{}: {strict:?}", spec.name);
    }
}
