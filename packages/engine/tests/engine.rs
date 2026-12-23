//! The engine against a fake Slack.

use std::sync::Arc;
use std::time::Duration;

use bslackin_client::testing::{FakeSlack, event};
use bslackin_config::{Policy, Profile};
use bslackin_engine::{
    Caller, EngineError, Happening, HistoryOptions, ListenOptions, LiveSource, LiveUpdate, Open,
    Pace, Paths, Session, SessionOptions, Target, UnreadOptions, View, Viewer, Write, WriteOptions,
    now,
};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;

const GENERAL: &str = "C0000000001";
const DM: &str = "D0000000001";
const ME: &str = "U0000000001";
const ANN: &str = "U0000000002";
const BOB: &str = "U0000000003";

struct World {
    fake: FakeSlack,
    store: Arc<MemoryStore>,
    dir: TempDir,
}

impl World {
    async fn new() -> Self {
        let fake = FakeSlack::start().await;
        fake.on(
            "auth.test",
            json!({ "user_id": ME, "user": "me", "team": "Acme" }),
        );
        let person = |id: &str, name: &str, shown: &str| json!({ "id": id, "name": name, "profile": { "display_name": shown } });
        fake.on(
            "users.list",
            json!({ "members": [
                person(ME, "me", "Me"),
                person(ANN, "ann", "Ann Lee"),
                // Bob shows himself under Ann's handle.
                person(BOB, "bob", "ann"),
            ] }),
        );
        fake.on(
            "users.conversations",
            json!({ "channels": [
                { "id": GENERAL, "name": "general" },
                { "id": DM, "is_im": true, "user": ANN },
            ] }),
        );
        let store = MemoryStore::default();
        store
            .set("work", SecretKind::User, &Secret::new("xoxp-1"))
            .unwrap();
        Self {
            fake,
            store: Arc::new(store),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn session(&self, policy: Policy, caller: Caller) -> Session {
        self.open(caller, |profile| profile.policy = policy)
    }

    fn session_with(&self, change: impl FnOnce(&mut Profile)) -> Session {
        self.open(Caller::Headless, change)
    }

    fn open(&self, caller: Caller, change: impl FnOnce(&mut Profile)) -> Session {
        let mut profile = Profile {
            client_id: Some("1.2".into()),
            ..Profile::default()
        };
        change(&mut profile);
        let mut options = SessionOptions::new(Paths {
            config: self.dir.path().join("config"),
            cache: self.dir.path().join("cache"),
        });
        options.base = self.fake.base();
        options.caller = caller;
        Session::with_store("work", &profile, self.store.clone(), options).unwrap()
    }

    fn reader(&self) -> Session {
        self.session(Policy::default(), Caller::Headless)
    }

    fn writer(&self) -> Session {
        self.session(writable(), Caller::Headless)
    }
}

fn writable() -> Policy {
    Policy {
        read_only: false,
        ..Policy::default()
    }
}

async fn send(session: &Session, to: &str, options: WriteOptions) -> Result<String, EngineError> {
    let to = session.place(&Target::parse(to)?).await?;
    let write = Write::Send {
        to,
        text: "hi".into(),
        thread_ts: None,
        broadcast: false,
    };
    let result = session.write(write, options).await?;
    Ok(result.r#ref.unwrap_or_default())
}

fn limit(limit: usize) -> HistoryOptions {
    HistoryOptions {
        limit,
        ..HistoryOptions::default()
    }
}

#[tokio::test]
async fn history_is_oldest_first_with_names() {
    let world = World::new().await;
    world.fake.on(
        "conversations.history",
        json!({ "messages": [
            { "ts": "2.0", "user": ANN, "text": format!("<@{ME}> in <#{GENERAL}>") },
            { "ts": "1.0", "user": ME, "text": "first" },
        ] }),
    );
    let session = world.reader();
    let place = session
        .place(&Target::parse("#general").unwrap())
        .await
        .unwrap();
    let view = session.history(&place, &limit(10)).await.unwrap();
    assert_eq!(view.messages[0].text, "first");
    let last = &view.messages[1];
    assert_eq!(last.text, "@Me in #general");
    assert_eq!(last.user_name, "Ann Lee");
    assert_eq!(last.r#ref, format!("{GENERAL}:2.0"));
    assert_eq!(last.time, "1970-01-01T00:00:02Z");
}

#[tokio::test]
async fn names_are_cached_but_messages_are_not() {
    let world = World::new().await;
    world.fake.on(
        "conversations.history",
        json!({ "messages": [{ "ts": "1.0", "user": ANN, "text": "top secret" }] }),
    );
    for _ in 0..2 {
        let session = world.reader();
        let place = session
            .place(&Target::parse("general").unwrap())
            .await
            .unwrap();
        session.history(&place, &limit(1)).await.unwrap();
    }
    assert_eq!(world.fake.calls_to("users.list").len(), 1);
    assert_eq!(world.fake.calls_to("users.conversations").len(), 1);
    for entry in std::fs::read_dir(world.dir.path().join("cache")).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("top secret") && !text.contains("xoxp"));
        #[cfg(unix)]
        if path.extension().is_some_and(|e| e == "json") {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}

#[tokio::test]
async fn a_handle_beats_someone_elses_display_name() {
    let world = World::new().await;
    let session = world.reader();
    assert_eq!(session.person("ann").await.unwrap().id, ANN);
    assert_eq!(session.person("Ann Lee").await.unwrap().id, ANN);
    let error = session.person("nobody").await.unwrap_err();
    assert!(matches!(error, EngineError::NotFound(_)));
}

#[tokio::test]
async fn a_thread_is_found_from_a_reply() {
    let world = World::new().await;
    world.fake.on(
        "conversations.replies",
        json!({ "messages": [{ "ts": "2.0", "thread_ts": "1.0", "user": ANN, "text": "reply" }] }),
    );
    world.fake.on(
        "conversations.replies",
        json!({ "messages": [
            { "ts": "1.0", "thread_ts": "1.0", "user": ME, "text": "parent" },
            { "ts": "2.0", "thread_ts": "1.0", "user": ANN, "text": "reply" },
        ] }),
    );
    let session = world.reader();
    let at = session
        .message_at(&Target::parse("#general:2.0").unwrap())
        .await
        .unwrap();
    let view = session.thread(&at, &limit(10)).await.unwrap();
    assert_eq!(view.messages.len(), 2);
    assert_eq!(
        world.fake.calls_to("conversations.replies")[1].args["ts"],
        "1.0"
    );
}

#[tokio::test]
async fn unread_skips_read_and_own_messages() {
    let world = World::new().await;
    // DMs are checked first.
    world.fake.on(
        "conversations.info",
        json!({ "channel": { "id": DM, "last_read": "5.0", "unread_count_display": 0 } }),
    );
    world.fake.on(
        "conversations.info",
        json!({ "channel": { "id": GENERAL, "last_read": "5.0" } }),
    );
    world.fake.on(
        "conversations.history",
        json!({ "messages": [
            { "ts": "8.0", "user": BOB, "subtype": "channel_join", "text": "joined" },
            { "ts": "7.0", "user": ME, "text": "mine" },
            { "ts": "6.0", "user": ANN, "text": "news" },
        ] }),
    );
    let options = UnreadOptions {
        places: vec![],
        limit: 10,
    };
    let unread = world.reader().unread(&options).await.unwrap();
    assert_eq!((unread.checked, unread.unchecked), (2, 0));
    assert_eq!(unread.channels.len(), 1);
    assert_eq!(unread.channels[0].name, "#general");
    assert_eq!(unread.channels[0].unread, 1);
    assert_eq!(
        world.fake.calls_to("conversations.history")[0].args["oldest"],
        "5.0"
    );
}

#[tokio::test]
async fn a_read_only_profile_posts_nothing() {
    let world = World::new().await;
    let session = world.reader();
    let error = send(&session, "#general", WriteOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::Policy(_)));
    // A person confirming on screen is not bound by the agents' policy.
    world.fake.on("chat.postMessage", json!({ "ts": "9.0" }));
    let person = world.session(Policy::default(), Caller::Interactive);
    let sent = send(&person, "#general", WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(sent, format!("{GENERAL}:9.0"));
    assert_eq!(world.fake.calls_to("chat.postMessage").len(), 1);
}

#[tokio::test]
async fn a_dry_run_changes_nothing_and_says_whether_it_would_work() {
    let world = World::new().await;
    let options = WriteOptions {
        dry_run: true,
        confirmed: false,
    };
    // Bob has no open DM: a dry run must not open one either.
    send(&world.writer(), "@bob", options).await.unwrap();
    send(&world.reader(), "@bob", options).await.unwrap();
    for method in ["chat.postMessage", "conversations.open"] {
        assert!(world.fake.calls_to(method).is_empty(), "{method}");
    }
}

#[tokio::test]
async fn a_new_dm_is_opened_and_policy_uses_the_handle() {
    let world = World::new().await;
    world.fake.on(
        "conversations.open",
        json!({ "channel": { "id": "D0000000009" } }),
    );
    world.fake.on("chat.postMessage", json!({ "ts": "9.0" }));
    let policy = Policy {
        channels: Some(["@bob".to_owned()].into()),
        ..writable()
    };
    let session = world.session(policy, Caller::Headless);
    let sent = send(&session, "@bob", WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(sent, "D0000000009:9.0");
    let refused = send(&session, "@ann", WriteOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Policy(_)));
}

#[tokio::test]
async fn deleting_needs_confirmation() {
    let world = World::new().await;
    world.fake.on("chat.delete", json!({}));
    let session = world.writer();
    let at = session
        .message_at(&Target::parse("#general:1.0").unwrap())
        .await
        .unwrap();
    let write = Write::Delete { at };
    let refused = session.write(write.clone(), WriteOptions::default()).await;
    assert!(matches!(refused, Err(EngineError::Policy(_))));
    assert!(world.fake.calls_to("chat.delete").is_empty());
    let confirmed = WriteOptions {
        confirmed: true,
        dry_run: false,
    };
    session.write(write, confirmed).await.unwrap();
    assert_eq!(world.fake.calls_to("chat.delete").len(), 1);
}

#[tokio::test]
async fn an_expiring_token_is_renewed_once_and_saved() {
    let world = World::new().await;
    let old = json!({
        "access_token": "xoxe.xoxp-old", "refresh_token": "xoxe-1", "expires_at": now() + 5,
    });
    world
        .store
        .set("work", SecretKind::User, &Secret::new(old.to_string()))
        .unwrap();
    world.fake.on(
        "oauth.v2.access",
        json!({ "access_token": "xoxe.xoxp-new", "refresh_token": "xoxe-2", "expires_in": 43200 }),
    );
    // Two processes: the second sees the first one's renewal.
    let (first, second) = (world.reader(), world.reader());
    let (a, b) = tokio::join!(first.whoami(), second.whoami());
    a.unwrap();
    b.unwrap();
    let renewals = world.fake.calls_to("oauth.v2.access");
    assert_eq!(renewals.len(), 1);
    assert_eq!(renewals[0].args["refresh_token"], "xoxe-1");
    assert!(!renewals[0].args.contains_key("client_secret"));
    for call in world.fake.calls_to("auth.test") {
        assert_eq!(call.token.as_deref(), Some("xoxe.xoxp-new"));
    }
    let saved = world.store.get("work", SecretKind::User).unwrap().unwrap();
    let saved: Value = serde_json::from_str(saved.expose()).unwrap();
    assert_eq!(saved["refresh_token"], "xoxe-2");
}

async fn next(rx: &mut mpsc::Receiver<LiveUpdate>) -> LiveUpdate {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn live_events_leave_out_other_peoples() {
    let world = World::new().await;
    world
        .store
        .set("work", SecretKind::App, &Secret::new("xapp-1-A1-x"))
        .unwrap();
    let message = |channel: &str, text: &str| json!({ "type": "message", "channel": channel, "user": ANN, "ts": "1.0", "text": text });
    world.fake.socket(vec![
        json!({ "type": "hello" }),
        // A teammate's DM, on the shared app's stream.
        event("E1", BOB, &message("D0000000008", "private")),
        // A shared channel, reported once under the teammate.
        event("E2", BOB, &message(GENERAL, "shared")),
        event("E3", ME, &message(DM, "for me")),
    ]);
    let session = world.reader();
    let (tx, mut rx) = mpsc::channel(16);
    let options = ListenOptions::default();
    let read = async {
        assert_eq!(
            next(&mut rx).await,
            LiveUpdate::Connected(LiveSource::Socket)
        );
        let mut texts = Vec::new();
        while texts.len() < 2 {
            if let LiveUpdate::Event(event) = next(&mut rx).await {
                texts.push(event.message.unwrap().text);
            }
        }
        drop(rx);
        texts
    };
    let (listened, texts) = tokio::join!(session.listen(&options, tx), read);
    listened.unwrap();
    assert_eq!(texts, ["shared", "for me"]);
}

/// Collect message texts until there are `count`.
async fn texts(rx: &mut mpsc::Receiver<LiveUpdate>, count: usize) -> Vec<String> {
    let mut texts = Vec::new();
    while texts.len() < count {
        if let LiveUpdate::Event(event) = next(rx).await {
            texts.push(event.message.unwrap().text);
        }
    }
    texts
}

fn listen(session: Session) -> mpsc::Receiver<LiveUpdate> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move { session.listen(&ListenOptions::default(), tx).await });
    rx
}

#[tokio::test]
async fn windows_share_one_connection_and_take_over_from_each_other() {
    let world = World::new().await;
    world
        .store
        .set("work", SecretKind::App, &Secret::new("xapp-1-A1-x"))
        .unwrap();
    let message = |text: &str| json!({ "type": "message", "channel": GENERAL, "user": ANN, "ts": "1.0", "text": text });
    let opened = || world.fake.calls_to("apps.connections.open").len();

    // The first connection ends without news.
    world.fake.socket(vec![json!({ "type": "hello" })]);
    let mut first = listen(world.reader());
    let mut second = listen(world.reader());
    tokio::time::sleep(Duration::from_millis(600)).await;
    world.fake.socket(vec![
        json!({ "type": "hello" }),
        event("E1", ME, &message("one")),
    ]);
    let (a, b) = tokio::join!(texts(&mut first, 1), texts(&mut second, 1));
    assert_eq!((a, b), (vec!["one".to_owned()], vec!["one".to_owned()]));
    #[cfg(unix)]
    for entry in std::fs::read_dir(world.dir.path().join("cache")).unwrap() {
        use std::os::unix::fs::PermissionsExt as _;
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "hub") {
            let mode = entry.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "holds a secret");
        }
    }

    // Whichever of them has the connection, the other carries on alone.
    drop(first);
    world.fake.socket(vec![
        json!({ "type": "hello" }),
        event("E2", ME, &message("two")),
    ]);
    assert_eq!(texts(&mut second, 1).await, ["two"]);
    assert!(opened() >= 2);
}

#[tokio::test]
async fn a_hub_learns_who_joins_and_says_what_to_read() {
    use bslackin_engine::hub::{Address, Devices, Hub};
    use switchy_http::net::TcpListener;

    let world = World::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let address = Address::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let devices = Devices::new(&world.dir.path().join("hub"));
    let hub = Hub::team(&world.fake.base(), "xapp-1", address.clone(), devices);
    let served = hub.clone();
    tokio::spawn(async move { served.serve(&listener).await });

    let own = "D0000000007";
    world
        .fake
        .on("conversations.open", json!({ "channel": { "id": own } }));
    world
        .fake
        .on("chat.postMessage", json!({ "channel": own, "ts": "5.0" }));
    world.fake.on("chat.delete", json!({ "ok": true }));
    let refused = world.writer().connect_hub(&address).await;
    assert!(matches!(refused, Err(EngineError::Policy(_))));

    // Slack reports the posted code to the hub.
    let echo = async {
        let posted = loop {
            if let Some(call) = world.fake.calls_to("chat.postMessage").pop() {
                break call;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let message = json!({ "type": "message", "channel": own, "user": ME, "ts": "5.0", "text": posted.args["text"] });
        world
            .fake
            .socket(vec![json!({ "type": "hello" }), event("E1", ME, &message)]);
        tokio::spawn(async move { hub.run().await });
    };
    let session = world.session(Policy::default(), Caller::Interactive);
    let (connected, ()) = tokio::join!(session.connect_hub(&address), echo);
    connected.unwrap();
    assert_eq!(world.fake.calls_to("chat.delete")[0].args["ts"], "5.0");
    let token = world.store.get("work", SecretKind::Hub).unwrap();
    assert!(token.is_some());

    // From now on live updates come through the hub.
    world.fake.on(
        "conversations.history",
        json!({ "messages": [
            { "ts": "7.0", "user": ANN, "text": "second" },
            { "ts": "6.5", "user": ANN, "text": "not asked for" },
            { "ts": "6.0", "user": ANN, "text": "first" },
        ] }),
    );
    let session = world.session_with(|profile| profile.hub = Some(address.to_string()));
    let mut rx = listen(session);
    let message = |ts: &str| json!({ "type": "message", "channel": GENERAL, "user": ANN, "ts": ts, "text": "x" });
    let gone = json!({ "type": "message", "subtype": "message_deleted", "channel": GENERAL, "deleted_ts": "4.0" });
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.fake.socket(vec![
        json!({ "type": "hello" }),
        event("E2", ME, &message("6.0")),
        event("E3", ME, &message("7.0")),
        event("E4", ME, &gone),
    ]);
    assert_eq!(texts(&mut rx, 2).await, ["first", "second"]);
    let LiveUpdate::Event(deleted) = next(&mut rx).await else {
        panic!("not an event")
    };
    assert_eq!(deleted.event, "message_deleted");
    assert_eq!(deleted.payload.unwrap()["deleted_ts"], "4.0");
    let read = world.fake.calls_to("conversations.history");
    assert_eq!(read.len(), 1, "read together");
    assert_eq!(read[0].token.as_deref(), Some("xoxp-1"));
}

#[tokio::test]
async fn without_an_app_token_named_conversations_are_polled() {
    let world = World::new().await;
    world.fake.on(
        "conversations.history",
        json!({ "messages": [{ "ts": "9999999999.0", "user": ANN, "text": "new" }] }),
    );
    let session = world.reader();
    let (tx, _rx) = mpsc::channel(1);
    let nowhere = session.listen(&ListenOptions::default(), tx).await;
    assert!(matches!(nowhere, Err(EngineError::Invalid(_))));

    let place = session
        .place(&Target::parse("#general").unwrap())
        .await
        .unwrap();
    let options = ListenOptions {
        places: vec![place],
    };
    let (tx, mut rx) = mpsc::channel(16);
    let read = async {
        assert_eq!(
            next(&mut rx).await,
            LiveUpdate::Connected(LiveSource::Polling)
        );
        let update = next(&mut rx).await;
        drop(rx);
        update
    };
    let (listened, update) = tokio::join!(session.listen(&options, tx), read);
    listened.unwrap();
    assert!(matches!(update, LiveUpdate::Event(e) if e.message.as_ref().unwrap().text == "new"));
}

#[tokio::test]
async fn browser_sign_in_ignores_strangers_and_needs_no_client_secret() {
    use bslackin_engine::login::{Callback, SignIn};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    async fn visit(path: String) -> String {
        let mut stream = tokio::net::TcpStream::connect("127.0.0.1:17653")
            .await
            .unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }

    let fake = FakeSlack::start().await;
    fake.on(
        "oauth.v2.access",
        json!({ "app_id": "A1", "authed_user": { "access_token": "xoxp-new" } }),
    );
    fake.on("auth.test", json!({ "user_id": ME }));
    let sign_in = SignIn::new("12.34").unwrap();
    let url = sign_in.url();
    let state = url
        .split("&state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let callback = Callback::listen().await.unwrap();
    let browser = async {
        // Another page guessing at the port must not end the sign-in.
        assert!(
            visit("/callback?code=evil&state=guess".into())
                .await
                .contains("404")
        );
        assert!(visit("/favicon.ico".into()).await.contains("404"));
        assert!(
            visit(format!("/callback?code=good&state={state}"))
                .await
                .contains("200 OK")
        );
    };
    let (code, ()) = tokio::join!(callback.wait(&sign_in), browser);
    let tokens = sign_in.finish(&fake.base(), &code.unwrap()).await.unwrap();
    assert_eq!(tokens.identity(&fake.base()).await.unwrap().user_id, ME);
    assert_eq!(tokens.app_id(), Some("A1"));
    let exchange = &fake.calls_to("oauth.v2.access")[0];
    assert_eq!(exchange.args["code"], "good");
    assert!(exchange.args.contains_key("code_verifier"));
    assert!(!exchange.args.contains_key("client_secret"));
    assert_eq!(
        fake.calls_to("auth.test")[0].token.as_deref(),
        Some("xoxp-new")
    );
}

#[tokio::test]
async fn an_app_token_is_saved_only_when_slack_accepts_it() {
    use bslackin_engine::login::{app_settings_url, save_app_token};
    let fake = FakeSlack::start().await;
    let store = MemoryStore::default();
    let saved = || store.get("work", SecretKind::App).unwrap().is_some();
    assert!(
        save_app_token(&fake.base(), &store, "work", "xoxp-1")
            .await
            .is_err()
    );
    assert!(fake.calls().is_empty(), "a wrong kind of token is not sent");
    // Refused, then accepted.
    fake.fail("apps.connections.open", "missing_scope");
    fake.on("apps.connections.open", json!({ "url": "wss://x.example" }));
    assert!(
        save_app_token(&fake.base(), &store, "work", "xapp-1")
            .await
            .is_err()
    );
    assert!(!saved());
    save_app_token(&fake.base(), &store, "work", " xapp-1 ")
        .await
        .unwrap();
    assert!(saved());

    assert_eq!(
        app_settings_url(Some("A1")),
        "https://api.slack.com/apps/A1/general"
    );
    for unknown in [None, Some(""), Some("../evil")] {
        assert_eq!(app_settings_url(unknown), "https://api.slack.com/apps");
    }
}

/// Quick, so that a test sees several rounds.
const QUICK: Pace = Pace {
    newest: Duration::from_millis(60),
    reads: Duration::from_millis(20),
    presence: Duration::from_millis(20),
};

fn general() -> Open {
    Open {
        channel: GENERAL.to_owned(),
        root: None,
    }
}

fn messages(text: &str) -> Value {
    json!({ "messages": [{ "ts": "5.0", "user": ANN, "text": text }] })
}

/// The first happening `wanted` recognizes.
async fn happens<T>(
    feed: &mut bmux_feeds::Feed<Happening>,
    mut wanted: impl FnMut(Happening) -> Option<T>,
) -> T {
    let found = async {
        loop {
            let happening = feed.next().await.expect("still following");
            if let Some(found) = wanted(happening) {
                return found;
            }
        }
    };
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, found).await.expect("in time")
}

fn newest(happening: Happening) -> Option<String> {
    match happening {
        Happening::Newest(open, history) => {
            assert_eq!(open, general());
            Some(history.messages[0].text.clone())
        }
        _ => None,
    }
}

#[tokio::test]
async fn without_live_events_what_is_open_is_still_followed() {
    let world = World::new().await;
    world.fake.on("conversations.history", messages("first"));
    let viewer = Viewer::new(QUICK);
    viewer.show(View {
        open: vec![general()],
        ..View::default()
    });
    let mut feed = Arc::new(world.reader()).follow(&viewer);
    let why = |h| match h {
        Happening::NotLive(why) => Some(why.to_string()),
        _ => None,
    };
    assert!(happens(&mut feed, why).await.contains("app-level token"));
    assert_eq!(happens(&mut feed, newest).await, "first");
    // The same again is not news; something else is.
    world.fake.on("conversations.history", messages("second"));
    assert_eq!(happens(&mut feed, newest).await, "second");

    // Nobody looking: nothing is asked.
    viewer.set_looking(false);
    let quiet = Duration::from_millis(200);
    assert!(tokio::time::timeout(quiet, feed.next()).await.is_err());
    let asked = world.fake.calls_to("conversations.history").len();
    assert!(tokio::time::timeout(quiet, feed.next()).await.is_err());
    assert_eq!(
        world.fake.calls_to("conversations.history").len(),
        asked,
        "no requests in the background"
    );
    // Asked for, it is told even if it is what it was.
    viewer.check();
    assert_eq!(happens(&mut feed, newest).await, "second");

    drop(viewer);
    let ended = tokio::time::timeout(Duration::from_secs(5), feed.next()).await;
    assert!(matches!(ended, Ok(None)), "{ended:?}");
}

#[tokio::test]
async fn reads_and_presence_are_told_for_what_is_listed() {
    let world = World::new().await;
    world.fake.on(
        "conversations.info",
        json!({ "channel": { "id": GENERAL, "name": "general", "last_read": "1.0" } }),
    );
    world
        .fake
        .on("conversations.history", json!({ "messages": [] }));
    world
        .fake
        .on("users.getPresence", json!({ "presence": "active" }));
    let viewer = Viewer::new(QUICK);
    let mut feed = Arc::new(world.reader()).follow(&viewer);
    viewer.show(View {
        conversations: vec![DM.to_owned(), GENERAL.to_owned()],
        people: vec![ANN.to_owned(), BOB.to_owned()],
        ..View::default()
    });
    let (mut read, mut present) = (Vec::new(), Vec::new());
    happens(&mut feed, |happening| {
        match happening {
            Happening::Reads(channel, _) => read.push(channel),
            Happening::Presence(user, active) => present.push((user, active)),
            _ => {}
        }
        (read.len() >= 2 && present.len() >= 2).then_some(())
    })
    .await;
    assert_eq!(read[..2], [DM, GENERAL], "in the order given");
    present.sort();
    assert_eq!(present, [(ANN.to_owned(), true), (BOB.to_owned(), true)]);
    // Only a change is told again.
    world
        .fake
        .on("users.getPresence", json!({ "presence": "away" }));
    let away = |h| match h {
        Happening::Presence(_, active) => Some(active),
        _ => None,
    };
    assert!(!happens(&mut feed, away).await);
}
