//! Background work as runtime commands.
//!
//! The UI never awaits the network: each request is a [`Command`] whose
//! future reports back with a [`Msg`]. Keyed `replace` commands cancel work
//! that no longer matters.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use bmux_tui_runtime::{Command, CommandKey, Subscription, SubscriptionKey};
use bslackin_engine::{
    ChannelFilter, EngineError, HistoryOptions, HistoryView, ListenOptions, MessageAt, MessageView,
    Place, Session, Target, Write, WriteOptions,
};
use bslackin_theme::Tone;
use tokio::sync::mpsc;

use crate::images::Picture;
use crate::modal::Reply;
use crate::msg::{Destination, Directory, FeedKey, Msg, Slice};

/// Messages per request.
const PAGE: usize = 60;
/// Longest thread loaded, in pages of 200.
const THREAD_PAGES: usize = 5;

/// bmux polls commands on switchy's executor, which has no Tokio reactor, so
/// network futures are spawned on this runtime and awaited from the command.
static TOKIO: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// Remember the current Tokio runtime (call from inside it).
pub fn capture_tokio() {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let _ = TOKIO.set(handle);
    }
}

/// Run `future` on the captured runtime (inline without one, as in tests).
pub fn on_tokio<F>(future: F) -> impl Future<Output = Option<F::Output>> + Send
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handle = TOKIO.get().cloned();
    async move {
        match handle {
            Some(handle) => handle.spawn(future).await.ok(),
            None => Some(future.await),
        }
    }
}

fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn replace(key: &str, work: impl Future<Output = Msg> + Send + 'static) -> Command<Msg> {
    Command::replace(CommandKey::new(key), on_tokio(work))
}

fn concurrent(work: impl Future<Output = Msg> + Send + 'static) -> Command<Msg> {
    Command::concurrent(on_tokio(work))
}

/// People and conversations.
pub fn directory(session: &Arc<Session>) -> Command<Msg> {
    let session = Arc::clone(session);
    replace("directory", async move {
        let load = async {
            Ok::<_, EngineError>(Directory {
                me: session.me().await?,
                channels: session.channels(&ChannelFilter::default()).await?,
                people: session.people(None).await?,
            })
        };
        let loaded = load.await.map_err(message);
        Msg::Directory(Box::new(loaded))
    })
}

/// The workspace's own emoji (best effort: it needs its own scope).
pub fn emoji(session: &Arc<Session>) -> Command<Msg> {
    let session = Arc::clone(session);
    replace("emoji", async move {
        Msg::Emoji(session.custom_emoji().await.unwrap_or_default())
    })
}

/// The next possible timestamp, since Slack's `latest` is exclusive.
fn after(ts: &str) -> String {
    ts.split_once('.')
        .and_then(|(seconds, micros)| {
            let next = micros.parse::<u32>().ok()? + 1;
            Some(format!("{seconds}.{next:06}"))
        })
        .unwrap_or_else(|| ts.to_owned())
}

/// Messages of a conversation or thread.
pub fn history(
    session: &Arc<Session>,
    key: &FeedKey,
    slice: Slice,
    cursor: Option<String>,
) -> Command<Msg> {
    let session = Arc::clone(session);
    let key = key.clone();
    // Loading older messages and the newest ones do not cancel each other.
    let name = match (&key.root, &slice) {
        (Some(_), _) => "thread",
        (None, Slice::Older) => "history-older",
        (None, _) => "history",
    };
    replace(name, async move {
        let reply = if let Some(root) = &key.root {
            thread(&session, &key.channel, root).await
        } else {
            let place = Place {
                id: Some(key.channel.clone()),
                user: None,
                label: key.channel.clone(),
            };
            let options = HistoryOptions {
                limit: PAGE,
                before: match &slice {
                    Slice::At(ts) => Some(after(ts)),
                    _ => None,
                },
                cursor,
                ..HistoryOptions::default()
            };
            session.history(&place, &options).await
        };
        Msg::History {
            key,
            slice,
            reply: reply.map_err(message),
        }
    })
}

async fn thread(session: &Session, channel: &str, root: &str) -> Result<HistoryView, EngineError> {
    let at = MessageAt {
        place: Place {
            id: Some(channel.to_owned()),
            user: None,
            label: channel.to_owned(),
        },
        channel: channel.to_owned(),
        ts: root.to_owned(),
        thread_ts: Some(root.to_owned()),
    };
    let mut all = HistoryView::default();
    for _ in 0..THREAD_PAGES {
        let options = HistoryOptions {
            limit: 200,
            cursor: all.next_cursor.take(),
            ..HistoryOptions::default()
        };
        let page = session.thread(&at, &options).await?;
        all.messages.extend(page.messages);
        all.next_cursor = page.next_cursor;
        if all.next_cursor.is_none() {
            break;
        }
    }
    all.next_cursor = None;
    Ok(all)
}

/// How far a conversation is read.
pub fn reads(session: &Arc<Session>, channel: &str, key: &str) -> Command<Msg> {
    let session = Arc::clone(session);
    let channel = channel.to_owned();
    replace(key, async move {
        let state = session.read_state(&channel).await.map_err(message);
        Msg::Reads(channel, state)
    })
}

/// Whether someone is active.
pub fn presence(session: &Arc<Session>, user: &str) -> Command<Msg> {
    let session = Arc::clone(session);
    let user = user.to_owned();
    replace("presence", async move {
        let active = session.is_active(&user).await.unwrap_or(false);
        Msg::Presence(user, active)
    })
}

/// Fetch and decode a thumbnail.
pub fn picture(session: &Arc<Session>, url: &str) -> Command<Msg> {
    let session = Arc::clone(session);
    let url = url.to_owned();
    concurrent(async move {
        let picture = match session.thumbnail(&url).await {
            Ok(bytes) => tokio::task::spawn_blocking(move || Picture::decode(&bytes))
                .await
                .unwrap_or(Picture::Failed),
            Err(e) => {
                log::info!("no thumbnail: {e}");
                Picture::Failed
            }
        };
        Msg::Picture(url, picture)
    })
}

/// Make a change. `sent` is restored to its composer if that fails.
pub fn write(
    session: &Arc<Session>,
    what: &'static str,
    write: Write,
    sent: Option<(FeedKey, String)>,
) -> Command<Msg> {
    let session = Arc::clone(session);
    concurrent(async move {
        let result = perform(&session, write).await;
        Msg::Wrote { what, sent, result }
    })
}

/// Perform a write the user asked for or agreed to.
pub async fn perform(
    session: &Session,
    write: Write,
) -> Result<Box<bslackin_engine::WriteResult>, String> {
    let options = WriteOptions {
        dry_run: false,
        confirmed: true,
    };
    let done = session.write(write, options).await;
    done.map(Box::new).map_err(message)
}

/// Perform a write the user agreed to, and tell the assistant if it asked.
pub fn confirmed(session: &Arc<Session>, write: Write, reply: Option<Reply>) -> Command<Msg> {
    let session = Arc::clone(session);
    concurrent(async move {
        let result = perform(&session, write).await;
        if let Some(reply) = reply {
            let told = result.clone().map(|done| {
                serde_json::to_value(done).unwrap_or_else(|_| serde_json::json!({ "done": true }))
            });
            let _ = reply.send(told);
        }
        Msg::Wrote {
            what: "do that",
            sent: None,
            result,
        }
    })
}

/// Write to someone there is no conversation with yet.
pub fn message_person(session: &Arc<Session>, handle: String, text: String) -> Command<Msg> {
    let session = Arc::clone(session);
    concurrent(async move {
        let send = async {
            let to = session.place(&Target::parse(&handle)?).await?;
            let write = Write::Send {
                to,
                text: session.encode(&text).await?,
                thread_ts: None,
                broadcast: false,
            };
            session.write(write, WriteOptions::default()).await
        };
        match send.await {
            Ok(done) => Msg::Go(Ok(Destination {
                channel: done
                    .r#ref
                    .as_deref()
                    .and_then(|r| r.split(':').next())
                    .unwrap_or_default()
                    .to_owned(),
                label: handle,
                root: None,
                ts: None,
            })),
            Err(e) => Msg::Toast(Tone::Error, format!("Cannot send: {e}")),
        }
    })
}

/// Send what was typed, turning `@ann` into a mention.
pub fn send(
    session: &Arc<Session>,
    key: &FeedKey,
    text: String,
    make: impl FnOnce(String) -> Write + Send + 'static,
) -> Command<Msg> {
    let session = Arc::clone(session);
    let key = key.clone();
    concurrent(async move {
        let result = match session.encode(&text).await {
            Ok(encoded) => perform(&session, make(encoded)).await,
            Err(e) => Err(message(e)),
        };
        Msg::Wrote {
            what: "send",
            sent: Some((key, text)),
            result,
        }
    })
}

/// Search.
pub fn search(session: &Arc<Session>, query: String) -> Command<Msg> {
    let session = Arc::clone(session);
    replace("search", async move {
        let found = session.search(&query, 40, 1, true).await.map_err(message);
        Msg::Found(query, found)
    })
}

async fn look_up(session: &Session, target: &str) -> Result<Destination, EngineError> {
    let parsed = Target::parse(target)?;
    if matches!(parsed, Target::Message { .. }) {
        let at = session.message_at(&parsed).await?;
        let root = at.thread_ts.clone().filter(|root| *root != at.ts);
        return Ok(Destination {
            channel: at.channel,
            label: at.place.label,
            root,
            ts: Some(at.ts),
        });
    }
    let place = session.place(&parsed).await?;
    let label = place.label.clone();
    let channel = place.id.ok_or_else(|| {
        EngineError::NotFound(format!("there is no conversation with {label} yet"))
    })?;
    Ok(Destination {
        channel,
        label,
        root: None,
        ts: None,
    })
}

/// Look up `#general`, `@ann`, a link or a `ref`, and go there.
pub fn go(session: &Arc<Session>, target: String) -> Command<Msg> {
    let session = Arc::clone(session);
    replace("go", async move {
        Msg::Go(look_up(&session, &target).await.map_err(message))
    })
}

/// Look a place up for the assistant, then open it and maybe draft there.
pub fn assistant_go(
    session: &Arc<Session>,
    target: String,
    reply: Reply,
    draft: Option<String>,
) -> Command<Msg> {
    let session = Arc::clone(session);
    concurrent(async move {
        let found = look_up(&session, &target).await.map_err(message);
        Msg::AssistantOpened(reply, found, draft)
    })
}

/// A message's text as it was typed.
pub fn decode(session: &Arc<Session>, at: MessageAt, source: String) -> Command<Msg> {
    let session = Arc::clone(session);
    replace("edit", async move {
        match session.decode(&source).await {
            Ok(text) => Msg::Editing(at, text),
            Err(e) => Msg::Toast(Tone::Error, message(e)),
        }
    })
}

/// A link to a message, for the clipboard.
pub fn permalink(session: &Arc<Session>, at: MessageAt) -> Command<Msg> {
    let session = Arc::clone(session);
    concurrent(async move {
        match session.permalink(&at).await {
            Ok(link) => Msg::Clipboard(link, "Link copied"),
            Err(e) => Msg::Toast(Tone::Error, message(e)),
        }
    })
}

/// Read a file and upload it.
pub fn upload(session: &Arc<Session>, key: &FeedKey, label: String, path: PathBuf) -> Command<Msg> {
    let session = Arc::clone(session);
    let key = key.clone();
    concurrent(async move {
        let result = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let write = Write::Upload {
                    to: Place {
                        id: Some(key.channel),
                        user: None,
                        label,
                    },
                    name: path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                    bytes,
                    comment: None,
                    thread_ts: key.root,
                };
                perform(&session, write).await
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        };
        Msg::Wrote {
            what: "upload",
            sent: None,
            result,
        }
    })
}

/// Save a message's files.
pub fn save(session: &Arc<Session>, message: &MessageView, directory: PathBuf) -> Command<Msg> {
    let session = Arc::clone(session);
    let files: Vec<_> = message.files.iter().map(|f| f.id.clone()).collect();
    concurrent(async move {
        let mut saved = 0;
        for id in files {
            let done = async {
                let file = session.file(&id).await?;
                // A name from Slack never chooses the folder, and never
                // replaces a file.
                let path = free_path(&directory, file.name.as_deref().unwrap_or(&id));
                session.download(&file, &path, false).await
            };
            if let Err(e) = done.await {
                return Msg::Toast(Tone::Error, format!("Cannot save: {e}"));
            }
            saved += 1;
        }
        let files = if saved == 1 { "file" } else { "files" };
        Msg::Toast(
            Tone::Success,
            format!("Saved {saved} {files} to {}", directory.display()),
        )
    })
}

fn free_path(directory: &std::path::Path, name: &str) -> PathBuf {
    let name: String = name
        .chars()
        .map(|c| {
            if "/\\:".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_start_matches('.');
    let name = if name.is_empty() { "file" } else { name };
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    (0..1000)
        .map(|n| {
            directory.join(if n == 0 {
                name.to_owned()
            } else {
                format!("{stem} ({n}){extension}")
            })
        })
        .find(|path| !path.exists())
        .unwrap_or_else(|| directory.join(name))
}

/// Live events, until the app exits.
pub fn listen(session: &Arc<Session>) -> Subscription<Msg> {
    let session = Arc::clone(session);
    Subscription::new(SubscriptionKey::new("live"), move |sender| async move {
        let Some(handle) = TOKIO.get().cloned() else {
            return;
        };
        let (tx, mut rx) = mpsc::channel(64);
        let task = handle.spawn(async move { session.listen(&ListenOptions::default(), tx).await });
        while let Some(update) = rx.recv().await {
            if sender.send(Msg::Live(Box::new(update))).await.is_err() {
                return;
            }
        }
        let why = match task.await {
            Ok(Err(e)) => e.to_string(),
            _ => "the live connection ended".to_owned(),
        };
        let _ = sender.send(Msg::LiveEnded(why)).await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_names_cannot_choose_where_a_file_goes() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name| free_path(dir.path(), name);
        assert_eq!(at("../../.ssh/config"), dir.path().join("_.._.ssh_config"));
        assert_eq!(at(".."), dir.path().join("file"));
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        assert_eq!(at("a.txt"), dir.path().join("a (1).txt"));
    }

    #[test]
    fn the_next_timestamp_follows() {
        assert_eq!(after("1718000000.000123"), "1718000000.000124");
    }
}
