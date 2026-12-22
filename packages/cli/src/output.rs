//! Printing results.

use std::fmt::Write as _;
use std::io::{IsTerminal as _, Write as _};

use bslackin_engine::{ErrorKind, HistoryView, MessageView, UnreadView, WriteResult};
use serde_json::json;

/// Print to stdout; a closed pipe (`| head`) ends the program quietly.
pub fn line(text: &str) {
    if writeln!(std::io::stdout(), "{text}").is_err() {
        std::process::exit(0);
    }
}

/// Print a JSON value: indented for people, one line for programs.
pub fn json<T: serde::Serialize>(value: &T) -> anyhow::Result<()> {
    line(&if std::io::stdout().is_terminal() {
        serde_json::to_string_pretty(value)?
    } else {
        serde_json::to_string(value)?
    });
    Ok(())
}

/// Report a failure on stderr.
pub fn error(kind: ErrorKind, message: &str, as_json: bool) {
    if as_json {
        eprintln!(
            "{}",
            json!({ "error": { "kind": kind.name(), "message": message } })
        );
    } else {
        eprintln!("error: {}", clean(message));
    }
}

/// Drop control characters: Slack text is written by others, and escape
/// sequences could rewrite the terminal.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

pub fn message(message: &MessageView) {
    let mut out = format!(
        "{}  {}: {}",
        message.time.replace('T', " ").trim_end_matches('Z'),
        message.user_name,
        message.text.replace('\n', "\n    ")
    );
    if message.edited {
        out.push_str(" (edited)");
    }
    for file in &message.files {
        let _ = write!(out, "\n    [file {} {}]", file.id, file.name);
    }
    let mut notes = Vec::new();
    if let Some(replies) = message.reply_count {
        notes.push(format!("{replies} replies"));
    }
    notes.extend(
        message
            .reactions
            .iter()
            .map(|r| format!(":{}: {}", r.name, r.count)),
    );
    notes.push(message.r#ref.clone());
    let _ = write!(out, "\n    {}", notes.join("  "));
    line(&clean(&out));
}

pub fn history(history: &HistoryView) {
    history.messages.iter().for_each(message);
    if let Some(cursor) = &history.next_cursor {
        eprintln!("More: --cursor {}", clean(cursor));
    }
}

pub fn unread(unread: &UnreadView) {
    for channel in &unread.channels {
        let more = if channel.more { "+" } else { "" };
        line(&clean(&format!(
            "{} ({}{more} unread)",
            channel.name, channel.unread
        )));
        channel.messages.iter().for_each(message);
        line("");
    }
    if unread.channels.is_empty() {
        eprintln!(
            "Nothing unread in the {} conversations checked.",
            unread.checked
        );
    }
    if unread.unchecked > 0 {
        eprintln!(
            "{} more conversations were not checked; raise --limit.",
            unread.unchecked
        );
    }
}

pub fn written(result: &WriteResult) {
    let target = result.target.as_deref().unwrap_or("your account");
    let mut out = match (result.dry_run, &result.reason) {
        (true, None) => format!(
            "Would {} ({target}). Nothing was changed.",
            result.operation
        ),
        (true, Some(reason)) => format!("Would be refused: {reason}"),
        (false, _) => format!("Done: {} ({target})", result.operation),
    };
    if let (true, Some(text)) = (result.dry_run, &result.text) {
        let _ = write!(out, "\n    {}", text.replace('\n', "\n    "));
    }
    eprintln!("{}", clean(&out));
    if let Some(id) = result.r#ref.as_ref().or(result.file.as_ref()) {
        line(id);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn escape_sequences_never_reach_the_terminal() {
        assert_eq!(super::clean("a\u{1b}[2Jb\u{9b}c\r\nd"), "a[2Jbc\nd");
    }
}
