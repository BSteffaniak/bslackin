//! The whole UI, run by BMUX's test harness against a fake Slack.
//!
//! `BSLACKIN_FRAMES=<dir>` also writes each named frame as HTML, to look at.

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Size;
use bmux_tui::style::{Color, Modifier};
use bmux_tui_runtime::testing::ProgramHarness;
use bslackin_assistant_models::{
    AssistantEvent, HostQuery, HostRequest, Transcript, TranscriptItem,
};
use bslackin_client::testing::{FakeSlack, event};
use bslackin_config::{Config, Profile};
use bslackin_engine::{Caller, Paths, Place, Session, SessionOptions, Write as Change};
use bslackin_secrets::{MemoryStore, Secret, SecretKind, SecretStore as _};
use serde_json::json;
use tokio::sync::oneshot;

use crate::assistant::Status;
use crate::modal::Modal;
use crate::msg::Msg;
use crate::program::{SlackProgram, render_program};
use crate::state::{App, Focus, Launch};

const ME: &str = "U0000000001";
const ANN: &str = "U0000000002";
const BOB: &str = "U0000000003";
const GENERAL: &str = "C0000000001";
const RANDOM: &str = "C0000000002";
const DM: &str = "D0000000001";

/// Requests run here, as they run on the binary's runtime.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let _inside = runtime.enter();
        crate::tasks::capture_tokio();
        runtime
    })
}

/// A timestamp `minutes` before noon today, so days never differ.
fn ts(minutes: i64) -> String {
    let noon = chrono::Local::now()
        .date_naive()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap();
    format!("{}.000100", noon.timestamp() - minutes * 60)
}

fn workspace(fake: &FakeSlack) {
    fake.on(
        "auth.test",
        json!({ "user_id": ME, "user": "me", "team": "Acme", "team_id": "T1", "url": "https://acme.slack.com/" }),
    );
    fake.on(
        "users.list",
        json!({ "members": [
            { "id": ME, "name": "me", "profile": { "real_name": "Me Myself" } },
            { "id": ANN, "name": "ann", "profile": { "real_name": "Ann Smith", "title": "Design" } },
            { "id": BOB, "name": "bob", "profile": { "real_name": "Bob Jones" } },
        ] }),
    );
    fake.on(
        "users.conversations",
        json!({ "channels": [
            { "id": GENERAL, "name": "general", "is_member": true,
              "topic": { "value": "Company-wide announcements" } },
            { "id": RANDOM, "name": "random", "is_member": true },
            { "id": "C0000000003", "name": "release-planning", "is_private": true, "is_member": true },
            { "id": DM, "is_im": true, "user": ANN },
        ] }),
    );
    fake.on(
        "emoji.list",
        json!({ "emoji": { "shipit": "https://x.example/s.png" } }),
    );
    fake.on(
        "conversations.info",
        json!({ "channel": { "id": GENERAL, "name": "general", "last_read": ts(8) } }),
    );
    fake.on("users.getPresence", json!({ "presence": "active" }));
    fake.on("conversations.mark", json!({}));
    fake.on(
        "conversations.history",
        json!({ "messages": [
            { "ts": ts(5), "user": BOB, "text": "<@U0000000001> can you review <https://acme.example/pr/7|the pull request>? :eyes:",
              "reactions": [{ "name": "+1", "count": 2, "users": [ME, ANN] }, { "name": "tada", "count": 1, "users": [ANN] }] },
            { "ts": ts(9), "user": ANN, "thread_ts": ts(9), "reply_count": 3, "latest_reply": ts(6),
              "reply_users": [BOB, ME],
              "text": "Here is the fix:\n```fn main() {\n    println!(\"hello\");\n}```\nIt *really* works, see `main.rs`" },
            { "ts": ts(11), "user": ANN, "text": "Morning! The build is green again." },
            { "ts": ts(12), "user": ME, "text": "I will look into it" },
            { "ts": ts(60 * 24 + 5), "user": BOB, "text": "The nightly build is red.\n&gt; error: linking failed" },
        ] }),
    );
    fake.on(
        "conversations.replies",
        json!({ "messages": [
            { "ts": ts(9), "user": ANN, "thread_ts": ts(9), "reply_count": 2, "text": "Here is the fix" },
            { "ts": ts(7), "user": BOB, "thread_ts": ts(9), "text": "Nice, thank you!" },
            { "ts": ts(6), "user": ME, "thread_ts": ts(9), "text": "Merging" },
        ] }),
    );
}

struct World {
    fake: FakeSlack,
    dir: tempfile::TempDir,
    ui: ProgramHarness<SlackProgram>,
}

impl World {
    fn new(size: (u16, u16), socket: Vec<serde_json::Value>) -> Self {
        let fake = runtime().block_on(FakeSlack::start());
        workspace(&fake);
        let store = MemoryStore::default();
        let set = |kind, value| store.set("work", kind, &Secret::new(value)).unwrap();
        set(SecretKind::User, "xoxp-1");
        if !socket.is_empty() {
            set(SecretKind::App, "xapp-1");
            fake.socket(socket);
        }
        let dir = tempfile::tempdir().unwrap();
        let mut options = SessionOptions::new(Paths {
            config: dir.path().join("config"),
            cache: dir.path().join("cache"),
        });
        options.base = fake.base();
        options.caller = Caller::Interactive;
        // The hint about live updates covers the composer for a while.
        std::fs::write(dir.path().join("tui.toml"), "live_hint = true\n").unwrap();
        let session =
            Session::with_store("work", &Profile::default(), Arc::new(store), options).unwrap();
        let app = App::new(Launch {
            session,
            config: Config::default(),
            state_file: Some(dir.path().join("tui.toml")),
        })
        .unwrap();
        let hub = app.hub.clone();
        let ui = ProgramHarness::builder(Size::new(size.0, size.1)).build_with(
            |handle| {
                let _ = hub.set(handle.clone());
                SlackProgram { app }
            },
            render_program,
        );
        let mut world = Self { fake, dir, ui };
        world.ui.push_message(Msg::Start);
        world
    }

    /// A world with `#general` open and loaded.
    fn open() -> Self {
        let mut world = Self::new((120, 34), Vec::new());
        world.until("Me Myself", |w| w.app().channels.len() == 4);
        world.key("ctrl+k").type_text("general").key("enter");
        world.sees("Morning!");
        world
    }

    fn app(&self) -> &App {
        &self.ui.program().app
    }

    fn app_mut(&mut self) -> &mut App {
        &mut self.ui.program_mut().app
    }

    /// Run until `done`, or fail with the screen.
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) -> &mut Self {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.ui.settle().unwrap();
            self.ui.force_present().unwrap();
            if done(self) {
                return self;
            }
            assert!(
                Instant::now() < deadline,
                "never: {what}\n{}",
                self.ui.frame().text()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn sees(&mut self, text: &str) -> &mut Self {
        self.until(text, |w| w.ui.frame().contains(text))
    }

    fn lacks(&mut self, text: &str) -> &mut Self {
        self.until(&format!("no {text}"), |w| !w.ui.frame().contains(text))
    }

    fn calls(&mut self, method: &str, count: usize) -> &mut Self {
        self.until(method, |w| w.fake.calls_to(method).len() >= count)
    }

    fn key(&mut self, key: &str) -> &mut Self {
        self.ui
            .push_key(bmux_keyboard::parse_key_stroke(key).unwrap());
        self.ui.settle().unwrap();
        self
    }

    fn type_text(&mut self, text: &str) -> &mut Self {
        for c in text.chars() {
            self.ui.push_key(KeyStroke::simple(KeyCode::Char(c)));
        }
        self.ui.settle().unwrap();
        self
    }

    fn click(&mut self, text: &str) -> &mut Self {
        self.ui.force_present().unwrap();
        let at = self.ui.frame().find(text);
        let at = at.unwrap_or_else(|| panic!("no {text}\n{}", self.ui.frame().text()));
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            self.ui.push_mouse(MouseEvent::new(kind, at));
        }
        self.ui.settle().unwrap();
        self
    }

    fn message(&mut self, msg: Msg) -> &mut Self {
        self.ui.push_message(msg);
        self.ui.settle().unwrap();
        self
    }

    /// Write the frame as HTML when asked to.
    fn picture(&mut self, name: &str) -> &mut Self {
        self.ui.settle().unwrap();
        self.ui.force_present().unwrap();
        if let Some(dir) = std::env::var_os("BSLACKIN_FRAMES") {
            let path = std::path::Path::new(&dir).join(format!("{name}.html"));
            std::fs::write(path, self.html()).unwrap();
        }
        self
    }

    fn html(&self) -> String {
        let css = |color: Color, default: &str| match color {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => default.to_owned(),
        };
        let mut out = String::from(
            "<meta charset=utf-8><style>body{margin:0;background:#000}pre{margin:0;font:14px/17px \
             Menlo}span{display:inline-block;height:17px;overflow:hidden;vertical-align:top}</style><pre>",
        );
        let rows = self.ui.frame().rows().len();
        for y in 0..u16::try_from(rows).unwrap() {
            for run in self.ui.frame().style_runs(y) {
                let text = run
                    .text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let has = |m| run.style.modifiers.contains(m);
                let _ = write!(
                    out,
                    "<span style='width:{}px;color:{};background:{};{}{}{}'>{text}</span>",
                    f32::from(run.width) * 8.43,
                    css(run.style.fg.unwrap_or_default(), "#ddd"),
                    css(run.style.bg.unwrap_or_default(), "#000"),
                    if has(Modifier::BOLD) {
                        "font-weight:bold;"
                    } else {
                        ""
                    },
                    if has(Modifier::ITALIC) {
                        "font-style:italic;"
                    } else {
                        ""
                    },
                    if has(Modifier::UNDERLINE) {
                        "text-decoration:underline;"
                    } else {
                        ""
                    },
                );
            }
            out.push('\n');
        }
        out
    }
}

#[test]
fn a_conversation_reads_like_slack() {
    let mut w = World::open();
    w.sees("@Me Myself can you review the pull request?")
        .sees("println!")
        .sees("3 replies")
        .sees("New")
        .sees("Yesterday")
        .sees("Message #general")
        .picture("conversation");
    // The composer is ready to type in.
    assert_eq!(w.app().focus, Focus::Composer);
}

#[test]
fn reading_to_the_end_marks_as_read() {
    let mut w = World::open();
    w.until("reads", |w| w.app().reads.contains_key(GENERAL));
    for _ in 0..8 {
        w.message(Msg::Tick);
    }
    w.calls("conversations.mark", 1);
    let call = &w.fake.calls_to("conversations.mark")[0];
    assert_eq!(call.args["ts"], ts(5));
    // Once is enough.
    for _ in 0..16 {
        w.message(Msg::Tick);
    }
    assert_eq!(w.fake.calls_to("conversations.mark").len(), 1);
}

#[test]
fn typing_sends_with_completed_mentions() {
    let mut w = World::open();
    w.fake.on("chat.postMessage", json!({ "ts": ts(0) }));
    w.type_text("hi @an")
        .sees("Ann Smith")
        .picture("completion");
    w.key("tab").type_text("lunch?").key("enter");
    w.calls("chat.postMessage", 1);
    let call = &w.fake.calls_to("chat.postMessage")[0];
    assert_eq!(call.args["channel"], GENERAL);
    assert_eq!(call.args["text"], "hi <@U0000000002> lunch?");
    w.sees("Message #general");
}

#[test]
fn a_failed_message_comes_back() {
    let mut w = World::open();
    w.fake.fail("chat.postMessage", "restricted_action");
    w.type_text("precious words").key("enter");
    w.sees("Cannot send");
    let text = w.app().feed.as_ref().unwrap().composer.field.text();
    assert_eq!(text, "precious words");
}

#[test]
fn drafts_survive_changing_conversations() {
    let mut w = World::open();
    w.type_text("half a thought");
    w.key("ctrl+k").type_text("random").key("enter");
    w.sees("Message #random");
    w.key("ctrl+k").type_text("general").key("enter");
    w.sees("half a thought");
    // But never the disk.
    let saved = std::fs::read_to_string(w.dir.path().join("tui.toml")).unwrap();
    assert!(saved.contains(GENERAL) && !saved.contains("thought"));
}

#[test]
fn threads_open_beside_the_conversation() {
    let mut w = World::open();
    w.click("3 replies")
        .sees("Nice, thank you!")
        .picture("thread");
    w.fake.on("chat.postMessage", json!({ "ts": ts(0) }));
    w.type_text("done")
        .key("enter")
        .calls("chat.postMessage", 1);
    assert_eq!(
        w.fake.calls_to("chat.postMessage")[0].args["thread_ts"],
        ts(9)
    );
    w.key("esc").key("esc").lacks("Nice, thank you!");
}

#[test]
fn deleting_asks_first() {
    let mut w = World::open();
    w.fake.on("chat.delete", json!({}));
    w.key("esc").key("k").key("k").key("k").key("k").key("d");
    w.sees("Delete your message in #general").picture("confirm");
    w.key("n").lacks("Are you sure?");
    assert_eq!(w.fake.calls_to("chat.delete"), []);
    w.key("d").key("y").calls("chat.delete", 1);
    assert_eq!(w.fake.calls_to("chat.delete")[0].args["ts"], ts(12));
}

#[test]
fn up_in_an_empty_composer_edits_the_last_message() {
    let mut w = World::open();
    w.fake.on("chat.update", json!({ "ts": ts(12) }));
    w.key("up").sees("Editing");
    w.type_text("!").key("enter").calls("chat.update", 1);
    let call = &w.fake.calls_to("chat.update")[0];
    assert_eq!(
        (&*call.args["ts"], &*call.args["text"]),
        (&*ts(12), "I will look into it!")
    );
}

#[test]
fn reactions_toggle_with_a_click() {
    let mut w = World::open();
    w.fake.on("reactions.remove", json!({}));
    w.click("👍 2").calls("reactions.remove", 1);
    assert_eq!(w.fake.calls_to("reactions.remove")[0].args["name"], "+1");
    w.fake.on("reactions.add", json!({}));
    w.key("r")
        .type_text("rocket")
        .sees(":rocket:")
        .picture("react");
    w.key("enter").calls("reactions.add", 1);
    assert_eq!(w.fake.calls_to("reactions.add")[0].args["name"], "rocket");
}

#[test]
fn polling_is_explained_once() {
    let mut world = World::open();
    world.sees("polling").lacks("login --app-token");
    world.app_mut().store.file.live_hint = false;
    world.ui.push_message(Msg::LiveEnded("no token".to_owned()));
    world.sees("login --app-token").picture("polling");
    assert!(world.app().store.file.live_hint);
}

#[test]
fn live_messages_appear_and_mentions_notify() {
    let events = vec![
        event(
            "e1",
            ME,
            &json!({ "type": "message", "channel": GENERAL, "user": ANN, "ts": ts(1), "text": "live one" }),
        ),
        event(
            "e2",
            ME,
            &json!({ "type": "message", "channel": RANDOM, "user": BOB, "ts": ts(1), "text": "ping <@U0000000001>" }),
        ),
    ];
    let mut w = World::new((120, 34), events);
    w.sees("in #random: ping @Me Myself")
        .sees("2 unread")
        .picture("live");
    let state = &w.app().reads[RANDOM];
    assert_eq!((state.unread, state.mentions), (1, 1));
}

#[test]
fn search_opens_the_message_it_finds() {
    let mut w = World::open();
    w.fake.on(
        "search.messages",
        json!({ "messages": { "total": 1, "paging": { "page": 1, "pages": 1 }, "matches": [
            { "ts": ts(5), "user": BOB, "username": "bob", "text": "can you review",
              "channel": { "id": GENERAL, "name": "general" }, "permalink": "https://acme.slack.com/x" },
        ] } }),
    );
    w.key("ctrl+s").type_text("review").key("enter");
    w.sees("1 of 1")
        .picture("search")
        .key("enter")
        .lacks("1 of 1");
    let feed = w.app().feed.as_ref().unwrap();
    assert_eq!(feed.selected.as_deref(), Some(&*ts(5)));
}

#[test]
fn the_assistant_never_writes_without_a_yes() {
    let mut w = World::open();
    w.fake.on("chat.postMessage", json!({ "ts": ts(0) }));
    let propose = |w: &mut World| {
        let (reply, answer) = oneshot::channel();
        let write = Change::Send {
            to: Place {
                id: Some(GENERAL.to_owned()),
                user: None,
                label: "#general".to_owned(),
            },
            text: "On it, <@U0000000003>".to_owned(),
            thread_ts: None,
            broadcast: false,
        };
        let query = HostQuery::Act(Box::new(write));
        w.message(Msg::Assistant(AssistantEvent::Host(HostRequest {
            query,
            reply,
        })));
        answer
    };
    let mut answer = propose(&mut w);
    w.sees("The assistant wants to")
        .sees("On it, @bob")
        .picture("proposal");
    // The user was typing: that is not an answer.
    w.key("y").sees("The assistant wants to");
    std::thread::sleep(Duration::from_millis(750));
    w.key("n").lacks("The assistant wants to");
    assert_eq!(
        answer.try_recv().unwrap(),
        Err("the user declined".to_owned())
    );
    assert_eq!(w.fake.calls_to("chat.postMessage"), []);

    let _answer = propose(&mut w);
    std::thread::sleep(Duration::from_millis(750));
    w.key("y").calls("chat.postMessage", 1);
}

#[test]
fn the_assistant_panel_shows_its_work() {
    let mut w = World::open();
    let item = |name: &str, status: &str, summary: &str| TranscriptItem::Tool {
        name: format!("bslackin.{name}"),
        status: status.to_owned(),
        summary: summary.to_owned(),
        result: None,
    };
    let app = w.app_mut();
    app.assistant.open = true;
    app.focus = Focus::Assistant;
    app.assistant.status = Status::Ready("embedded".to_owned());
    app.assistant.transcript = Some(Transcript {
        session_id: "s".to_owned(),
        title: Some("Catching up".to_owned()),
        items: vec![
            TranscriptItem::User {
                text: "What did I miss?".to_owned(),
            },
            item("unread", "done", "all conversations"),
            item("thread", "running", "#general"),
            TranscriptItem::Assistant {
                text: "**Two things** need you:\n\n- Ann fixed the build\n- Bob wants a review"
                    .to_owned(),
                streaming: false,
            },
        ],
        ..Transcript::default()
    });
    w.sees("What did I miss?")
        .sees("Ann fixed the build")
        .picture("assistant");
}

#[test]
fn every_modal_fits_every_size() {
    let mut w = World::open();
    for size in [(120, 34), (80, 24), (50, 16), (24, 9), (10, 4)] {
        w.ui.push_resize(Size::new(size.0, size.1));
        for key in ["ctrl+k", "ctrl+p", "ctrl+s"] {
            w.key(key);
            w.ui.force_present().unwrap();
            assert!(w.app().modal.is_some(), "{key}");
            w.key("esc");
        }
        w.key("esc").key("?");
        w.ui.force_present().unwrap();
        assert!(matches!(w.app().modal, Some(Modal::Help(_))));
        w.key("esc").key("i");
        w.ui.force_present().unwrap();
    }
}

#[test]
fn a_narrow_terminal_shows_one_pane() {
    let mut w = World::open();
    w.ui.push_resize(Size::new(56, 20));
    w.sees("Message #general").picture("narrow");
    w.key("esc").key("esc").sees("Direct messages");
}

#[test]
fn themes_preview_and_come_back() {
    let mut w = World::open();
    let before = w.app().theme.name;
    w.key("ctrl+p").type_text("theme").key("enter").key("down");
    assert_ne!(w.app().theme.name, before);
    w.picture("themes").key("esc");
    assert_eq!(w.app().theme.name, before);
}

#[test]
fn trouble_is_explained() {
    let mut w = World::open();
    w.fake.fail("users.conversations", "invalid_auth");
    // A refresh that fails keeps what is there.
    w.key("esc").key("shift+r").sees("Morning!");
    w.message(Msg::Directory(Box::new(Err("no network".to_owned()))));
    w.sees("Morning!");
}

#[test]
fn a_direct_message_shows_who_it_is_with() {
    let mut w = World::open();
    w.key("ctrl+k").type_text("ann").key("enter");
    w.sees("Ann Smith · Design");
    assert_eq!(w.app().open_channel(), Some(DM));
}
