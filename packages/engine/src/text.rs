//! Slack's mrkdwn as readable text.

use serde_json::Value;

use bslackin_client::models::Message;

/// Looks up names for mentions.
pub trait Names {
    /// A person's name for `U…`.
    fn user(&self, id: &str) -> Option<String>;
    /// A channel's name for `C…`, without `#`.
    fn channel(&self, id: &str) -> Option<String>;
}

/// Replace `<…>` references with names and links, and unescape entities.
#[must_use]
pub fn render(text: &str, names: &dyn Names) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&unescape(&rest[..start]));
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            rest = &rest[start..];
            break;
        };
        out.push_str(&reference(&after[..end], names));
        rest = &after[end + 1..];
    }
    out.push_str(&unescape(rest));
    out
}

fn reference(inner: &str, names: &dyn Names) -> String {
    let (target, label) = match inner.split_once('|') {
        Some((target, label)) => (target, Some(unescape(label)).filter(|l| !l.is_empty())),
        None => (inner, None),
    };
    if let Some(id) = target.strip_prefix('@') {
        let name = names.user(id).or(label).unwrap_or_else(|| id.to_owned());
        return format!("@{name}");
    }
    if let Some(id) = target.strip_prefix('#') {
        let name = names.channel(id).or(label).unwrap_or_else(|| id.to_owned());
        return format!("#{name}");
    }
    if let Some(special) = target.strip_prefix('!') {
        // <!here>, <!subteam^S1|@team>, <!date^…|fallback>
        let word = special.split('^').next().unwrap_or(special);
        return label.unwrap_or_else(|| format!("@{word}"));
    }
    let url = unescape(target);
    match label {
        Some(label) if label != url && url.strip_prefix("mailto:") != Some(&label) => {
            format!("{label} ({url})")
        }
        Some(label) => label,
        None => url,
    }
}

#[must_use]
pub fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Whether a message notifies `me`, by name or through `@here` and such.
#[must_use]
pub fn mentions(text: &str, me: &str) -> bool {
    mentioned(text).any(|id| id == me)
        || ["<!here", "<!channel", "<!everyone"]
            .iter()
            .any(|word| text.contains(word))
}

/// User IDs mentioned in `text`.
pub fn mentioned(text: &str) -> impl Iterator<Item = &str> {
    text.split("<@")
        .skip(1)
        .filter_map(|rest| rest.split(['>', '|']).next())
        .filter(|id| !id.is_empty())
}

/// A message's text: its `text`, else what its blocks and attachments say
/// (many bots send only those).
#[must_use]
pub fn source(message: &Message) -> String {
    let mut parts = Vec::new();
    if message.text.trim().is_empty() {
        for block in &message.blocks {
            collect(block, &mut parts);
        }
    } else {
        parts.push(message.text.clone());
    }
    for attachment in &message.attachments {
        // Unfurled links repeat what the link says; bots' attachments do not.
        if attachment.get("from_url").is_some() {
            continue;
        }
        let before = parts.len();
        for key in ["pretext", "title", "text"] {
            if let Some(text) = attachment[key].as_str().filter(|t| !t.is_empty()) {
                parts.push(text.to_owned());
            }
        }
        if parts.len() == before
            && let Some(text) = attachment["fallback"].as_str()
        {
            parts.push(text.to_owned());
        }
    }
    parts.join("\n")
}

/// Every text in a block, in reading order.
pub fn collect(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect(item, out)),
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                out.push(text.clone());
            } else if let Some(text) = map.get("text") {
                collect(text, out);
            }
            for key in ["fields", "elements"] {
                if let Some(items) = map.get(key) {
                    collect(items, out);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Fixed;

    impl Names for Fixed {
        fn user(&self, id: &str) -> Option<String> {
            (id == "U1").then(|| "ann".to_owned())
        }
        fn channel(&self, id: &str) -> Option<String> {
            (id == "C1").then(|| "general".to_owned())
        }
    }

    #[test]
    fn references_become_names() {
        for (text, expected) in [
            ("hi <@U1>, see <#C1|old>", "hi @ann, see #general"),
            ("<@U9|bob> <@U8>", "@bob @U8"),
            ("<!here> <!subteam^S1|@team>", "@here @team"),
            (
                "<https://a.example/?a=1&amp;b=2|docs>",
                "docs (https://a.example/?a=1&b=2)",
            ),
            ("<https://a.example>", "https://a.example"),
            ("<mailto:a@b.example|a@b.example>", "a@b.example"),
            ("1 &lt; 2 &amp;&amp; x", "1 < 2 && x"),
            ("&amp;lt;", "&lt;"),
            ("dangling < bracket", "dangling < bracket"),
        ] {
            assert_eq!(render(text, &Fixed), expected);
        }
    }

    #[test]
    fn mentions_are_found() {
        let ids: Vec<_> = mentioned("<@U1> and <@U2|x>").collect();
        assert_eq!(ids, ["U1", "U2"]);
    }

    #[test]
    fn bot_messages_without_text_use_their_blocks() {
        let message = Message {
            blocks: vec![json!({
                "type": "section",
                "text": { "type": "mrkdwn", "text": "Deploy done" },
                "fields": [{ "type": "mrkdwn", "text": "v2" }],
            })],
            attachments: vec![json!({ "fallback": "build 7" })],
            ..Message::default()
        };
        assert_eq!(source(&message), "Deploy done\nv2\nbuild 7");
    }
}
