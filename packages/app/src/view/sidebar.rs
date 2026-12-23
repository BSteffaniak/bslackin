//! The sidebar.

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bslackin_theme::{Tone, color};

use super::{button, panel_bg, put_on};
use crate::state::{App, Click, Focus, SidebarRow};
use crate::ui;

pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    if app.channels.is_empty() {
        if let Some(why) = &app.trouble {
            super::message(app, cx, area, "Cannot reach Slack", why);
        } else {
            let text = format!(" {} Loading…", ui::spinner(app.tick));
            let style = theme.muted().bg(panel_bg(theme));
            ui::put_str(cx, area.x, area.y, area.width, &text, style);
        }
        return;
    }
    let rows = app.sidebar();
    // A blank row above each heading but the first.
    let mut shown: Vec<Option<&SidebarRow>> = Vec::new();
    for row in &rows {
        if matches!(row, SidebarRow::Heading(_)) && !shown.is_empty() {
            shown.push(None);
        }
        shown.push(Some(row));
    }
    let height = usize::from(area.height);
    let mut top = app.sidebar_top.get();
    if app.sidebar_reveal.take()
        && let Some(at) = shown.iter().position(|row| {
            matches!(row, Some(SidebarRow::Conversation(id)) if Some(id) == app.cursor.as_ref())
        })
    {
        // Keep the section's heading in view with its first row.
        let first = if at <= 1 { 0 } else { at };
        top = top.min(first).max((at + 1).saturating_sub(height));
    }
    top = top.min(shown.len().saturating_sub(height));
    app.sidebar_top.set(top);
    for (y, row) in (area.y..area.bottom()).zip(&shown[top..]) {
        let place = Rect::new(area.x, y, area.width, 1);
        match row {
            None => {}
            Some(SidebarRow::Heading(name)) => {
                let style = theme
                    .muted()
                    .bg(panel_bg(theme))
                    .add_modifier(Modifier::BOLD);
                ui::put_str(cx, area.x + 1, y, area.width - 1, name, style);
            }
            Some(SidebarRow::Conversation(id)) => conversation(app, cx, place, id),
        }
    }
}

fn conversation(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, id: &str) {
    let theme = &app.theme;
    let Some(channel) = app.channel(id) else {
        return;
    };
    let open = app.open_channel() == Some(id);
    let cursor = app.focus == Focus::Sidebar && app.cursor.as_deref() == Some(id);
    let back = if cursor {
        color(theme.selection)
    } else if open {
        color(theme.raised)
    } else {
        panel_bg(theme)
    };
    ui::fill(cx, area, Style::new().bg(back));
    let state = app.reads.get(id).filter(|r| r.unread > 0 && !open);
    let (icon, tone) = match (channel.kind, channel.user.as_ref()) {
        ("im", Some(user)) => {
            if app.presence.get(user) == Some(&true) {
                ("●", Tone::Success)
            } else {
                ("○", Tone::Muted)
            }
        }
        ("mpim", _) => ("◉", Tone::Muted),
        ("private", _) => ("◆", Tone::Muted),
        _ => ("#", Tone::Muted),
    };
    let badge = state.map(|r| {
        let wanted = r.mentions > 0 || matches!(channel.kind, "im" | "mpim");
        let count = if r.more {
            format!(" {}+ ", r.unread)
        } else {
            format!(" {} ", r.unread)
        };
        let style = if wanted {
            theme.badge(Tone::Accent)
        } else {
            theme.text().bg(color(theme.raised))
        };
        Span::styled(count, style)
    });
    let badge_width = badge.as_ref().map_or(0, |b| ui::width_of(&b.content) + 1);
    let style = if state.is_some() || cursor {
        theme.text().add_modifier(Modifier::BOLD)
    } else if open {
        theme.text()
    } else {
        theme.muted()
    };
    let name = channel.name.trim_start_matches(['#', '@']);
    let room = usize::from(area.width.saturating_sub(4 + badge_width));
    let bar = if open { "▎" } else { " " };
    let line = Line::from_spans(vec![
        Span::styled(bar, theme.accent()),
        Span::styled(format!("{icon} "), theme.tone_text(tone)),
        Span::styled(ui::ellipsize(name, room), style),
    ]);
    put_on(cx, area.x, area.y, area.width, &line, back);
    if let Some(badge) = badge {
        let x = area.right() - badge_width;
        put_on(
            cx,
            x,
            area.y,
            badge_width - 1,
            &Line::from_spans(vec![badge]),
            back,
        );
    }
    button(app, cx, area, Click::Conversation(id.to_owned()));
}
