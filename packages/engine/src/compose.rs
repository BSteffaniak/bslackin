//! Outgoing text: what people type to what Slack expects, and back.

use crate::directory::Directory;
use crate::text::unescape;
use crate::{EngineError, Session};

/// Slack's references, which pass through as typed.
fn is_reference(inner: &str) -> bool {
    inner.starts_with("https://")
        || inner.starts_with("http://")
        || inner.starts_with("mailto:")
        || inner.starts_with("@U")
        || inner.starts_with("@W")
        || inner.starts_with("#C")
        || inner.starts_with('!')
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// Turn `@handle`, `#channel` and `@here` into references and escape the
/// rest. Names inside code stay as typed.
fn encode(text: &str, names: &Directory) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before = None;
    let mut code = false;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let starts = before.is_none_or(|b: char| !is_name(b));
        if c == '<'
            && !code
            && let Some((inner, tail)) = after.split_once('>')
            && is_reference(inner)
        {
            out.push('<');
            out.push_str(inner);
            out.push('>');
            rest = tail;
            before = Some('>');
            continue;
        }
        if matches!(c, '@' | '#')
            && !code
            && starts
            && let Some((reference, length)) = reference(c, after, names)
        {
            out.push_str(&reference);
            rest = &after[length..];
            before = Some('>');
            continue;
        }
        match c {
            '`' => {
                code = !code;
                out.push(c);
            }
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
        before = Some(c);
        rest = after;
    }
    out
}

fn reference(mark: char, after: &str, names: &Directory) -> Option<(String, usize)> {
    let end = after.find(|c| !is_name(c)).unwrap_or(after.len());
    let mut name = &after[..end];
    // A name may contain dots, or be followed by one.
    loop {
        if name.is_empty() {
            return None;
        }
        let found = if mark == '#' {
            names.by_name(name).map(|c| format!("<#{}>", c.id))
        } else if matches!(name, "here" | "channel" | "everyone") {
            Some(format!("<!{name}>"))
        } else {
            let mut people = names.users.values().filter(|u| !u.deleted);
            people
                .find(|u| u.name == name)
                .map(|u| format!("<@{}>", u.id))
        };
        if let Some(found) = found {
            return Some((found, name.len()));
        }
        name = name.strip_suffix(['.', '-', '_'])?;
    }
}

/// The reverse, for editing a sent message.
fn decode(text: &str, names: &Directory) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((head, after)) = rest.split_once('<') {
        out.push_str(&unescape(head));
        let Some((inner, tail)) = after.split_once('>') else {
            out.push_str(&unescape(&rest[head.len()..]));
            return out;
        };
        rest = tail;
        let target = inner.split('|').next().unwrap_or(inner);
        let known = match target.split_at_checked(1) {
            Some(("@", id)) => names.users.get(id).map(|u| format!("@{}", u.name)),
            Some(("#", id)) => {
                let channel = names.conversation(id).and_then(|c| c.name.as_ref());
                channel.map(|name| format!("#{name}"))
            }
            Some(("!", group @ ("here" | "channel" | "everyone"))) => Some(format!("@{group}")),
            Some(("!", _)) => None,
            _ => (inner == target).then(|| unescape(target)),
        };
        out.push_str(&known.unwrap_or_else(|| format!("<{inner}>")));
    }
    out.push_str(&unescape(rest));
    out
}

impl Session {
    /// Text as people type it (`@ann see #general`) as Slack's mrkdwn, with
    /// mentions that notify.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if names cannot be loaded
    pub async fn encode(&self, text: &str) -> Result<String, EngineError> {
        Ok(encode(text, &*self.directory().await?))
    }

    /// A message's source as people would type it.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if names cannot be loaded
    pub async fn decode(&self, text: &str) -> Result<String, EngineError> {
        Ok(decode(text, &*self.directory().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bslackin_client::models::{Conversation, User};

    fn names() -> Directory {
        let mut names = Directory::default();
        for (id, name) in [("U1", "ann"), ("U2", "ann.lee")] {
            names.users.insert(
                id.into(),
                User {
                    id: id.into(),
                    name: name.into(),
                    ..User::default()
                },
            );
        }
        names.conversations.insert(
            "C1".into(),
            Conversation {
                id: "C1".into(),
                name: Some("general".into()),
                ..Conversation::default()
            },
        );
        names
    }

    #[test]
    fn names_become_references_and_survive_editing() {
        let typed = "@ann. and @ann.lee, see #general & me@ann.example <b> `@ann` @here";
        let sent = encode(typed, &names());
        assert_eq!(
            sent,
            "<@U1>. and <@U2>, see <#C1> &amp; me@ann.example &lt;b&gt; `@ann` <!here>"
        );
        assert_eq!(decode(&sent, &names()), typed);
    }

    #[test]
    fn labelled_links_survive_editing() {
        let sent = "see <https://x.example?a=1&amp;b=2|the site> and <https://y.example>";
        let typed = decode(sent, &names());
        assert_eq!(
            typed,
            "see <https://x.example?a=1&amp;b=2|the site> and https://y.example"
        );
        assert!(
            encode(&typed, &names()).starts_with("see <https://x.example?a=1&amp;b=2|the site>")
        );
    }

    #[test]
    fn unknown_names_stay_as_typed() {
        assert_eq!(encode("@nobody #nowhere", &names()), "@nobody #nowhere");
    }
}
