//! Messages as structured content, for surfaces that lay them out.
//!
//! Slack describes a message three ways: Block Kit blocks, mrkdwn text, and
//! legacy attachments. All become [`Block`]s here, with names resolved and
//! control characters removed, so a surface only decides how they look.

use bslackin_client::models::Message;
use serde_json::Value;

use crate::text::{Names, unescape};

/// Nested lists and attachments deeper than this are flattened.
const MAX_DEPTH: usize = 8;

/// A block of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Text, possibly with line breaks.
    Paragraph(Vec<Span>),
    /// A heading.
    Heading(Vec<Span>),
    /// Small print.
    Context(Vec<Span>),
    /// A quotation.
    Quote(Vec<Span>),
    /// Preformatted text.
    Code(String),
    /// A list item.
    Item {
        /// Nesting, from 0.
        indent: usize,
        /// Its number, in an ordered list.
        number: Option<u64>,
        /// The text.
        spans: Vec<Span>,
    },
    /// A horizontal rule.
    Divider,
    /// An image hosted anywhere (it is not fetched).
    Image {
        /// Its description.
        alt: String,
    },
    /// Buttons and menus, which only work in Slack itself.
    Controls(Vec<String>),
    /// Set apart: a link preview or a bot's attachment.
    Attachment(Vec<Self>),
}

/// How a span is emphasized.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent styles, as in Slack
pub struct Emphasis {
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Struck through.
    pub strike: bool,
    /// Inline code.
    pub code: bool,
}

/// What a span is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SpanKind {
    /// Text.
    #[default]
    Text,
    /// A mention of a person, group or everyone.
    Mention {
        /// It notifies the signed-in user.
        me: bool,
    },
    /// A channel, by ID.
    Channel(String),
    /// A link.
    Link(String),
    /// An emoji; the text is its name without colons.
    Emoji,
}

/// A run of text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    /// The text.
    pub text: String,
    /// Its emphasis.
    pub emphasis: Emphasis,
    /// What it is.
    pub kind: SpanKind,
}

/// Resolves names while parsing.
pub struct Parser<'a> {
    /// Names of people and channels.
    pub names: &'a dyn Names,
    /// The signed-in user.
    pub me: &'a str,
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .collect()
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

impl Parser<'_> {
    /// A message's content.
    #[must_use]
    pub fn message(&self, message: &Message) -> Vec<Block> {
        let mut out = Vec::new();
        self.blocks(&message.blocks, &mut out, 0);
        if out.is_empty() && !message.text.trim().is_empty() {
            out = self.mrkdwn(&message.text);
        }
        for attachment in &message.attachments {
            let inner = self.attachment(attachment);
            if !inner.is_empty() {
                out.push(Block::Attachment(inner));
            }
        }
        out
    }

    fn attachment(&self, value: &Value) -> Vec<Block> {
        let mut out = Vec::new();
        self.blocks(list(&value["blocks"]), &mut out, 1);
        if !out.is_empty() {
            return out;
        }
        if let Some(text) = value["pretext"].as_str().filter(|t| !t.is_empty()) {
            out.extend(self.mrkdwn(text));
        }
        let source = ["author_name", "service_name"]
            .iter()
            .map(|key| text_of(&value[*key]))
            .find(|name| !name.is_empty());
        if let Some(source) = source {
            out.push(Block::Context(vec![plain(source)]));
        }
        if let Some(title) = value["title"].as_str().filter(|t| !t.is_empty()) {
            let kind = value["title_link"]
                .as_str()
                .map_or(SpanKind::Text, |url| SpanKind::Link(clean(url)));
            out.push(Block::Heading(vec![Span {
                kind,
                ..plain(&unescape(title))
            }]));
        }
        if let Some(text) = value["text"].as_str().filter(|t| !t.is_empty()) {
            out.extend(self.mrkdwn(text));
        }
        for field in list(&value["fields"]) {
            let mut spans = vec![Span {
                emphasis: Emphasis {
                    bold: true,
                    ..Emphasis::default()
                },
                ..plain(&format!("{}: ", text_of(&field["title"])))
            }];
            spans.extend(self.inline(text_of(&field["value"])));
            out.push(Block::Paragraph(spans));
        }
        if out.is_empty()
            && let Some(text) = value["fallback"].as_str().filter(|t| !t.is_empty())
        {
            out.extend(self.mrkdwn(text));
        }
        out
    }

    fn blocks(&self, blocks: &[Value], out: &mut Vec<Block>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for block in blocks {
            match text_of(&block["type"]) {
                "rich_text" => self.rich_text(list(&block["elements"]), out),
                "header" => out.push(Block::Heading(self.object(&block["text"]))),
                "section" => {
                    if block["text"].is_object() {
                        out.extend(self.text_object(&block["text"]));
                    }
                    for field in list(&block["fields"]) {
                        out.extend(self.text_object(field));
                    }
                    Self::accessory(&block["accessory"], out);
                }
                "markdown" => out.extend(self.mrkdwn(text_of(&block["text"]))),
                "context" => {
                    let mut spans: Vec<Span> = Vec::new();
                    for element in list(&block["elements"]) {
                        if text_of(&element["type"]) == "image" {
                            continue;
                        }
                        if !spans.is_empty() {
                            spans.push(plain("  "));
                        }
                        spans.extend(self.object(element));
                    }
                    if !spans.is_empty() {
                        out.push(Block::Context(spans));
                    }
                }
                "divider" => out.push(Block::Divider),
                "image" | "video" => out.push(Block::Image {
                    alt: clean(
                        [&block["title"]["text"], &block["alt_text"]]
                            .into_iter()
                            .map(text_of)
                            .find(|t| !t.is_empty())
                            .unwrap_or("image"),
                    ),
                }),
                "actions" | "input" => {
                    let labels: Vec<String> = list(&block["elements"])
                        .iter()
                        .filter_map(control)
                        .collect();
                    if !labels.is_empty() {
                        out.push(Block::Controls(labels));
                    }
                }
                "table" => self.table(block, out),
                _ => {
                    let mut parts = Vec::new();
                    crate::text::collect(block, &mut parts);
                    out.extend(parts.iter().flat_map(|part| self.mrkdwn(part)));
                }
            }
        }
    }

    fn table(&self, block: &Value, out: &mut Vec<Block>) {
        for row in list(&block["rows"]) {
            let mut spans: Vec<Span> = Vec::new();
            for (index, cell) in list(row).iter().enumerate() {
                if index > 0 {
                    spans.push(plain("  │  "));
                }
                if text_of(&cell["type"]) == "raw_text" {
                    spans.push(plain(text_of(&cell["text"])));
                }
                for section in list(&cell["elements"]) {
                    spans.extend(self.elements(&section["elements"]));
                }
            }
            out.push(Block::Paragraph(spans));
        }
    }

    fn accessory(value: &Value, out: &mut Vec<Block>) {
        if text_of(&value["type"]) == "image" {
            out.push(Block::Image {
                alt: clean(text_of(&value["alt_text"])),
            });
        } else if let Some(label) = control(value) {
            out.push(Block::Controls(vec![label]));
        }
    }

    fn text_object(&self, value: &Value) -> Vec<Block> {
        if text_of(&value["type"]) == "plain_text" {
            return vec![Block::Paragraph(emoji_only(text_of(&value["text"])))];
        }
        self.mrkdwn(text_of(&value["text"]))
    }

    fn object(&self, value: &Value) -> Vec<Span> {
        let text = text_of(&value["text"]);
        if text_of(&value["type"]) == "plain_text" {
            emoji_only(text)
        } else {
            self.inline(text)
        }
    }

    fn rich_text(&self, elements: &[Value], out: &mut Vec<Block>) {
        for element in elements {
            match text_of(&element["type"]) {
                "rich_text_list" => {
                    let indent = usize::try_from(element["indent"].as_u64().unwrap_or(0))
                        .unwrap_or(0)
                        .min(MAX_DEPTH);
                    let first = element["offset"].as_u64().unwrap_or(0) + 1;
                    let ordered = text_of(&element["style"]) == "ordered";
                    for (number, item) in (first..).zip(list(&element["elements"])) {
                        out.push(Block::Item {
                            indent,
                            number: ordered.then_some(number),
                            spans: self.elements(&item["elements"]),
                        });
                    }
                }
                "rich_text_quote" => out.push(Block::Quote(self.elements(&element["elements"]))),
                "rich_text_preformatted" => {
                    let spans = self.elements(&element["elements"]);
                    out.push(Block::Code(spans.into_iter().map(|s| s.text).collect()));
                }
                _ => {
                    let mut spans = self.elements(&element["elements"]);
                    // A section ends with a line break when something follows.
                    if let Some(last) = spans.last_mut()
                        && let Some(cut) = last.text.strip_suffix('\n')
                    {
                        last.text = cut.to_owned();
                    }
                    spans.retain(|span| !span.text.is_empty());
                    if !spans.is_empty() {
                        out.push(Block::Paragraph(spans));
                    }
                }
            }
        }
    }

    fn elements(&self, elements: &Value) -> Vec<Span> {
        list(elements)
            .iter()
            .map(|element| {
                let style = |key: &str| element["style"][key].as_bool().unwrap_or(false);
                let mut span = match text_of(&element["type"]) {
                    "user" => self.person(text_of(&element["user_id"]), None),
                    "channel" => self.channel(text_of(&element["channel_id"]), None),
                    "link" => {
                        let url = text_of(&element["url"]);
                        let label = element["text"].as_str().filter(|t| !t.is_empty());
                        Span {
                            kind: SpanKind::Link(clean(url)),
                            ..plain(label.unwrap_or(url))
                        }
                    }
                    "emoji" => Span {
                        kind: SpanKind::Emoji,
                        ..plain(text_of(&element["name"]))
                    },
                    "broadcast" => everyone(text_of(&element["range"])),
                    "usergroup" => mention("group", false),
                    "date" => plain(text_of(&element["fallback"])),
                    "color" => plain(text_of(&element["value"])),
                    _ => plain(text_of(&element["text"])),
                };
                span.emphasis = Emphasis {
                    bold: style("bold"),
                    italic: style("italic"),
                    strike: style("strike"),
                    code: style("code"),
                };
                span
            })
            .collect()
    }

    fn person(&self, id: &str, label: Option<&str>) -> Span {
        let name = self
            .names
            .user(id)
            .or_else(|| label.map(str::to_owned))
            .unwrap_or_else(|| id.to_owned());
        mention(&name, id == self.me)
    }

    fn channel(&self, id: &str, label: Option<&str>) -> Span {
        let name = self
            .names
            .channel(id)
            .or_else(|| label.map(str::to_owned))
            .unwrap_or_else(|| id.to_owned());
        Span {
            kind: SpanKind::Channel(id.to_owned()),
            ..plain(&format!("#{name}"))
        }
    }

    /// Slack's mrkdwn.
    #[must_use]
    pub fn mrkdwn(&self, text: &str) -> Vec<Block> {
        let mut out = Vec::new();
        for (index, part) in text.split("```").enumerate() {
            // An unclosed fence is just text.
            let closed = text.matches("```").count() > index;
            if index % 2 == 1 && closed {
                out.push(Block::Code(clean(&unescape(part.trim_matches('\n')))));
                continue;
            }
            let part = if index % 2 == 1 {
                format!("```{part}")
            } else {
                part.to_owned()
            };
            self.lines(part.trim_matches('\n'), &mut out);
        }
        out
    }

    fn lines(&self, text: &str, out: &mut Vec<Block>) {
        let mut quoted: Option<bool> = None;
        let mut group: Vec<&str> = Vec::new();
        let flush = |quoted: Option<bool>, group: &mut Vec<&str>, out: &mut Vec<Block>| {
            let joined = group.join("\n");
            group.clear();
            if joined.trim().is_empty() {
                return;
            }
            let spans = self.inline(&joined);
            out.push(if quoted == Some(true) {
                Block::Quote(spans)
            } else {
                Block::Paragraph(spans)
            });
        };
        for line in text.lines() {
            let quote = line
                .strip_prefix("&gt;")
                .or_else(|| line.strip_prefix('>'))
                .map(|rest| rest.strip_prefix(' ').unwrap_or(rest));
            if quoted.is_some_and(|q| q != quote.is_some()) {
                flush(quoted, &mut group, out);
            }
            quoted = Some(quote.is_some());
            group.push(quote.unwrap_or(line));
        }
        flush(quoted, &mut group, out);
    }

    /// One run of mrkdwn text.
    #[must_use]
    pub fn inline(&self, text: &str) -> Vec<Span> {
        let mut inline = Inline {
            parser: self,
            out: Vec::new(),
            text: String::new(),
        };
        inline.parse(text, Emphasis::default());
        inline.out
    }

    /// What is between `<` and `>`.
    fn reference(&self, inner: &str) -> Span {
        let (target, label) = match inner.split_once('|') {
            Some((target, label)) => (target, Some(label).filter(|l| !l.is_empty())),
            None => (inner, None),
        };
        if let Some(id) = target.strip_prefix('@') {
            return self.person(id, label);
        }
        if let Some(id) = target.strip_prefix('#') {
            return self.channel(id, label);
        }
        if let Some(special) = target.strip_prefix('!') {
            let word = special.split('^').next().unwrap_or(special);
            return match (word, label) {
                ("here" | "channel" | "everyone", _) => everyone(word),
                ("date", Some(label)) => plain(&unescape(label)),
                (_, Some(label)) => mention(label.trim_start_matches('@'), false),
                (word, None) => mention(word, false),
            };
        }
        let url = clean(&unescape(target));
        Span {
            text: label.map_or_else(
                || url.trim_start_matches("mailto:").to_owned(),
                |label| clean(&unescape(label)),
            ),
            kind: SpanKind::Link(url),
            emphasis: Emphasis::default(),
        }
    }
}

struct Inline<'a, 'p> {
    parser: &'a Parser<'p>,
    out: Vec<Span>,
    text: String,
}

impl Inline<'_, '_> {
    fn flush(&mut self, emphasis: Emphasis) {
        if !self.text.is_empty() {
            let text = clean(&unescape(&std::mem::take(&mut self.text)));
            self.out.push(Span {
                text,
                emphasis,
                kind: SpanKind::Text,
            });
        }
    }

    fn parse(&mut self, text: &str, emphasis: Emphasis) {
        let mut rest = text;
        let mut before: Option<char> = None;
        while let Some(c) = rest.chars().next() {
            let after = &rest[c.len_utf8()..];
            let boundary = before.is_none_or(|b| !b.is_alphanumeric());
            if c == '<'
                && let Some((inner, tail)) = after.split_once('>')
                && inner.starts_with(|c: char| "@#!".contains(c) || c.is_ascii_alphabetic())
            {
                self.flush(emphasis);
                let mut span = self.parser.reference(inner);
                span.emphasis = emphasis;
                self.out.push(span);
                rest = tail;
                before = Some('>');
                continue;
            }
            if c == ':'
                && boundary
                && let Some((name, tail)) = emoji_name(after)
            {
                self.flush(emphasis);
                self.out.push(Span {
                    text: name.to_owned(),
                    emphasis,
                    kind: SpanKind::Emoji,
                });
                rest = tail;
                before = Some(':');
                continue;
            }
            if boundary
                && !emphasis.code
                && "*_~`".contains(c)
                && !after.starts_with(c)
                && let Some((inner, tail)) = delimited(after, c)
            {
                self.flush(emphasis);
                let mut inside = emphasis;
                match c {
                    '*' => inside.bold = true,
                    '_' => inside.italic = true,
                    '~' => inside.strike = true,
                    _ => inside.code = true,
                }
                if c == '`' {
                    inner.clone_into(&mut self.text);
                } else {
                    self.parse(inner, inside);
                }
                self.flush(inside);
                rest = tail;
                before = Some(c);
                continue;
            }
            self.text.push(c);
            before = Some(c);
            rest = after;
        }
        self.flush(emphasis);
    }
}

/// Text up to the closing `mark`, when it reads as emphasis.
fn delimited(after: &str, mark: char) -> Option<(&str, &str)> {
    if after.starts_with(char::is_whitespace) {
        return None;
    }
    let line = after.split('\n').next().unwrap_or(after);
    for (at, _) in line.match_indices(mark) {
        let (inner, tail) = (&after[..at], &after[at + mark.len_utf8()..]);
        let ends = tail.chars().next().is_none_or(|c| !c.is_alphanumeric());
        if !inner.is_empty() && !inner.ends_with(char::is_whitespace) && ends {
            return Some((inner, tail));
        }
    }
    None
}

/// `smile: …` → `smile` and the rest.
fn emoji_name(after: &str) -> Option<(&str, &str)> {
    let (name, tail) = after.split_once(':')?;
    let valid = !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .any(|c| c.is_ascii_lowercase() || c == '+' || c == '-' || c == '1')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_+-'".contains(c));
    // `10:30:45` is a time.
    (valid && !name.chars().all(|c| c.is_ascii_digit())).then(|| {
        let tail = skin_tone(tail).unwrap_or(tail);
        (name, tail)
    })
}

/// Drop `:skin-tone-3:` after an emoji.
fn skin_tone(tail: &str) -> Option<&str> {
    let rest = tail.strip_prefix(":skin-tone-")?;
    rest.split_once(':').map(|(_, tail)| tail)
}

fn plain(text: &str) -> Span {
    Span {
        text: clean(text),
        ..Span::default()
    }
}

fn mention(name: &str, me: bool) -> Span {
    Span {
        kind: SpanKind::Mention { me },
        ..plain(&format!("@{name}"))
    }
}

fn everyone(word: &str) -> Span {
    mention(word, true)
}

fn control(value: &Value) -> Option<String> {
    let label = [&value["text"]["text"], &value["placeholder"]["text"]]
        .into_iter()
        .map(text_of)
        .find(|t| !t.is_empty())?;
    Some(clean(label))
}

/// Plain text, whose only markup is emoji.
fn emoji_only(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == ':' {
            let rest: String = chars.clone().collect();
            if let Some((name, tail)) = emoji_name(&rest) {
                if !run.is_empty() {
                    out.push(plain(&std::mem::take(&mut run)));
                }
                out.push(Span {
                    kind: SpanKind::Emoji,
                    ..plain(name)
                });
                let skip = rest.chars().count() - tail.chars().count();
                for _ in 0..skip {
                    chars.next();
                }
                continue;
            }
        }
        run.push(c);
    }
    if !run.is_empty() {
        out.push(plain(&run));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixed;

    impl Names for Fixed {
        fn user(&self, id: &str) -> Option<String> {
            (id == "U1").then(|| "Ann".to_owned())
        }

        fn channel(&self, id: &str) -> Option<String> {
            (id == "C1").then(|| "general".to_owned())
        }
    }

    const PARSER: Parser<'static> = Parser {
        names: &Fixed,
        me: "U1",
    };

    fn texts(spans: &[Span]) -> Vec<&str> {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn emphasis_needs_word_boundaries() {
        let spans = PARSER.inline("a *b _c_* snake_case_name 2*3*4 `x_*y*`");
        assert_eq!(
            texts(&spans),
            ["a ", "b ", "c", " snake_case_name 2*3*4 ", "x_*y*"]
        );
        assert!(spans[2].emphasis.bold && spans[2].emphasis.italic);
        assert!(spans[4].emphasis.code);
    }

    #[test]
    fn references_and_emoji_are_resolved() {
        let spans =
            PARSER.inline("<@U1> <#C1> <https://x.example|site> :+1: at 10:30:45 &lt;b&gt;");
        assert_eq!(spans[0].kind, SpanKind::Mention { me: true });
        assert_eq!(spans[0].text, "@Ann");
        assert_eq!(spans[2].kind, SpanKind::Channel("C1".into()));
        assert_eq!(spans[4].kind, SpanKind::Link("https://x.example".into()));
        assert_eq!(spans[6].kind, SpanKind::Emoji);
        assert_eq!(spans[7].text, " at 10:30:45 <b>");
    }

    #[test]
    fn mrkdwn_splits_code_and_quotes() {
        let blocks = PARSER.mrkdwn("hi\n&gt; said\n&gt; more\n```\nlet x = 1;\n```\nbye ``` open");
        assert!(matches!(&blocks[0], Block::Paragraph(s) if texts(s) == ["hi"]));
        assert!(matches!(&blocks[1], Block::Quote(s) if texts(s) == ["said\nmore"]));
        assert_eq!(blocks[2], Block::Code("let x = 1;".into()));
        assert!(matches!(blocks[3], Block::Paragraph(_)));
        assert!(matches!(&blocks[4], Block::Paragraph(s) if texts(s) == ["``` open"]));
    }

    #[test]
    fn rich_text_lists_keep_their_numbers() {
        let message = Message {
            text: "fallback".into(),
            blocks: vec![json!({ "type": "rich_text", "elements": [
                { "type": "rich_text_section", "elements": [{ "type": "text", "text": "Plan\n", "style": { "bold": true } }] },
                { "type": "rich_text_list", "style": "ordered", "offset": 2, "indent": 1, "elements": [
                    { "type": "rich_text_section", "elements": [{ "type": "user", "user_id": "U1" }] },
                ] },
            ] })],
            ..Message::default()
        };
        let blocks = PARSER.message(&message);
        assert!(
            matches!(&blocks[0], Block::Paragraph(s) if s[0].text == "Plan" && s[0].emphasis.bold)
        );
        assert!(
            matches!(&blocks[1], Block::Item { indent: 1, number: Some(3), spans } if spans[0].text == "@Ann")
        );
    }

    #[test]
    fn escape_sequences_are_removed_everywhere() {
        let message = Message {
            blocks: vec![
                json!({ "type": "header", "text": { "type": "plain_text", "text": "a\u{1b}[2Jb" } }),
            ],
            attachments: vec![json!({ "title": "t\u{9b}", "title_link": "https://x/\u{7}" })],
            ..Message::default()
        };
        let shown = format!("{:?}", PARSER.message(&message));
        assert!(
            !shown.contains("\\u{1b}") && !shown.contains("\\u{9b}") && !shown.contains("\\u{7}")
        );
    }
}
