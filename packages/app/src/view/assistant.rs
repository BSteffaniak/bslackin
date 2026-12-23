//! The assistant panel.

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bslackin_assistant_models::{Transcript, TranscriptItem};
use bslackin_theme::{Theme, Tone};

use super::{button, click, panel_bg, put_on, text_box};
use crate::assistant::Status;
use crate::keymap::Action;
use crate::state::{App, Click, Focus};
use crate::ui;

const IDEAS: [&str; 4] = [
    "Summarize this thread",
    "What did I miss today?",
    "Draft a reply saying yes, and ask when",
    "Find where we decided on the release date",
];

pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    let panel = &app.assistant;
    let rows = panel.field.rows(area.width.saturating_sub(4));
    let height = (rows + 3).min(area.height / 2).max(4);
    let body = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height - height,
    );
    let lines = panel
        .transcript
        .as_ref()
        .map_or_default(|t| transcript(theme, t, usize::from(body.width)));
    if let Status::Unavailable(why) = &panel.status {
        super::message(app, cx, body, "No assistant", why);
    } else if lines.is_empty() {
        let mut y = body.y + 1;
        let intro = "Knows what is on your screen and can read the rest of Slack. It asks you \
                     before it changes anything.";
        for line in ui::wrap(intro, usize::from(body.width)) {
            ui::put_str(cx, body.x, y, body.width, &line, theme.muted().bg(back));
            y += 1;
        }
        y += 1;
        for idea in IDEAS {
            if y >= body.bottom() {
                break;
            }
            let line = Line::from_spans(vec![
                Span::styled("✦ ", theme.accent()),
                Span::styled(idea, theme.text()),
            ]);
            put_on(cx, body.x, y, body.width, &line, back);
            y += 1;
        }
    } else {
        let height = usize::from(body.height);
        let scroll = panel.scroll.min(lines.len().saturating_sub(height));
        let end = lines.len() - scroll;
        let start = end.saturating_sub(height);
        for (y, line) in (body.y..body.bottom()).zip(&lines[start..end]) {
            put_on(cx, body.x, y, body.width, line, back);
        }
    }
    composer(
        app,
        cx,
        Rect::new(area.x, body.bottom(), area.width, height),
    );
}

fn composer(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    let panel = &app.assistant;
    let focused = app.focus == Focus::Assistant && app.modal.is_none();
    let frame = Rect::new(area.x, area.y, area.width, area.height - 1);
    ui::panel(cx, frame, theme, None, focused, back);
    click(app, frame, Click::Focus(Focus::Assistant));
    text_box(
        app,
        cx,
        ui::inset(frame, 2, 1),
        &panel.field,
        "bslackin.ask",
        "Ask about what you see",
        focused,
        back,
    );
    let y = area.bottom() - 1;
    let key = |action| app.keymap.key(action).unwrap_or_default();
    let (status, tone) = if panel.permission().is_some() {
        ("Waiting for you: click an answer".to_owned(), Tone::Warning)
    } else if panel.busy() {
        let stop = key(Action::AssistantStop);
        (
            format!("{} Working… {stop} stops", ui::spinner(app.tick)),
            Tone::Accent,
        )
    } else {
        match &panel.status {
            Status::Connecting => (format!("{} Starting…", ui::spinner(app.tick)), Tone::Muted),
            _ => (String::new(), Tone::Muted),
        }
    };
    let style = theme.tone_text(tone).bg(back);
    ui::put_str(cx, area.x + 1, y, area.width - 1, &status, style);
    let model = app.store.file.model.as_ref().map(|id| {
        let known = panel.models.iter().find(|m| m.id() == *id);
        known.map_or_else(|| id.clone(), |m| m.label.clone())
    });
    let used = panel.transcript.as_ref().and_then(|t| t.model.clone());
    let model = model.or(used).unwrap_or_else(|| "default model".to_owned());
    let label = format!(" {} ", ui::ellipsize(&model, 24));
    let width = ui::width_of(&label);
    if ui::width_of(&status) + width + 3 < area.width {
        let x = area.right() - width - 1;
        ui::put_str(cx, x, y, width, &label, theme.key());
        let place = Rect::new(x, y, width, 1);
        button(app, cx, place, Click::Run(Action::AssistantModel));
    }
    if panel.permission().is_some() {
        let above = frame.y;
        let mut x = area.x + 2;
        for (approve, label) in [(true, " allow "), (false, " deny ")] {
            let width = ui::width_of(label);
            let tone = if approve { Tone::Success } else { Tone::Error };
            ui::put_str(cx, x, above, width, label, theme.badge(tone));
            button(
                app,
                cx,
                Rect::new(x, above, width, 1),
                Click::Permit(approve),
            );
            x += width + 1;
        }
    }
}

fn wrapped(out: &mut Vec<Line>, lead: Span, text: &str, style: Style, width: usize) {
    let hang = usize::from(ui::width_of(&lead.content));
    let mut lead = Some(lead);
    for line in ui::wrap(text.trim_end(), width.saturating_sub(hang).max(8)) {
        let first = lead.take().unwrap_or_else(|| Span::raw(" ".repeat(hang)));
        out.push(Line::from_spans(vec![first, Span::styled(line, style)]));
    }
}

/// Whether a failure was not reported yet; remembers it.
fn is_news<'a>(failures: &mut Vec<&'a str>, text: &'a str) -> bool {
    let text = text.trim();
    let known = failures
        .iter()
        .any(|known| known.contains(text) || text.contains(known));
    if !known {
        failures.push(text);
    }
    !known
}

fn transcript(theme: &Theme, transcript: &Transcript, width: usize) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let gap = |out: &mut Vec<Line>| {
        if !out.is_empty() {
            out.push(Line::from_spans(Vec::new()));
        }
    };
    let mut in_tools = false;
    // Bcode reports one failure up to three times, in different words.
    let mut failures: Vec<&str> = Vec::new();
    for item in &transcript.items {
        match item {
            TranscriptItem::User { .. } => failures.clear(),
            TranscriptItem::Notice { text, error: true } if !is_news(&mut failures, text) => {
                continue;
            }
            _ => {}
        }
        let tool = matches!(item, TranscriptItem::Tool { .. });
        if !(tool && in_tools) {
            gap(&mut out);
        }
        in_tools = tool;
        match item {
            TranscriptItem::User { text } => {
                let style = theme.text().add_modifier(Modifier::BOLD);
                wrapped(
                    &mut out,
                    Span::styled("› ", theme.accent()),
                    text,
                    style,
                    width,
                );
            }
            TranscriptItem::Assistant { text, streaming } => {
                markdown(&mut out, theme, text, width, *streaming);
            }
            TranscriptItem::Reasoning { .. } => {
                let style = theme.muted().add_modifier(Modifier::ITALIC);
                out.push(Line::from_spans(vec![Span::styled(
                    "thought about it",
                    style,
                )]));
            }
            TranscriptItem::Tool {
                name,
                status,
                summary,
                result,
            } => {
                let (glyph, tone) = match status.as_str() {
                    "done" => ("✓", Tone::Success),
                    "error" => ("✗", Tone::Error),
                    "denied" => ("⊘", Tone::Warning),
                    "waiting" => ("?", Tone::Warning),
                    _ => ("●", Tone::Info),
                };
                let name = name.trim_start_matches("bslackin.").replace('_', " ");
                let room = width.saturating_sub(name.len() + 4);
                out.push(Line::from_spans(vec![
                    Span::styled(format!("{glyph} "), theme.tone_text(tone)),
                    Span::styled(name, theme.text()),
                    Span::styled(format!("  {}", ui::ellipsize(summary, room)), theme.muted()),
                ]));
                if matches!(status.as_str(), "error" | "denied")
                    && let Some(why) = result.as_ref().and_then(|r| r.lines().next())
                {
                    wrapped(&mut out, Span::raw("  "), why, theme.muted(), width);
                }
            }
            TranscriptItem::Permission { tool, summary, .. } => {
                let text = format!("{tool} wants to run: {summary}");
                let lead = Span::styled("? ", theme.tone_text(Tone::Warning));
                wrapped(&mut out, lead, &text, theme.text(), width);
            }
            TranscriptItem::Notice { text, error } => {
                let tone = if *error { Tone::Error } else { Tone::Muted };
                wrapped(&mut out, Span::raw(""), text, theme.tone_text(tone), width);
            }
        }
    }
    if let Some(error) = &transcript.error
        && is_news(&mut failures, error)
    {
        gap(&mut out);
        wrapped(
            &mut out,
            Span::raw(""),
            error,
            theme.tone_text(Tone::Error),
            width,
        );
    }
    out
}

#[cfg(feature = "assistant")]
fn markdown(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize, streaming: bool) {
    use bmux_markdown::{MarkdownRenderOptions, MarkdownTheme};
    let bold = |style: Style| style.add_modifier(Modifier::BOLD);
    let colors = MarkdownTheme {
        text: theme.text(),
        heading: bold(theme.accent()),
        link: theme
            .tone_text(Tone::Info)
            .add_modifier(Modifier::UNDERLINE),
        strong: bold(theme.text()),
        emphasis: theme.text().add_modifier(Modifier::ITALIC),
        inline_code: theme.tone_text(Tone::Special),
        code_block_text: theme.text(),
        code_block_border: theme.border(),
        blockquote_bar: theme.muted(),
        list_marker: theme.accent(),
        table_border: theme.border(),
        horizontal_rule: theme.border(),
        ..MarkdownTheme::default()
    };
    let mut options = MarkdownRenderOptions::new(u16::try_from(width).unwrap_or(u16::MAX))
        .with_theme(colors)
        .with_syntax_palette(crate::lines::syntax(theme));
    options.streaming = streaming;
    out.extend(bmux_markdown::render_markdown_lines(text, options));
}

/// Without the assistant built in there is nothing to render.
#[cfg(not(feature = "assistant"))]
fn markdown(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize, _streaming: bool) {
    wrapped(out, Span::raw(""), text, theme.text(), width);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_shown_once() {
        let notice = |text: &str| TranscriptItem::Notice {
            text: text.to_owned(),
            error: true,
        };
        let failed = Transcript {
            items: vec![notice("no credit"), notice("Model turn failed: no credit")],
            error: Some("no credit".to_owned()),
            ..Transcript::default()
        };
        assert_eq!(transcript(&Theme::default(), &failed, 40).len(), 1);
    }
}
