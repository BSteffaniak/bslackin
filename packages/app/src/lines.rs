//! Messages as styled rows.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::OnceLock;

use bmux_syntax_render::{SyntaxColor, SyntaxHighlighter, SyntaxPalette};
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui::text_width::display_width;
use bslackin_engine::MessageView;
use bslackin_engine::markup::{Block, Emphasis, Span as Mark, SpanKind};
use bslackin_theme::{Rgb, Theme, Tone, color};
use chrono::{DateTime, Datelike as _, Local, TimeZone as _};

use crate::images::Images;
use crate::ui;

/// Columns left of a message's text: the selection bar and the avatar.
pub const GUTTER: u16 = 6;
/// Messages by one person this close together share a heading.
const GROUP_SECONDS: i64 = 5 * 60;

/// Something in a message to click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// Open a link.
    Link(String),
    /// Go to a conversation, by ID.
    Channel(String),
    /// Open the thread.
    Thread,
    /// Toggle a reaction.
    Reaction(String),
}

/// One row.
#[derive(Debug, Clone, Default)]
pub struct Row {
    /// What it shows, after the gutter.
    pub line: Line,
    /// Avatar or time shown in the gutter.
    pub gutter: Option<Span>,
    /// What can be clicked, as columns after the gutter.
    pub hits: Vec<(Range<u16>, Hit)>,
    /// The first row of a picture: its URL and size.
    pub picture: Option<(String, u16, u16)>,
    /// It spans the pane (dividers).
    pub wide: bool,
}

/// A feed's rows.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// Top to bottom.
    pub rows: Vec<Row>,
    /// Each message's rows.
    pub messages: Vec<Range<usize>>,
}

impl Layout {
    /// Add messages still being sent.
    pub fn pending(&mut self, theme: &Theme, texts: &[String], width: usize) {
        for text in texts {
            let mut flow = Flow::default();
            flow.push(text, theme.muted().add_modifier(Modifier::ITALIC), None);
            self.rows.push(Row::default());
            let mut rows = flow.rows(width);
            rows[0].gutter = Some(Span::styled("  ⋯ ", theme.muted()));
            self.rows.append(&mut rows);
        }
    }
}

/// What rows are made with.
pub struct Paper<'a> {
    /// Colors.
    pub theme: &'a Theme,
    /// Pictures fetched so far.
    pub images: &'a Images,
    /// Columns for text.
    pub width: usize,
}

/// A Slack timestamp in local time.
#[must_use]
pub fn local(ts: &str) -> Option<DateTime<Local>> {
    let seconds = ts.split('.').next()?.parse().ok()?;
    Local.timestamp_opt(seconds, 0).single()
}

/// `Today`, `Yesterday`, `Tuesday, March 4`.
#[must_use]
pub fn day(time: &DateTime<Local>, now: &DateTime<Local>) -> String {
    let days = now
        .date_naive()
        .signed_duration_since(time.date_naive())
        .num_days();
    match days {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ if time.year() == now.year() => time.format("%A, %B %-d").to_string(),
        _ => time.format("%A, %B %-d, %Y").to_string(),
    }
}

/// An emoji by its Slack name; the workspace's own keep their name.
#[must_use]
pub fn emoji(name: &str) -> String {
    let mut parts = name.split("::");
    let base = parts.next().unwrap_or(name);
    let Some(found) = emojis::get_by_shortcode(alias(base)).or_else(|| by_description(base)) else {
        return format!(":{name}:");
    };
    let tone = parts.next().and_then(|tone| {
        Some(match tone.strip_prefix("skin-tone-")? {
            "2" => emojis::SkinTone::Light,
            "3" => emojis::SkinTone::MediumLight,
            "4" => emojis::SkinTone::Medium,
            "5" => emojis::SkinTone::MediumDark,
            "6" => emojis::SkinTone::Dark,
            _ => return None,
        })
    });
    tone.and_then(|tone| found.with_skin_tone(tone))
        .unwrap_or(found)
        .as_str()
        .to_owned()
}

/// Slack names many emoji by Unicode's description: `thinking_face`.
fn by_description(name: &str) -> Option<&'static emojis::Emoji> {
    static NAMES: OnceLock<BTreeMap<String, &'static emojis::Emoji>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        emojis::iter()
            .map(|e| (e.name().to_lowercase().replace([' ', '-'], "_"), e))
            .collect()
    });
    names.get(name).copied()
}

/// Slack's names that differ from the common ones.
fn alias(name: &str) -> &str {
    match name {
        "simple_smile" => "slightly_smiling_face",
        "thumbsup_all" => "+1",
        "large_green_circle" => "green_circle",
        "large_red_square" => "red_square",
        "white_tick" => "white_check_mark",
        other => other,
    }
}

/// Up to two initials.
#[must_use]
pub fn initials(name: &str) -> String {
    let mut words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .filter(|c| display_width(c.encode_utf8(&mut [0; 4])) == 1);
    let first = words.next().unwrap_or('·');
    let last = words.next_back();
    first
        .to_uppercase()
        .chain(last.into_iter().flat_map(char::to_uppercase))
        .take(2)
        .collect()
}

struct Unit {
    text: String,
    width: usize,
    style: Style,
    hit: Option<usize>,
}

/// Styled text to wrap.
#[derive(Default)]
struct Flow {
    units: Vec<Unit>,
    hits: Vec<Hit>,
}

impl Flow {
    fn push(&mut self, text: &str, style: Style, hit: Option<Hit>) {
        let hit = hit.map(|hit| {
            self.hits.push(hit);
            self.hits.len() - 1
        });
        for c in text.chars() {
            let c = if c == '\t' { ' ' } else { c };
            let width = display_width(c.encode_utf8(&mut [0; 4]));
            match self.units.last_mut() {
                // Marks and joined emoji stay with what they belong to.
                Some(last) if c != '\n' && (width == 0 || last.text.ends_with('\u{200d}')) => {
                    last.text.push(c);
                    last.width = display_width(&last.text);
                }
                _ => self.units.push(Unit {
                    text: c.to_string(),
                    width,
                    style,
                    hit,
                }),
            }
        }
    }

    /// Something that is never split.
    fn whole(&mut self, text: String, style: Style, hit: Option<Hit>) {
        let hit = hit.map(|hit| {
            self.hits.push(hit);
            self.hits.len() - 1
        });
        let width = display_width(&text);
        self.units.push(Unit {
            text,
            width,
            style,
            hit,
        });
    }

    /// Break into rows, between words where possible.
    fn rows(&self, width: usize) -> Vec<Row> {
        let width = width.max(4);
        let mut out = Vec::new();
        let (mut start, mut used, mut space) = (0, 0, None);
        let mut at = 0;
        while at < self.units.len() {
            let unit = &self.units[at];
            if unit.text == "\n" {
                out.push(self.row(start..at));
                (start, used, space) = (at + 1, 0, None);
            } else if used + unit.width > width && at > start {
                let end = if unit.text == " " {
                    at
                } else {
                    space.unwrap_or(at)
                };
                out.push(self.row(start..end));
                start = end;
                while self.units.get(start).is_some_and(|u| u.text == " ") {
                    start += 1;
                }
                (at, used, space) = (start, 0, None);
                continue;
            } else {
                if unit.text == " " {
                    space = Some(at);
                }
                used += unit.width;
            }
            at += 1;
        }
        if start < self.units.len() || out.is_empty() {
            out.push(self.row(start..self.units.len()));
        }
        out
    }

    fn row(&self, range: Range<usize>) -> Row {
        let mut spans: Vec<Span> = Vec::new();
        let mut hits: Vec<(Range<u16>, usize)> = Vec::new();
        let mut run = (String::new(), Style::new());
        let mut x = 0;
        for unit in &self.units[range] {
            if unit.style != run.1 && !run.0.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run.0), run.1));
            }
            run.0.push_str(&unit.text);
            run.1 = unit.style;
            let end = x + u16::try_from(unit.width).unwrap_or(0);
            if let Some(hit) = unit.hit {
                match hits.last_mut() {
                    Some((range, last)) if *last == hit && range.end == x => range.end = end,
                    _ => hits.push((x..end, hit)),
                }
            }
            x = end;
        }
        if !run.0.is_empty() {
            spans.push(Span::styled(run.0, run.1));
        }
        Row {
            line: Line::from_spans(spans),
            hits: hits
                .into_iter()
                .map(|(range, hit)| (range, self.hits[hit].clone()))
                .collect(),
            ..Row::default()
        }
    }
}

impl Row {
    /// Put `prefix` before the row.
    fn indent(mut self, prefix: Span) -> Self {
        let by = ui::width_of(&prefix.content);
        for (range, _) in &mut self.hits {
            *range = range.start + by..range.end + by;
        }
        self.line.spans.insert(0, prefix);
        self
    }

    fn of(spans: Vec<Span>) -> Self {
        Self {
            line: Line::from_spans(spans),
            ..Self::default()
        }
    }
}

/// Code colors from the theme.
#[must_use]
pub fn syntax(theme: &Theme) -> SyntaxPalette {
    let ink = |rgb: Rgb| SyntaxColor::Rgb(rgb.r, rgb.g, rgb.b);
    SyntaxPalette {
        text: ink(theme.text),
        comment: ink(theme.muted),
        keyword: ink(theme.accent),
        function: ink(theme.accent2),
        variable: ink(theme.text),
        string: ink(theme.success),
        number: ink(theme.warning),
        type_name: ink(theme.special),
        operator: ink(theme.muted),
        punctuation: ink(theme.muted),
        heading: ink(theme.accent),
        link: ink(theme.info),
        raw: ink(theme.special),
        ..SyntaxPalette::default()
    }
}

/// Slack does not say what language code is in, so go by its looks.
fn language(code: &str) -> Option<&'static str> {
    let start = code.trim_start();
    let line = |test: &dyn Fn(&str) -> bool| code.lines().any(|l| test(l.trim_start()));
    let begins = |words: &'static [&'static str]| {
        move |l: &str| words.iter().any(|word| l.starts_with(word))
    };
    if start.starts_with("diff ") || start.starts_with("--- ") || start.starts_with("@@ ") {
        Some("diff")
    } else if serde_json::from_str::<serde_json::Value>(start).is_ok_and(|v| !v.is_number()) {
        Some("json")
    } else if start.starts_with("#!") || start.starts_with("$ ") {
        Some("bash")
    } else if line(&begins(&[
        "fn ",
        "pub fn ",
        "impl ",
        "let mut ",
        "use std::",
    ])) {
        Some("rust")
    } else if line(&begins(&["def ", "import ", "from "])) && !code.contains('{') {
        Some("python")
    } else if line(&begins(&["const ", "function ", "export ", "import "])) {
        Some("typescript")
    } else if line(&begins(&[
        "SELECT ", "select ", "INSERT ", "UPDATE ", "WITH ",
    ])) {
        Some("sql")
    } else {
        None
    }
}

impl Paper<'_> {
    fn marks(&self, flow: &mut Flow, spans: &[Mark], base: Style) {
        let theme = self.theme;
        for mark in spans {
            let mut style = emphasized(base, mark.emphasis);
            let hit = match &mark.kind {
                SpanKind::Text => {
                    if mark.emphasis.code {
                        style = style.fg(color(theme.accent2)).bg(color(theme.raised));
                    }
                    None
                }
                SpanKind::Mention { me: true } => {
                    style = style
                        .fg(color(theme.bg))
                        .bg(color(theme.warning))
                        .add_modifier(Modifier::BOLD);
                    None
                }
                SpanKind::Mention { me: false } => {
                    style = style.fg(color(theme.special)).add_modifier(Modifier::BOLD);
                    None
                }
                SpanKind::Channel(id) => {
                    style = style.fg(color(theme.info)).add_modifier(Modifier::BOLD);
                    Some(Hit::Channel(id.clone()))
                }
                SpanKind::Link(url) => {
                    style = style
                        .fg(color(theme.info))
                        .add_modifier(Modifier::UNDERLINE);
                    Some(Hit::Link(url.clone()))
                }
                SpanKind::Emoji => {
                    flow.whole(emoji(&mark.text), style, None);
                    continue;
                }
            };
            flow.push(&mark.text, style, hit);
        }
    }

    fn text(&self, spans: &[Mark], base: Style, width: usize) -> Vec<Row> {
        let mut flow = Flow::default();
        self.marks(&mut flow, spans, base);
        flow.rows(width)
    }

    fn code(&self, code: &str, width: usize) -> Vec<Row> {
        let theme = self.theme;
        let back = color(theme.raised);
        let lines: Vec<String> = code.lines().map(|l| l.replace('\t', "    ")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let highlighted = language(code).map(|language| {
            SyntaxHighlighter::with_palette(syntax(theme)).highlight_lines(language, &refs)
        });
        let inner = width.saturating_sub(3);
        let mut out = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let mut flow = Flow::default();
            let spans = highlighted.as_ref().and_then(|h| h.get(index));
            match spans {
                Some(spans) => {
                    for span in spans {
                        flow.push(&span.content, span.style.bg(back), None);
                    }
                }
                None => flow.push(line, theme.text().bg(back), None),
            }
            for mut row in flow.rows(inner) {
                let used = row.line.width();
                row.line.spans.push(Span::styled(
                    " ".repeat((inner + 1).saturating_sub(used)),
                    Style::new().bg(back),
                ));
                out.push(row.indent(Span::styled("▎ ", theme.border().bg(back))));
            }
        }
        out
    }

    fn blocks(&self, blocks: &[Block], width: usize, dim: bool, out: &mut Vec<Row>) {
        let theme = self.theme;
        let base = if dim { theme.muted() } else { theme.text() };
        for block in blocks {
            match block {
                Block::Paragraph(spans) => out.extend(self.text(spans, base, width)),
                Block::Heading(spans) => {
                    out.extend(self.text(spans, base.add_modifier(Modifier::BOLD), width));
                }
                Block::Context(spans) => out.extend(self.text(spans, theme.muted(), width)),
                Block::Quote(spans) => out.extend(
                    self.text(spans, theme.muted(), width.saturating_sub(2))
                        .into_iter()
                        .map(|row| row.indent(Span::styled("▎ ", theme.accent()))),
                ),
                Block::Code(code) => out.extend(self.code(code, width)),
                Block::Item {
                    indent,
                    number,
                    spans,
                } => {
                    let bullet = number.map_or_else(
                        || ["•", "◦", "▪"][indent % 3].to_owned(),
                        |number| format!("{number}."),
                    );
                    let lead = format!("{}{bullet} ", "  ".repeat((*indent).min(8)));
                    let hang = " ".repeat(display_width(&lead));
                    let rows = self.text(spans, base, width.saturating_sub(hang.len()));
                    out.extend(rows.into_iter().enumerate().map(|(i, row)| {
                        let lead = if i == 0 { lead.clone() } else { hang.clone() };
                        row.indent(Span::styled(lead, theme.accent()))
                    }));
                }
                Block::Divider => out.push(Row::of(vec![Span::styled(
                    "─".repeat(width),
                    theme.border(),
                )])),
                Block::Image { alt } => out.push(Row::of(vec![Span::styled(
                    ui::ellipsize(&format!("▣ {alt}"), width),
                    theme.muted(),
                )])),
                Block::Controls(labels) => {
                    let mut flow = Flow::default();
                    for label in labels {
                        flow.whole(
                            format!("‹{}›", ui::ellipsize(label, width.saturating_sub(2))),
                            theme.muted(),
                            None,
                        );
                        flow.push(" ", base, None);
                    }
                    out.extend(flow.rows(width));
                }
                Block::Attachment(inner) => {
                    let mut rows = Vec::new();
                    self.blocks(inner, width.saturating_sub(2), dim, &mut rows);
                    out.extend(
                        rows.into_iter()
                            .map(|row| row.indent(Span::styled("┃ ", theme.border()))),
                    );
                }
            }
        }
    }

    fn files(&self, message: &MessageView, out: &mut Vec<Row>) {
        let theme = self.theme;
        for file in &message.files {
            let picture = file.thumbnail.as_deref().and_then(|url| {
                let columns = u16::try_from(self.width).unwrap_or(u16::MAX);
                let (w, h) = self.images.get(url)?.cells(columns)?;
                Some((url, w, h))
            });
            let icon = if file.thumbnail.is_some() {
                "▣"
            } else {
                "▤"
            };
            let size = file
                .size
                .map_or_else(String::new, |bytes| format!("  {}", size(bytes)));
            let name = ui::ellipsize(&file.name, self.width.saturating_sub(size.len() + 2));
            out.push(Row::of(vec![
                Span::styled(format!("{icon} "), theme.accent()),
                Span::styled(name, theme.text()),
                Span::styled(size, theme.muted()),
            ]));
            if let Some((url, w, h)) = picture {
                let start = out.len();
                out.extend((0..h).map(|_| Row::default()));
                out[start].picture = Some((url.to_owned(), w, h));
            }
        }
    }

    fn reactions(&self, message: &MessageView, out: &mut Vec<Row>) {
        let theme = self.theme;
        if message.reactions.is_empty() {
            return;
        }
        let mut flow = Flow::default();
        for reaction in &message.reactions {
            let style = if reaction.mine {
                Style::new()
                    .fg(color(theme.text))
                    .bg(color(theme.selection))
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.muted().bg(color(theme.raised))
            };
            flow.whole(
                format!(" {} {} ", emoji(&reaction.name), reaction.count),
                style,
                Some(Hit::Reaction(reaction.name.clone())),
            );
            flow.push(" ", Style::new(), None);
        }
        out.extend(flow.rows(self.width));
    }

    /// Everything of a message below its heading.
    fn body(&self, message: &MessageView, in_thread: bool) -> Vec<Row> {
        let theme = self.theme;
        let mut out = Vec::new();
        // Joins, topic changes and the like are asides.
        let aside = matches!(
            message.subtype.as_deref(),
            Some(kind) if kind.starts_with("channel_") || kind.starts_with("group_")
        );
        self.blocks(&message.body, self.width, aside, &mut out);
        if message.edited
            && let Some(last) = out.last_mut()
        {
            if last.line.width() + 9 <= self.width {
                last.line
                    .spans
                    .push(Span::styled(" (edited)", theme.muted()));
            } else {
                out.push(Row::of(vec![Span::styled("(edited)", theme.muted())]));
            }
        }
        self.files(message, &mut out);
        self.reactions(message, &mut out);
        if let Some(count) = message.reply_count.filter(|_| !in_thread) {
            let text = if count == 1 {
                "╰ 1 reply".to_owned()
            } else {
                format!("╰ {count} replies")
            };
            let mut flow = Flow::default();
            flow.push(
                &text,
                theme.tone_text(Tone::Info).add_modifier(Modifier::BOLD),
                Some(Hit::Thread),
            );
            out.extend(flow.rows(self.width));
        } else if message.subtype.as_deref() == Some("thread_broadcast") && !in_thread {
            let mut flow = Flow::default();
            flow.push("╰ from a thread", theme.muted(), Some(Hit::Thread));
            out.extend(flow.rows(self.width));
        }
        if out.is_empty() {
            out.push(Row::of(vec![Span::styled(
                "(nothing to show)",
                theme.muted(),
            )]));
        }
        out
    }

    fn rule(&self, label: &str, style: Style) -> Row {
        let total = self.width + usize::from(GUTTER) - 1;
        let label = format!(" {label} ");
        let side = total.saturating_sub(display_width(&label)) / 2;
        let rest = total.saturating_sub(side + display_width(&label));
        Row {
            line: Line::from_spans(vec![
                Span::styled("─".repeat(side), self.theme.border()),
                Span::styled(label, style),
                Span::styled("─".repeat(rest), self.theme.border()),
            ]),
            wide: true,
            ..Row::default()
        }
    }

    /// Lay out a feed. `divider` is the last read message.
    #[must_use]
    pub fn feed(&self, messages: &[MessageView], divider: Option<&str>, in_thread: bool) -> Layout {
        let theme = self.theme;
        let now = Local::now();
        let mut out = Layout::default();
        let mut previous: Option<(&str, DateTime<Local>)> = None;
        let mut names: BTreeMap<&str, &str> = BTreeMap::new();
        let mut marked = divider.is_none();
        for (index, message) in messages.iter().enumerate() {
            let time = local(&message.ts).unwrap_or(now);
            let author = message.user.as_deref().unwrap_or(&message.user_name);
            // A bot can post under many names.
            let same_name = names.insert(author, &message.user_name) == Some(&message.user_name);
            let new_day = previous
                .as_ref()
                .is_none_or(|(_, last)| last.date_naive() != time.date_naive());
            if new_day && !(in_thread && index == 1) {
                out.rows.push(self.rule(
                    &day(&time, &now),
                    theme.muted().add_modifier(Modifier::BOLD),
                ));
            }
            let mut broken = new_day;
            if !marked && divider.is_some_and(|last| message.ts.as_str() > last) {
                marked = true;
                if index > 0 {
                    let style = theme.tone_text(Tone::Error).add_modifier(Modifier::BOLD);
                    out.rows.push(self.rule("New", style));
                    broken = true;
                }
            }
            let grouped = !broken
                && same_name
                && !(in_thread && index == 1)
                && previous.as_ref().is_some_and(|(last, at)| {
                    *last == author && (time - at).num_seconds() < GROUP_SECONDS
                });
            if !grouped && !broken && index > 0 {
                out.rows.push(Row::default());
            }
            let start = out.rows.len();
            if !grouped {
                let ink = theme.person(author);
                out.rows.push(Row {
                    gutter: Some(Span::styled(
                        format!("{:^4}", initials(&message.user_name)),
                        Style::new()
                            .fg(color(theme.bg))
                            .bg(ink)
                            .add_modifier(Modifier::BOLD),
                    )),
                    ..Row::of(vec![
                        Span::styled(
                            ui::ellipsize(&message.user_name, self.width.saturating_sub(8)),
                            Style::new().fg(ink).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(time.format("  %-H:%M").to_string(), theme.muted()),
                    ])
                });
            }
            out.rows.extend(self.body(message, in_thread));
            out.messages.push(start..out.rows.len());
            if in_thread && index == 0 {
                let count = messages.len() - 1;
                let label = match count {
                    0 => "No replies yet".to_owned(),
                    1 => "1 reply".to_owned(),
                    n => format!("{n} replies"),
                };
                out.rows.push(self.rule(&label, theme.muted()));
            }
            previous = Some((author, time));
        }
        out
    }
}

const fn emphasized(mut style: Style, emphasis: Emphasis) -> Style {
    if emphasis.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if emphasis.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if emphasis.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    style
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{}.{} MB", bytes / 1_000_000, bytes % 1_000_000 / 100_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[Row]) -> Vec<String> {
        let line = |row: &Row| row.line.spans.iter().map(|s| s.content.clone()).collect();
        rows.iter().map(line).collect()
    }

    #[test]
    fn text_wraps_between_words_and_keeps_links_whole() {
        let mut flow = Flow::default();
        flow.push("see the ", Style::new(), None);
        flow.push("long link", Style::new(), Some(Hit::Link("u".into())));
        let rows = flow.rows(12);
        assert_eq!(text(&rows), ["see the long", "link"]);
        assert_eq!(rows[0].hits, [(8..12, Hit::Link("u".into()))]);
        assert_eq!(rows[1].hits, [(0..4, Hit::Link("u".into()))]);
    }

    #[test]
    fn long_words_and_wide_characters_break() {
        let mut flow = Flow::default();
        flow.push("abcdefgh 日本語です", Style::new(), None);
        assert_eq!(text(&flow.rows(6)), ["abcdef", "gh", "日本語", "です"]);
    }

    #[test]
    fn emoji_have_slacks_names() {
        assert_eq!(emoji("+1"), "👍");
        assert_eq!(emoji("tada"), "🎉");
        assert_eq!(emoji("wave::skin-tone-4"), "👋🏽");
        assert_eq!(emoji("acme-party"), ":acme-party:");
    }

    #[test]
    fn initials_are_two_letters_at_most() {
        assert_eq!(initials("Ann van der Berg"), "AB");
        assert_eq!(initials("bob"), "B");
        assert_eq!(initials("日本"), "·");
    }
}
