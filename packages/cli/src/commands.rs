//! Running commands.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use bslackin_config::Config;
use bslackin_engine::{
    ChannelFilter, EngineError, HistoryOptions, ListenOptions, LiveUpdate, Paths, Place, Session,
    SessionOptions, Target, UnreadOptions, Write, WriteOptions, login, now,
};
use serde_json::json;
use tokio::sync::mpsc;

use crate::args::{
    ChannelsArgs, Cli, Command, FilesCommand, Kind, RangeArgs, StatusCommand, UploadArgs, WriteArgs,
};
use crate::{output, setup, when};

/// What every command needs.
pub struct Context {
    pub config: Config,
    pub options: SessionOptions,
    pub json: bool,
}

impl Context {
    pub fn session(&self) -> Result<Session, EngineError> {
        Session::open(&self.config, &self.options)
    }
}

/// Tests point the binary at a fake Slack on this machine; anything else is
/// refused, since the token would go there.
fn local_api(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix("/api"))
        .is_some_and(|port| port.parse::<u16>().is_ok())
}

pub async fn dispatch(cli: Cli) -> Result<()> {
    let config = bslackin_config::load()?;
    let mut options = SessionOptions::new(Paths::standard()?);
    options.profile = cli.profile;
    if let Ok(url) = std::env::var("BSLACKIN_API_URL") {
        if !local_api(&url) {
            return Err(EngineError::Invalid(
                "BSLACKIN_API_URL is for tests and must be http://127.0.0.1:<port>/api".to_owned(),
            )
            .into());
        }
        options.base = url;
    }
    let context = Context {
        config,
        options,
        json: cli.json,
    };
    match cli.command {
        Command::Login(args) => setup::login(context, args).await,
        Command::Logout { revoke } => setup::logout(context, revoke).await,
        Command::Policy(command) => setup::policy(context, command),
        Command::Profile(command) => setup::profile(context, command),
        Command::Manifest => {
            output::line(&login::manifest());
            Ok(())
        }
        Command::ConfigPath => {
            output::line(&bslackin_config::config_path()?.display().to_string());
            Ok(())
        }
        command => run(&context.session()?, command, context.json).await,
    }
}

async fn run(session: &Session, command: Command, json: bool) -> Result<()> {
    match command {
        Command::Channels(args) => channels(session, args, json).await,
        Command::History(args) => {
            let place = place(session, &args.conversation).await?;
            let found = session.history(&place, &range(args.range)?).await?;
            print(json, &found, output::history)
        }
        Command::Thread(args) => {
            let at = session.message_at(&Target::parse(&args.message)?).await?;
            let found = session.thread(&at, &range(args.range)?).await?;
            print(json, &found, output::history)
        }
        Command::Search(args) => {
            let found = session
                .search(&args.query, args.limit, args.page, args.newest)
                .await?;
            print(json, &found, |found| {
                for message in &found.messages {
                    output::line(&output::clean(&message.channel_name));
                    output::message(message);
                }
                eprintln!(
                    "Page {} of {}, {} matches.",
                    found.page, found.pages, found.total
                );
            })
        }
        Command::Unread(args) => {
            let options = UnreadOptions {
                places: places(session, &args.places).await?,
                limit: args.limit,
            };
            print(json, &session.unread(&options).await?, output::unread)
        }
        Command::Users { query } => {
            print(json, &session.people(query.as_deref()).await?, |people| {
                for person in people {
                    let row = format!("{}  @{}  {}", person.id, person.handle, person.name);
                    output::line(&output::clean(&row));
                }
            })
        }
        Command::Permalink { message } => {
            let at = session.message_at(&Target::parse(&message)?).await?;
            let link = session.permalink(&at).await?;
            print(json, &json!({ "permalink": link }), |_| output::line(&link))
        }
        Command::Files(FilesCommand::Get { id, output, force }) => {
            download(session, &id, output, force, json).await
        }
        Command::Listen { places } => listen(session, &places).await,
        Command::Whoami => {
            let me = session.whoami().await?;
            print(json, &me, |me| {
                output::line(&output::clean(&format!(
                    "@{} in {} ({})",
                    me.user, me.team, me.url
                )));
            })
        }
        command => {
            let (write, options) = change(session, command).await?;
            print(json, &session.write(write, options).await?, output::written)
        }
    }
}

/// Options of a write that needs no confirmation.
const fn plain(write: WriteArgs) -> WriteOptions {
    WriteOptions {
        dry_run: write.dry_run,
        confirmed: false,
    }
}

/// Translate a writing command.
async fn change(session: &Session, command: Command) -> Result<(Write, WriteOptions)> {
    Ok(match command {
        Command::Send(args) => {
            let to = place(session, &args.conversation).await?;
            (post(to, args.text)?, plain(args.write))
        }
        Command::Dm {
            person,
            text: body,
            write,
        } => {
            let user = session.person(person.trim_start_matches('@')).await?;
            let to = session.place(&Target::User(user.id)).await?;
            (post(to, body)?, plain(write))
        }
        Command::Reply(args) => {
            let at = session.message_at(&Target::parse(&args.message)?).await?;
            let write = Write::Send {
                thread_ts: Some(session.thread_root(&at).await?),
                to: at.place,
                text: text(args.text)?,
                broadcast: args.broadcast,
            };
            (write, plain(args.write))
        }
        Command::Edit {
            message,
            text: body,
            write,
        } => {
            let at = session.message_at(&Target::parse(&message)?).await?;
            (
                Write::Edit {
                    at,
                    text: text(body)?,
                },
                plain(write),
            )
        }
        Command::Delete {
            message,
            yes,
            write,
        } => {
            let at = session.message_at(&Target::parse(&message)?).await?;
            let options = WriteOptions {
                confirmed: yes,
                ..plain(write)
            };
            (Write::Delete { at }, options)
        }
        Command::React {
            message,
            emoji,
            remove,
            write,
        } => {
            let at = session.message_at(&Target::parse(&message)?).await?;
            let add = !remove;
            (Write::React { at, emoji, add }, plain(write))
        }
        Command::Upload(args) => upload(session, args).await?,
        Command::MarkRead { message, write } => {
            let at = session.message_at(&Target::parse(&message)?).await?;
            (Write::MarkRead { at }, plain(write))
        }
        Command::Status(command) => status(command)?,
        other => anyhow::bail!("not a writing command: {other:?}"),
    })
}

fn post(to: Place, body: String) -> Result<Write> {
    Ok(Write::Send {
        to,
        text: text(body)?,
        thread_ts: None,
        broadcast: false,
    })
}

fn status(command: StatusCommand) -> Result<(Write, WriteOptions), EngineError> {
    let (text, emoji, duration, write) = match command {
        StatusCommand::Set {
            text,
            emoji,
            duration,
            write,
        } => (text, emoji, duration, write),
        StatusCommand::Clear { write } => (String::new(), String::new(), None, write),
    };
    let expires = match duration {
        None => 0,
        Some(text) => {
            now()
                + when::duration(&text).ok_or_else(|| {
                    EngineError::Invalid(format!("`{text}` is not a duration like 30m or 2h"))
                })?
        }
    };
    let status = Write::Status {
        text,
        emoji,
        expires,
    };
    Ok((status, plain(write)))
}

async fn upload(session: &Session, args: UploadArgs) -> Result<(Write, WriteOptions)> {
    let target = Target::parse(&args.to)?;
    let (to, thread_ts) = if matches!(target, Target::Message { .. }) {
        let at = session.message_at(&target).await?;
        let root = session.thread_root(&at).await?;
        (at.place, Some(root))
    } else {
        (session.place(&target).await?, None)
    };
    let name = args
        .path
        .file_name()
        .context("the path names no file")?
        .to_string_lossy()
        .into_owned();
    let bytes = std::fs::read(&args.path).with_context(|| args.path.display().to_string())?;
    let write = Write::Upload {
        to,
        name,
        bytes,
        comment: args.message,
        thread_ts,
    };
    Ok((write, plain(args.write)))
}

async fn channels(session: &Session, args: ChannelsArgs, json: bool) -> Result<()> {
    let kinds = args.kinds.iter().map(|kind| match kind {
        Kind::Public => "public",
        Kind::Private => "private",
        Kind::Im => "im",
        Kind::Mpim => "mpim",
    });
    let filter = ChannelFilter {
        query: args.query,
        kinds: kinds.map(str::to_owned).collect(),
        all: args.all,
    };
    print(json, &session.channels(&filter).await?, |found| {
        for channel in found {
            let topic = channel
                .topic
                .as_deref()
                .unwrap_or_default()
                .replace('\n', " ");
            let row = format!(
                "{}  {:<7}  {}  {topic}",
                channel.id, channel.kind, channel.name
            );
            output::line(output::clean(&row).trim_end());
        }
    })
}

async fn download(
    session: &Session,
    id: &str,
    output: Option<PathBuf>,
    force: bool,
    json: bool,
) -> Result<()> {
    let file = session.file(id).await?;
    // The name comes from whoever shared the file: keep only its last part.
    let name = file
        .name
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .map_or_else(|| PathBuf::from(id), PathBuf::from);
    let path = match output {
        Some(path) if path.is_dir() => path.join(name),
        Some(path) => path,
        None => name,
    };
    session.download(&file, &path, force).await?;
    let path = path.display().to_string();
    print(json, &json!({ "file": id, "path": path }), |_| {
        output::line(&path);
    })
}

async fn listen(session: &Session, names: &[String]) -> Result<()> {
    let options = ListenOptions {
        places: places(session, names).await?,
    };
    let (tx, mut rx) = mpsc::channel(256);
    let print = async {
        while let Some(update) = rx.recv().await {
            match update {
                LiveUpdate::Connected(source) => eprintln!(
                    "{}",
                    match source {
                        bslackin_engine::LiveSource::Socket => "Listening.",
                        bslackin_engine::LiveSource::Polling =>
                            "Polling for new messages (no reactions or edits).",
                    }
                ),
                LiveUpdate::Disconnected(why) => eprintln!("Reconnecting: {}", output::clean(&why)),
                LiveUpdate::Event(event) => output::line(&serde_json::to_string(&event)?),
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = async { tokio::try_join!(async { Ok(session.listen(&options, tx).await?) }, print) } => {
            result?;
        }
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

fn print<T: serde::Serialize>(json: bool, value: &T, human: impl FnOnce(&T)) -> Result<()> {
    if json {
        return output::json(value);
    }
    human(value);
    Ok(())
}

async fn place(session: &Session, name: &str) -> Result<Place, EngineError> {
    session.place(&Target::parse(name)?).await
}

async fn places(session: &Session, names: &[String]) -> Result<Vec<Place>, EngineError> {
    let mut found = Vec::new();
    for name in names {
        found.push(place(session, name).await?);
    }
    Ok(found)
}

fn range(args: RangeArgs) -> Result<HistoryOptions, EngineError> {
    let time = |text: Option<String>| text.map(|t| when::timestamp(&t, now())).transpose();
    Ok(HistoryOptions {
        limit: args.limit,
        after: time(args.after)?,
        before: time(args.before)?,
        cursor: args.cursor,
    })
}

/// The text, or stdin for `-`.
fn text(argument: String) -> Result<String> {
    if argument != "-" {
        return Ok(argument);
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    #[test]
    fn the_arguments_are_consistent() {
        crate::Cli::command().debug_assert();
    }

    #[test]
    fn the_token_can_only_be_sent_to_this_machine() {
        assert!(super::local_api("http://127.0.0.1:80/api"));
        for url in [
            "https://evil.example/api",
            "http://127.0.0.1:80@evil.example/api",
            "http://127.0.0.1.evil.example/api",
        ] {
            assert!(!super::local_api(url), "{url}");
        }
    }
}
