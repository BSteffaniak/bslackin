//! Suggestions while typing: `@ann`, `#general`, `:tada:`.

use bslackin_engine::{ChannelView, UserView};

use crate::lines;

/// Most suggestions shown.
const MOST: usize = 7;

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What replaces the word.
    pub insert: String,
    /// What is shown.
    pub label: String,
    /// More about it.
    pub detail: String,
}

/// The suggestions for the word before the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Bytes of the word, which the choice replaces.
    pub bytes: usize,
    /// Best first.
    pub items: Vec<Suggestion>,
    /// The highlighted one.
    pub selected: usize,
}

/// What there is to suggest from.
pub struct Sources<'a> {
    /// Active people.
    pub people: &'a [UserView],
    /// The user's conversations.
    pub channels: &'a [ChannelView],
    /// The workspace's own emoji.
    pub emoji: &'a [String],
}

/// How well `text` matches a lowercase `query`: lower is better.
#[must_use]
pub fn rank(text: &str, query: &str) -> Option<usize> {
    let text = text.to_lowercase();
    if query.is_empty() {
        return Some(3);
    }
    match text.find(query) {
        Some(0) if text.len() == query.len() => Some(0),
        Some(0) => Some(1),
        Some(at) => {
            let boundary = !text[..at].ends_with(char::is_alphanumeric);
            Some(if boundary { 2 } else { 4 })
        }
        None => {
            // Letters in order, as in `gnrl` for `general`.
            let mut rest = text.chars();
            let scattered = query.chars().all(|q| rest.any(|c| c == q));
            (scattered && query.len() > 1).then_some(9)
        }
    }
}

fn best(mut found: Vec<(usize, Suggestion)>) -> Vec<Suggestion> {
    found.sort_by(|a, b| {
        (a.0, a.1.label.len(), &a.1.label).cmp(&(b.0, b.1.label.len(), &b.1.label))
    });
    found.truncate(MOST);
    found.into_iter().map(|(_, s)| s).collect()
}

impl Sources<'_> {
    /// Suggestions for what was just typed, if it asks for any.
    #[must_use]
    pub fn complete(&self, before_cursor: &str) -> Option<Completion> {
        let word = before_cursor
            .rsplit(|c: char| c.is_whitespace() || "([{\"'".contains(c))
            .next()?;
        let sigil = word.chars().next()?;
        let query = word[sigil.len_utf8()..].to_lowercase();
        if query.contains(['@', '#', ':']) {
            return None;
        }
        let items = match sigil {
            '@' => self.people(&query),
            '#' => self.channels(&query),
            // `:` alone is usually punctuation, `:)` a face.
            ':' if query.len() >= 2 => self.emoji(&query),
            _ => return None,
        };
        (!items.is_empty()).then_some(Completion {
            bytes: word.len(),
            items,
            selected: 0,
        })
    }

    fn people(&self, query: &str) -> Vec<Suggestion> {
        let groups = [
            ("here", "Everyone active in the channel"),
            ("channel", "Everyone in the channel"),
        ];
        let groups = groups
            .into_iter()
            .filter(|_| !query.is_empty())
            .filter_map(|(name, what)| {
                let rank = rank(name, query).filter(|r| *r < 2)?;
                Some((
                    rank + 1,
                    Suggestion {
                        insert: format!("@{name} "),
                        label: format!("@{name}"),
                        detail: what.to_owned(),
                    },
                ))
            });
        let people = self.people.iter().filter_map(|person| {
            let names = [
                Some(&person.handle),
                Some(&person.name),
                person.real_name.as_ref(),
            ];
            let rank = names
                .into_iter()
                .flatten()
                .filter_map(|n| rank(n, query))
                .min()?;
            Some((
                rank,
                Suggestion {
                    insert: format!("@{} ", person.handle),
                    label: format!("@{}", person.handle),
                    detail: person
                        .real_name
                        .clone()
                        .unwrap_or_else(|| person.name.clone()),
                },
            ))
        });
        best(people.chain(groups).collect())
    }

    fn channels(&self, query: &str) -> Vec<Suggestion> {
        let channels = self.channels.iter().filter_map(|channel| {
            let name = channel.name.strip_prefix('#')?;
            Some((
                rank(name, query)?,
                Suggestion {
                    insert: format!("{} ", channel.name),
                    label: channel.name.clone(),
                    detail: channel.topic.clone().unwrap_or_default(),
                },
            ))
        });
        best(channels.collect())
    }

    fn emoji(&self, query: &str) -> Vec<Suggestion> {
        best(self.find_emoji(query))
    }

    /// Emoji matching a name.
    #[must_use]
    pub fn find_emoji(&self, query: &str) -> Vec<(usize, Suggestion)> {
        let suggestion = |name: &str| Suggestion {
            insert: format!(":{name}: "),
            label: format!(":{name}:"),
            detail: lines::emoji(name),
        };
        let standard = emojis::iter().filter_map(|emoji| {
            let found = emoji
                .shortcodes()
                .filter_map(|name| Some((rank(name, query)?, name)));
            let (rank, name) = found.min()?;
            Some((rank, suggestion(name)))
        });
        let own = self
            .emoji
            .iter()
            .filter_map(|name| Some((rank(name, query)?, suggestion(name))));
        own.chain(standard).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(handle: &str, name: &str) -> UserView {
        UserView {
            id: format!("U{handle}"),
            handle: handle.to_owned(),
            name: name.to_owned(),
            real_name: None,
            title: None,
            tz: None,
            bot: false,
        }
    }

    #[test]
    fn only_a_word_with_a_sigil_is_completed() {
        let people = [person("ann", "Ann Lee"), person("joanna", "Joanna")];
        let sources = Sources {
            people: &people,
            channels: &[],
            emoji: &["acme".to_owned()],
        };
        let found = sources.complete("hi @an").unwrap();
        assert_eq!(found.bytes, 3);
        assert_eq!(found.items[0].insert, "@ann ");
        assert_eq!(found.items[1].label, "@joanna");
        assert_eq!(sources.complete("me@ann"), None);
        assert_eq!(sources.complete("hi "), None);
        assert_eq!(sources.complete("so :)"), None);
        assert_eq!(sources.complete(":acm").unwrap().items[0].insert, ":acme: ");
        assert_eq!(sources.complete(":tada").unwrap().items[0].detail, "🎉");
    }
}
