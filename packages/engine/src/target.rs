//! Naming conversations and messages: `#name`, `@handle`, IDs and links.

use crate::EngineError;

/// A parsed reference, not yet looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A conversation ID.
    Channel(String),
    /// A channel name, without `#`.
    Name(String),
    /// A person's handle or name, without `@`.
    Handle(String),
    /// A user ID.
    User(String),
    /// A message in a conversation.
    Message {
        /// The conversation.
        place: Box<Self>,
        /// The message.
        ts: String,
        /// Its thread, when the reference says.
        thread_ts: Option<String>,
    },
}

/// A conversation that was looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Its ID; absent for a DM that has never been opened.
    pub id: Option<String>,
    /// The other person, for DMs.
    pub user: Option<String>,
    /// `#name` or `@handle`.
    pub label: String,
}

impl Place {
    /// Whether a policy entry names this conversation.
    #[must_use]
    pub fn matches(&self, entry: &str) -> bool {
        self.id.as_deref() == Some(entry)
            || self.user.as_deref() == Some(entry)
            || self.label == entry
            || self.label.strip_prefix('#') == Some(entry)
    }
}

/// A message that was looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageAt {
    /// The conversation.
    pub place: Place,
    /// Its ID.
    pub channel: String,
    /// The message.
    pub ts: String,
    /// Its thread, when the reference said.
    pub thread_ts: Option<String>,
}

fn is_id(text: &str, prefixes: &[char]) -> bool {
    text.len() >= 9
        && text.starts_with(prefixes)
        && text
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Whether `text` is a Slack timestamp (`1718000000.123456`).
pub fn is_ts(text: &str) -> bool {
    text.split_once('.').is_some_and(|(seconds, fraction)| {
        !seconds.is_empty()
            && !fraction.is_empty()
            && (seconds.bytes().chain(fraction.bytes())).all(|b| b.is_ascii_digit())
    })
}

impl Target {
    /// Parse `#name`, `name`, `@handle`, an ID, a Slack link, or
    /// `<conversation>:<ts>`.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if it is none of those
    pub fn parse(text: &str) -> Result<Self, EngineError> {
        let text = text.trim();
        let invalid = || {
            EngineError::Invalid(format!(
                "`{text}` is not a #channel, @person, ID, Slack link or <channel>:<ts>"
            ))
        };
        if text.starts_with("https://") {
            return parse_link(text).ok_or_else(invalid);
        }
        if let Some((place, ts)) = text.rsplit_once(':')
            && is_ts(ts)
        {
            return Ok(Self::Message {
                place: Box::new(Self::parse(place)?),
                ts: ts.to_owned(),
                thread_ts: None,
            });
        }
        if let Some(handle) = text.strip_prefix('@').filter(|h| !h.is_empty()) {
            return Ok(if is_id(handle, &['U', 'W']) {
                Self::User(handle.to_owned())
            } else {
                Self::Handle(handle.to_owned())
            });
        }
        if is_id(text, &['C', 'G', 'D']) {
            return Ok(Self::Channel(text.to_owned()));
        }
        if is_id(text, &['U', 'W']) {
            return Ok(Self::User(text.to_owned()));
        }
        let name = text.strip_prefix('#').unwrap_or(text);
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || "/:#@".contains(c)) {
            return Err(invalid());
        }
        Ok(Self::Name(name.to_owned()))
    }
}

/// `https://team.slack.com/archives/C…/p…?thread_ts=…`.
fn parse_link(url: &str) -> Option<Target> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !host.ends_with(".slack.com") {
        return None;
    }
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let mut parts = path.strip_prefix("archives/")?.split('/');
    let channel = parts.next().filter(|id| is_id(id, &['C', 'G', 'D']))?;
    let place = Target::Channel(channel.to_owned());
    let Some(message) = parts.next().filter(|p| !p.is_empty()) else {
        return Some(place);
    };
    let digits = message.strip_prefix('p')?;
    if digits.len() < 7 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (seconds, fraction) = digits.split_at(digits.len() - 6);
    let thread_ts = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("thread_ts="))
        .filter(|ts| is_ts(ts))
        .map(str::to_owned);
    Some(Target::Message {
        place: Box::new(place),
        ts: format!("{seconds}.{fraction}"),
        thread_ts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_parses() {
        let channel = || Target::Channel("C0123456789".into());
        for (text, expected) in [
            ("#general", Target::Name("general".into())),
            ("general", Target::Name("general".into())),
            ("@ann.lee", Target::Handle("ann.lee".into())),
            ("@U0123456789", Target::User("U0123456789".into())),
            ("U0123456789", Target::User("U0123456789".into())),
            ("C0123456789", channel()),
            ("https://acme.slack.com/archives/C0123456789", channel()),
            (
                "#general:1718000000.123456",
                Target::Message {
                    place: Box::new(Target::Name("general".into())),
                    ts: "1718000000.123456".into(),
                    thread_ts: None,
                },
            ),
            (
                "https://acme.slack.com/archives/C0123456789/p1718000000123456?thread_ts=1717000000.000100&cid=C0123456789",
                Target::Message {
                    place: Box::new(channel()),
                    ts: "1718000000.123456".into(),
                    thread_ts: Some("1717000000.000100".into()),
                },
            ),
        ] {
            assert_eq!(Target::parse(text).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn nonsense_is_refused() {
        for text in [
            "",
            "#",
            "two words",
            "https://example.com/archives/C0123456789",
            "https://acme.slack.com/archives/C0123456789/pzz",
        ] {
            assert!(Target::parse(text).is_err(), "{text}");
        }
    }
}
