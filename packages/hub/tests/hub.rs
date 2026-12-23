//! The hub between a fake Slack and its clients.

use std::collections::BTreeSet;
use std::time::Duration;

use bslackin_client::testing::{FakeSlack, event};
use bslackin_hub::{Address, Devices, Frame, Hub, HubError, Joining, Kind, follow};
use serde_json::json;
use switchy_http::net::TcpListener;
use tokio::sync::mpsc;

const ANN: &str = "U0000000002";
const BOB: &str = "U0000000003";

async fn next(rx: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("a frame in time")
        .expect("a frame")
}

fn message(channel: &str, user: &str, ts: &str, text: &str) -> serde_json::Value {
    json!({ "type": "message", "channel": channel, "user": user, "ts": ts, "text": text })
}

struct Team {
    fake: FakeSlack,
    hub: Hub,
    address: Address,
    devices: Devices,
    _dir: tempfile::TempDir,
}

impl Team {
    async fn new() -> Self {
        let fake = FakeSlack::start().await;
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let address = Address::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let devices = Devices::new(dir.path());
        let hub = Hub::team(&fake.base(), "xapp-1", address.clone(), devices.clone());
        let served = hub.clone();
        tokio::spawn(async move { served.serve(&listener).await });
        Self {
            fake,
            hub,
            address,
            devices,
            _dir: dir,
        }
    }

    /// Connect to Slack, which then sends `events`.
    fn slack(&self, events: Vec<serde_json::Value>) {
        let mut script = vec![json!({ "type": "hello" })];
        script.extend(events);
        self.fake.socket(script);
        let hub = self.hub.clone();
        tokio::spawn(async move { hub.run().await });
    }

    fn follow(&self, token: &str) -> mpsc::Receiver<Frame> {
        let (tx, rx) = mpsc::channel(16);
        let (address, token) = (self.address.clone(), token.to_owned());
        tokio::spawn(async move { follow(&address, &token, &tx).await });
        rx
    }
}

#[tokio::test]
async fn a_code_in_a_direct_message_proves_who_joins() {
    let team = Team::new().await;
    let joining = Joining::start(&team.address).await.unwrap();
    let other = Joining::start(&team.address).await.unwrap();
    team.slack(vec![
        // Quoting it in a channel proves nothing.
        event(
            "E1",
            BOB,
            &message("C0000000001", BOB, "1.0", joining.code()),
        ),
        event(
            "E2",
            ANN,
            &message(
                "D0000000001",
                ANN,
                "2.0",
                &format!("code {}", joining.code()),
            ),
        ),
    ]);
    let (token, user) = joining.finish().await.unwrap();
    assert_eq!(user, ANN);
    assert_eq!(team.devices.find(&token).unwrap().unwrap().user, ANN);
    assert!(joining.finish().await.is_err(), "a claim works once");
    assert_ne!(other.code(), joining.code());
    let listed = format!("{:?}", team.devices.list().unwrap());
    assert!(!listed.contains(&token), "only its hash is kept");
}

#[test]
fn a_code_is_only_good_for_the_address_it_was_made_for() {
    let real = Address::parse("https://hub.example.com").unwrap();
    let same = Address::parse("https://HUB.example.com/").unwrap();
    let hostile = Address::parse("https://hub.example.com.evil.example").unwrap();
    let code = |address| bslackin_hub::proof(address, "nonce");
    assert_eq!(code(&real), code(&same));
    assert_ne!(code(&real), code(&hostile));
    for bad in [
        "http://hub.example.com",
        "hub.example.com",
        "https://a@hub.example.com",
        "https://hub.example.com?x=1",
        "ftp://hub.example.com",
    ] {
        assert!(Address::parse(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn people_hear_only_about_what_they_may_see_and_never_the_text() {
    let team = Team::new().await;
    let (_, ann) = team.devices.add(ANN).unwrap();
    let (_, bob) = team.devices.add(BOB).unwrap();
    let (mut ann, mut bob) = (team.follow(&ann), team.follow(&bob));
    assert!(matches!(next(&mut ann).await, Frame::Connecting));
    assert!(matches!(next(&mut bob).await, Frame::Connecting));
    let only = |users: &[&str]| {
        let users: BTreeSet<_> = users
            .iter()
            .map(|u| json!({ "user_id": u }).to_string())
            .collect();
        let users: Vec<serde_json::Value> = users
            .iter()
            .map(|u| serde_json::from_str(u).unwrap())
            .collect();
        json!({ "authorizations": users })
    };
    team.fake.on("apps.event.authorizations.list", only(&[BOB]));
    team.fake
        .on("apps.event.authorizations.list", only(&[ANN, BOB]));
    team.slack(vec![
        event(
            "E1",
            BOB,
            &message("D0000000009", BOB, "1.0", "bob's secret"),
        ),
        event("E2", BOB, &message("C0000000001", BOB, "2.0", "for both")),
        // Known from the last one.
        event("E3", ANN, &message("C0000000001", ANN, "3.0", "again")),
    ]);
    assert_eq!(next(&mut ann).await, Frame::Up);
    assert_eq!(next(&mut bob).await, Frame::Up);
    let mut seen = Vec::new();
    for (rx, count) in [(&mut ann, 2), (&mut bob, 3)] {
        for _ in 0..count {
            let frame = next(rx).await;
            assert!(!serde_json::to_string(&frame).unwrap().contains("secret"));
            let Frame::Notice { notice } = frame else {
                panic!("{frame:?}")
            };
            assert_eq!(notice.kind, Kind::New);
            seen.push(notice.ts);
        }
    }
    assert_eq!(seen, ["2.0", "3.0", "1.0", "2.0", "3.0"]);
    let asked = team.fake.calls_to("apps.event.authorizations.list");
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].args["event_context"], "context-E1");
}

#[tokio::test]
async fn when_slack_does_not_say_who_may_see_it_the_others_miss_it() {
    let team = Team::new().await;
    let (_, ann) = team.devices.add(ANN).unwrap();
    let mut ann = team.follow(&ann);
    assert!(matches!(next(&mut ann).await, Frame::Connecting));
    team.fake
        .fail("apps.event.authorizations.list", "internal_error");
    team.slack(vec![
        event("E1", BOB, &message("C0000000001", BOB, "1.0", "x")),
        event("E2", ANN, &message("C0000000001", ANN, "2.0", "y")),
    ]);
    assert_eq!(next(&mut ann).await, Frame::Up);
    assert!(matches!(next(&mut ann).await, Frame::Notice { notice } if notice.ts == "2.0"));
}

#[tokio::test]
async fn unknown_and_revoked_computers_are_refused() {
    let team = Team::new().await;
    let (tx, _rx) = mpsc::channel(1);
    let refused = follow(&team.address, "wrong", &tx).await;
    assert!(matches!(refused, Err(HubError::Refused)));
    let (_, token) = team.devices.add(ANN).unwrap();
    assert_eq!(team.devices.revoke(ANN).unwrap(), 1);
    let refused = follow(&team.address, &token, &tx).await;
    assert!(matches!(refused, Err(HubError::Refused)));
}

#[tokio::test]
async fn a_token_that_cannot_ask_who_sees_what_is_refused_at_the_start() {
    let team = Team::new().await;
    team.fake
        .fail("apps.event.authorizations.list", "missing_scope");
    team.fake
        .fail("apps.event.authorizations.list", "invalid_event_context");
    assert!(team.hub.check().await.is_err());
    team.hub.check().await.unwrap();
}
