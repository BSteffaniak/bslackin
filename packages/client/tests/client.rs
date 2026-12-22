//! The client against a fake Slack.

use std::sync::Arc;
use std::time::Duration;

use bslackin_client::models::File;
use bslackin_client::socket::{self, SocketUpdate};
use bslackin_client::testing::{FakeSlack, event};
use bslackin_client::{ClientError, NewMessage, SlackClient, StaticToken, Upload};
use serde_json::json;
use tokio::sync::mpsc;

fn client(fake: &FakeSlack) -> SlackClient {
    SlackClient::new(&fake.base(), Arc::new(StaticToken::new("xoxp-test"))).unwrap()
}

#[tokio::test]
async fn lists_follow_cursors_and_send_the_token() {
    let fake = FakeSlack::start().await;
    fake.on(
        "users.list",
        json!({ "members": [{ "id": "U1" }], "response_metadata": { "next_cursor": "two=" } }),
    );
    fake.on("users.list", json!({ "members": [{ "id": "U2" }] }));
    let users = client(&fake).users().await.unwrap();
    assert_eq!(users.len(), 2);
    let calls = fake.calls_to("users.list");
    assert_eq!(calls[1].args["cursor"], "two=");
    assert_eq!(calls[0].token.as_deref(), Some("xoxp-test"));
}

#[tokio::test]
async fn text_survives_encoding() {
    let fake = FakeSlack::start().await;
    fake.on("chat.postMessage", json!({ "ts": "1.2" }));
    let text = "a&b=c + 100% \u{1f389}\n<@U1>";
    let message = NewMessage {
        channel: "C1".into(),
        text: text.into(),
        ..NewMessage::default()
    };
    assert_eq!(client(&fake).post(&message).await.unwrap(), "1.2");
    assert_eq!(fake.calls()[0].args["text"], text);
}

#[tokio::test]
async fn short_rate_limits_are_waited_out_and_long_ones_reported() {
    let fake = FakeSlack::start().await;
    fake.rate_limit("auth.test", 1);
    fake.on("auth.test", json!({ "user_id": "U1" }));
    assert_eq!(client(&fake).identity().await.unwrap().user_id, "U1");
    assert_eq!(fake.calls().len(), 2);

    fake.rate_limit("users.info", 600);
    let error = client(&fake).user("U1").await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::RateLimited {
            retry_after: 600,
            ..
        }
    ));
}

#[tokio::test]
async fn refusals_carry_slacks_code() {
    let fake = FakeSlack::start().await;
    fake.fail("conversations.info", "channel_not_found");
    let error = client(&fake).conversation("C1").await.unwrap_err();
    assert!(error.is_not_found());
    fake.on(
        "files.info",
        json!({ "ok": false, "error": "missing_scope", "needed": "files:read" }),
    );
    let error = client(&fake).file("F1").await.unwrap_err();
    assert!(error.to_string().contains("files:read"), "{error}");
}

#[tokio::test]
async fn the_token_never_leaves_slack() {
    let fake = FakeSlack::start().await;
    let elsewhere = FakeSlack::start().await;
    elsewhere.serve("file", b"x");
    for url in [
        elsewhere.url("file"),
        "https://notslack.com/file".to_owned(),
        "https://slack.com.evil.example/file".to_owned(),
        "http://files.slack.com/file".to_owned(),
    ] {
        let file = File {
            url_private: Some(url.clone()),
            ..File::default()
        };
        let result = client(&fake).download(&file, &mut |_| Ok(())).await;
        assert!(matches!(result, Err(ClientError::Protocol(_))), "{url}");
    }
    assert!(elsewhere.calls().is_empty());
}

#[tokio::test]
async fn uploads_send_the_bytes_without_the_token() {
    let fake = FakeSlack::start().await;
    fake.on(
        "files.getUploadURLExternal",
        json!({ "upload_url": fake.url("put"), "file_id": "F1" }),
    );
    fake.serve("put", b"OK");
    fake.on("files.completeUploadExternal", json!({}));
    let upload = Upload {
        channel: "C1".into(),
        name: "a.txt".into(),
        bytes: b"hello".to_vec(),
        ..Upload::default()
    };
    assert_eq!(client(&fake).upload(upload).await.unwrap(), "F1");
    let put = &fake.calls_to("put")[0];
    assert_eq!(put.body, b"hello");
    assert_eq!(put.token, None);
    assert_eq!(
        fake.calls_to("files.completeUploadExternal")[0].args["channel_id"],
        "C1"
    );
}

#[tokio::test]
async fn the_socket_acknowledges_deduplicates_and_reconnects() {
    let fake = FakeSlack::start().await;
    let hello = json!({ "type": "hello" });
    let first = event("E1", "U1", &json!({ "type": "message", "channel": "C1" }));
    let second = event(
        "E2",
        "U1",
        &json!({ "type": "reaction_added", "item": { "channel": "C2" } }),
    );
    fake.socket(vec![
        hello.clone(),
        first.clone(),
        json!({ "type": "disconnect", "reason": "refresh_requested" }),
    ]);
    fake.socket(vec![hello, first, second]);
    let (tx, mut rx) = mpsc::channel(16);
    let base = fake.base();
    let task = tokio::spawn(async move { socket::listen(&base, "xapp-1", tx).await });
    let mut events = Vec::new();
    while events.len() < 2 {
        let update = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let SocketUpdate::Event(event) = update {
            events.push((event.id, event.channel.unwrap()));
        }
    }
    assert_eq!(
        events,
        [("E1".into(), "C1".into()), ("E2".into(), "C2".into())]
    );
    assert!(fake.acks().starts_with(&["env-E1".into(), "env-E1".into()]));
    drop(rx);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_refused_app_token_stops_the_socket() {
    let fake = FakeSlack::start().await;
    fake.fail("apps.connections.open", "invalid_auth");
    let (tx, _rx) = mpsc::channel(1);
    let error = socket::listen(&fake.base(), "xapp-1", tx)
        .await
        .unwrap_err();
    assert!(error.is_auth());
}
