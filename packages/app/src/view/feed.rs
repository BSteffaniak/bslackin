//! Messages and the composer.

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bslackin_theme::{Tone, color};

use super::{button, click, panel_bg, put_on, text_box};
use crate::feed::Feed;
use crate::images::{Slot, occlude};
use crate::keymap::Action;
use crate::lines::{GUTTER, Paper};
use crate::panes::PaneId;
use crate::state::{App, Click, Focus};
use crate::ui;

/// The open conversation.
pub fn conversation(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    match &app.feed {
        Some(feed) => render(app, cx, area, feed, PaneId::Messages),
        None => welcome(app, cx, area),
    }
}

/// The open thread.
pub fn thread(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    if let Some(thread) = &app.thread {
        render(app, cx, area, thread, PaneId::Thread);
    }
}

fn welcome(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    let rows = [
        (Action::Switcher, "Jump to a channel or person"),
        (Action::NextUnread, "Catch up on what is unread"),
        (Action::Search, "Search messages"),
        (Action::ToggleAssistant, "Ask the assistant"),
        (Action::Help, "Every key"),
    ];
    let height = u16::try_from(rows.len()).unwrap_or(0) + 3;
    let place = ui::center(area, 40, height);
    let mut title = theme.gradient_text("bslackin", theme.title());
    title
        .spans
        .push(Span::styled("  Slack, in your terminal", theme.muted()));
    put_on(cx, place.x, place.y, place.width, &title, back);
    for (y, (action, what)) in (place.y + 2..place.bottom()).zip(rows) {
        let key = app.keymap.key(action).unwrap_or_default();
        let line = Line::from_spans(vec![
            Span::styled(format!(" {key} "), theme.key()),
            Span::styled(format!("  {what}"), theme.text()),
        ]);
        put_on(cx, place.x, y, place.width, &line, back);
        let row = Rect::new(place.x, y, place.width, 1);
        button(app, cx, row, Click::Run(action));
    }
}

fn render(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, feed: &Feed, pane: PaneId) {
    let typing = match pane {
        PaneId::Thread => Focus::ThreadComposer,
        _ => Focus::Composer,
    };
    let rows = feed.composer.field.rows(area.width.saturating_sub(4));
    let height = (rows + 2).min(area.height / 2).max(3);
    let body = Rect::new(area.x, area.y, area.width, area.height - height);
    messages(app, cx, body, feed, pane);
    let below = Rect::new(area.x, body.bottom(), area.width, height);
    composer(app, cx, below, feed, typing);
    if app.focus == typing {
        completions(app, cx, below, feed);
    }
}

#[allow(clippy::too_many_lines)] // one pass over the rows, top to bottom
fn messages(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, feed: &Feed, pane: PaneId) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    if let Some(error) = &feed.error {
        super::message(app, cx, area, "Cannot load messages", error);
        return;
    }
    if feed.messages.is_empty() && feed.sending.is_empty() {
        if feed.loading {
            let text = format!("  {} Loading…", ui::spinner(app.tick));
            let y = area.bottom().saturating_sub(1);
            ui::put_str(cx, area.x, y, area.width, &text, theme.muted().bg(back));
        } else {
            super::message(app, cx, area, &feed.label, "No messages yet. Say hello!");
        }
        return;
    }
    let width = usize::from(area.width.saturating_sub(GUTTER + 1));
    let in_thread = pane == PaneId::Thread;
    let layout = feed.layout(width, app.version, || {
        let paper = Paper {
            theme,
            images: &app.images,
            width,
        };
        let mut layout = paper.feed(&feed.messages, feed.divider.as_deref(), in_thread);
        layout.pending(theme, &feed.sending, width);
        layout
    });
    let total = layout.rows.len();
    let height = usize::from(area.height);
    let most = total.saturating_sub(height);
    let mut scroll = feed.scroll.get();
    if feed.hold.take() {
        scroll += total.saturating_sub(feed.extent.get().1);
    }
    scroll = scroll.min(most);
    let selected = feed
        .selected
        .as_ref()
        .and_then(|ts| feed.messages.iter().position(|m| m.ts == *ts));
    if let Some(range) = selected.and_then(|at| layout.messages.get(at))
        && feed.reveal.take()
    {
        // Show all of it; when it is taller than the view, its start.
        let bottom = total - scroll;
        if range.end > bottom {
            scroll = total - range.end;
        }
        if range.start < (total - scroll).saturating_sub(height) {
            scroll = (total - range.start).saturating_sub(height);
        }
        scroll = scroll.min(most);
    }
    feed.scroll.set(scroll);
    feed.extent.set((height.min(total), total));

    let end = total - scroll;
    let start = end.saturating_sub(height);
    let first = area.bottom() - u16::try_from(end - start).unwrap_or(0);
    let y_of = |row: usize| {
        i32::from(first) + i32::try_from(row).unwrap_or(0) - i32::try_from(start).unwrap_or(0)
    };
    let browsing = app.focus.pane() == pane;
    for (index, range) in layout.messages.iter().enumerate() {
        if range.end <= start || range.start >= end {
            continue;
        }
        let message = &feed.messages[index];
        let top = range.start.max(start);
        let bottom = range.end.min(end);
        let y = u16::try_from(y_of(top)).unwrap_or(0);
        let rect = Rect::new(
            area.x,
            y,
            area.width,
            u16::try_from(bottom - top).unwrap_or(0),
        );
        click(app, rect, Click::Message(pane, message.ts.clone()));
        if selected == Some(index) && browsing {
            ui::fill(cx, rect, Style::new().bg(color(theme.raised)));
            for y in rect.y..rect.bottom() {
                let style = theme.accent().bg(color(theme.raised));
                ui::put_str(cx, rect.x, y, 1, "▎", style);
            }
        }
    }
    let message_of = |row: usize| {
        layout
            .messages
            .iter()
            .position(|range| range.contains(&row))
    };
    for (row, shown) in layout.rows.iter().enumerate().take(end).skip(start) {
        let y = u16::try_from(y_of(row)).unwrap_or(0);
        let owner = message_of(row);
        let back = if browsing && owner.is_some() && owner == selected {
            color(theme.raised)
        } else {
            back
        };
        if let Some(gutter) = &shown.gutter {
            let line = Line::from_spans(vec![gutter.clone()]);
            put_on(cx, area.x + 1, y, GUTTER - 2, &line, back);
        }
        let x = if shown.wide {
            area.x + 1
        } else {
            area.x + GUTTER
        };
        put_on(cx, x, y, area.right().saturating_sub(x), &shown.line, back);
        if let Some(message) = owner.map(|at| &feed.messages[at]) {
            for (range, hit) in &shown.hits {
                let rect = Rect::new(x + range.start, y, range.end - range.start, 1);
                button(
                    app,
                    cx,
                    rect,
                    Click::Hit(pane, message.ts.clone(), hit.clone()),
                );
            }
        }
    }
    // A picture may have started above the view.
    for (row, shown) in layout.rows.iter().enumerate().take(end) {
        if let Some((url, width, height)) = &shown.picture
            && row + usize::from(*height) > start
        {
            let slot = Slot {
                x: area.x + GUTTER,
                y: y_of(row),
                width: *width,
                height: *height,
            };
            app.images.paint(cx, url, slot, area, back);
        }
    }
    scrollbar(app, cx, area, (start, end, total));
    let note = if feed.loading_older {
        Some(format!(
            " {} Loading older messages ",
            ui::spinner(app.tick)
        ))
    } else if feed.detached {
        let key = app.keymap.key(Action::Bottom).unwrap_or_default();
        Some(format!(" Older messages · {key} goes to the newest "))
    } else {
        None
    };
    if let Some(note) = note {
        let width = ui::width_of(&note).min(area.width);
        let x = area.x + (area.width - width) / 2;
        let place = Rect::new(x, area.y, width, 1);
        occlude(cx, place);
        ui::put_str(cx, x, area.y, width, &note, theme.badge(Tone::Info));
    } else if scroll > 0 {
        let note = " ↓ newest ";
        let width = ui::width_of(note);
        let place = Rect::new(
            area.right().saturating_sub(width + 2),
            area.bottom() - 1,
            width,
            1,
        );
        occlude(cx, place);
        ui::put_str(cx, place.x, place.y, width, note, theme.key());
        button(app, cx, place, Click::Run(Action::Bottom));
    }
}

fn scrollbar(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, span: (usize, usize, usize)) {
    let (start, end, total) = span;
    let height = usize::from(area.height);
    if total <= height || height == 0 {
        return;
    }
    let from = start * height / total;
    let to = (end * height).div_ceil(total).max(from + 1);
    for row in from..to.min(height) {
        let y = area.y + u16::try_from(row).unwrap_or(0);
        let style = app.theme.border().bg(panel_bg(&app.theme));
        ui::put_str(cx, area.right() - 1, y, 1, "▐", style);
    }
}

fn composer(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, feed: &Feed, focus: Focus) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    let focused = app.focus == focus && app.modal.is_none();
    let title = feed.composer.editing.as_ref().map(|_| {
        Line::from_spans(vec![Span::styled(
            "Editing",
            theme
                .tone_text(Tone::Warning)
                .bg(back)
                .add_modifier(Modifier::BOLD),
        )])
    });
    ui::panel(cx, area, theme, title.as_ref(), focused, back);
    click(app, area, Click::Focus(focus));
    let inner = ui::inset(area, 2, 1);
    let placeholder = if feed.key.root.is_some() {
        "Reply…".to_owned()
    } else {
        format!("Message {}", feed.label)
    };
    let id = if focus == Focus::ThreadComposer {
        "bslackin.reply"
    } else {
        "bslackin.composer"
    };
    let field = &feed.composer.field;
    text_box(app, cx, inner, field, id, &placeholder, focused, back);
}

/// Suggestions, above the composer.
fn completions(app: &App, cx: &mut PaintCx<'_, '_>, composer: Rect, feed: &Feed) {
    let Some(completion) = &feed.composer.completion else {
        return;
    };
    let theme = &app.theme;
    let count = u16::try_from(completion.items.len()).unwrap_or(0);
    let widest = completion
        .items
        .iter()
        .map(|i| ui::width_of(&i.label) + ui::width_of(&i.detail).min(34) + 5)
        .max()
        .unwrap_or(0);
    let area = Rect::new(
        composer.x + 1,
        composer.y.saturating_sub(count),
        widest.min(composer.width.saturating_sub(2)),
        count.min(composer.y),
    );
    occlude(cx, area);
    for (index, (y, item)) in (area.y..area.bottom()).zip(&completion.items).enumerate() {
        let chosen = index == completion.selected;
        let back = if chosen {
            color(theme.selection)
        } else {
            color(theme.overlay)
        };
        let row = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, row, Style::new().bg(back));
        let label = theme.text().add_modifier(Modifier::BOLD);
        let line = Line::from_spans(vec![
            Span::styled(format!(" {}  ", item.label), label),
            Span::styled(ui::ellipsize(&item.detail, 34), theme.muted()),
        ]);
        put_on(cx, row.x, y, row.width, &line, back);
        button(app, cx, row, Click::Choose(index));
    }
}
