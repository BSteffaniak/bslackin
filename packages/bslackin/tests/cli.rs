//! The real binary against a fake Slack.

use std::process::{Command, Output, Stdio};

use bslackin_client::testing::FakeSlack;
use serde_json::{Value, json};
use tempfile::TempDir;

struct World {
    fake: FakeSlack,
    dir: TempDir,
}

impl World {
    async fn new(policy: &str) -> Self {
        let fake = FakeSlack::start().await;
        fake.on(
            "users.list",
            json!({ "members": [{ "id": "U0000000002", "name": "ann" }] }),
        );
        fake.on(
            "users.conversations",
            json!({ "channels": [{ "id": "C0000000001", "name": "general" }] }),
        );
        let dir = tempfile::tempdir().unwrap();
        let config =
            format!("[profiles.ci]\nsecret-store = \"env\"\n[profiles.ci.policy]\n{policy}");
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        Self { fake, dir }
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bslackin"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path())
            .env("BSLACKIN_CONFIG_DIR", self.dir.path())
            .env("BSLACKIN_CACHE_DIR", self.dir.path().join("cache"))
            .env("BSLACKIN_USER_TOKEN", "xoxp-secret")
            .env("BSLACKIN_API_URL", self.fake.base())
            .stdin(Stdio::null());
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }
}

fn parse(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(bytes)))
}

#[tokio::test(flavor = "multi_thread")]
async fn history_prints_json_on_stdout() {
    let world = World::new("").await;
    world.fake.on(
        "conversations.history",
        json!({ "messages": [{ "ts": "1.0", "user": "U0000000002", "text": "hi" }] }),
    );
    let output = world.run(&["history", "#general", "--json"]).await;
    assert!(output.status.success());
    let value = parse(&output.stdout);
    assert_eq!(value["messages"][0]["ref"], "C0000000001:1.0");
    assert_eq!(value["messages"][0]["user_name"], "ann");
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_codes_and_json_errors_are_stable() {
    let world = World::new("").await;
    world
        .fake
        .on("conversations.list", json!({ "channels": [] }));
    world.fake.fail("auth.test", "invalid_auth");
    world.fake.rate_limit("search.messages", 600);
    for (args, code, kind) in [
        (vec!["history", "two words"], 2, "invalid"),
        (vec!["whoami"], 3, "auth"),
        (vec!["send", "#general", "hi"], 4, "policy"),
        (vec!["history", "#missing"], 5, "not_found"),
        (vec!["search", "x"], 6, "unavailable"),
    ] {
        let mut args = args;
        args.push("--json");
        let output = world.run(&args).await;
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(parse(&output.stderr)["error"]["kind"], kind, "{args:?}");
    }
    assert!(world.fake.calls_to("chat.postMessage").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_allowed_reply_goes_to_the_threads_parent() {
    let world = World::new("read-only = false\nchannels = [\"#general\"]").await;
    world.fake.on(
        "conversations.replies",
        json!({ "messages": [{ "ts": "2.0", "thread_ts": "1.0" }] }),
    );
    world.fake.on("chat.postMessage", json!({ "ts": "3.0" }));
    let output = world
        .run(&["reply", "#general:2.0", "on it", "--json"])
        .await;
    assert!(output.status.success());
    assert_eq!(parse(&output.stdout)["ref"], "C0000000001:3.0");
    assert_eq!(
        world.fake.calls_to("chat.postMessage")[0].args["thread_ts"],
        "1.0"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_loosen_the_policy() {
    let world = World::new("").await;
    let before = std::fs::read_to_string(world.dir.path().join("config.toml")).unwrap();
    let output = world.run(&["policy", "set", "--write"]).await;
    assert_eq!(output.status.code(), Some(4));
    let after = std::fs::read_to_string(world.dir.path().join("config.toml")).unwrap();
    assert_eq!(before, after);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_files_name_cannot_choose_the_folder() {
    let world = World::new("").await;
    world.fake.on(
        "files.info",
        json!({ "file": {
            "id": "F1", "name": "../../evil.txt", "url_private": world.fake.url("f1"),
        } }),
    );
    world.fake.serve("f1", b"data");
    let out = world.dir.path().join("downloads");
    std::fs::create_dir(&out).unwrap();
    let target = out.to_str().unwrap();
    let output = world.run(&["files", "get", "F1", "-o", target]).await;
    assert!(output.status.success());
    assert_eq!(std::fs::read(out.join("evil.txt")).unwrap(), b"data");
    // A second download does not overwrite the first.
    let again = world.run(&["files", "get", "F1", "-o", target]).await;
    assert!(!again.status.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_code_carries_the_app_and_the_hub() {
    let world = World::new("").await;
    let output = world.run(&["invite"]).await;
    assert_eq!(output.status.code(), Some(2), "signed in without an app");
    let config = "[profiles.ci]\nsecret-store = \"env\"\nclient-id = \"123.456\"\nhub = \"https://hub.example.com\"\n";
    std::fs::write(world.dir.path().join("config.toml"), config).unwrap();
    let output = world.run(&["invite", "--json"]).await;
    let invite = parse(&output.stdout);
    let code = invite["code"].as_str().unwrap();
    assert_eq!(invite["command"], format!("bslackin join {code}"));
    let output = world.run(&["join", "nonsense"]).await;
    assert_eq!(output.status.code(), Some(2));
    let output = world
        .run(&["hub", "connect", "https://hub.example.com"])
        .await;
    assert_eq!(output.status.code(), Some(4), "takes a person");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_needs_a_token_that_can_ask_who_sees_what() {
    let world = World::new("").await;
    let serve = [
        "hub",
        "serve",
        "--url",
        "https://hub.example.com",
        "--listen",
        "127.0.0.1:0",
    ];
    let output = world.run(&serve).await;
    assert_eq!(output.status.code(), Some(3), "no token");
    let output = world.run(&["hub", "devices", "--json"]).await;
    assert_eq!(parse(&output.stdout), json!([]));
    let output = world.run(&["hub", "revoke", "nobody"]).await;
    assert_eq!(output.status.code(), Some(5));
}
