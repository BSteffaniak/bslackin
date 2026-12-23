//! Drawing. Views only read the app, and record what can be clicked.

mod assistant;
mod feed;
mod modals;
pub mod panes;
mod sidebar;

use bmux_tui::component::Component as _;
use bmux_tui::geometry::Rect;
use bmux_tui::hit::{HitRegion, HitRole};
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::text_input::TextInputComponent;
use bslackin_engine::LiveSource;
use bslackin_theme::{Theme, Tone, color};

use crate::field::{Field, POLICY};
use crate::keymap::Action;
use crate::state::{App, Click, Focus, Live};
use crate::{images, ui};

/// Draw everything.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>) {
    let full = cx.clip();
    app.regions.borrow_mut().clear();
    cx.declare_images();
    ui::fill(cx, full, Style::new().bg(color(app.theme.bg)));
    if full.width < 20 || full.height < 8 {
        let style = app.theme.muted().bg(color(app.theme.bg));
        ui::put_str(cx, full.x, full.y, full.width, "Too small", style);
        return;
    }
    top_bar(app, cx, ui::row(full, 0));
    let body = Rect::new(full.x, full.y + 1, full.width, full.height - 2);
    panes::render(app, cx, body);
    hints(app, cx, ui::row(full, full.height - 1));
    if app.modal.is_some() {
        modals::render(app, cx, body);
    }
    toasts(app, cx, full);
}

/// Record what a click on `rect` does.
pub fn click(app: &App, rect: Rect, click: Click) {
    if rect.width > 0 && rect.height > 0 {
        app.regions.borrow_mut().push((rect, click));
    }
}

/// Like [`click`], with a hand pointer where the terminal can show one.
pub fn button(app: &App, cx: &mut PaintCx<'_, '_>, rect: Rect, does: Click) {
    if rect.width > 0 && rect.height > 0 {
        let id = format!("bslackin.{}.{}", rect.x, rect.y);
        cx.push_hit(HitRegion::new(id, rect).role(HitRole::Action));
        click(app, rect, does);
    }
}

/// The background of panes.
pub const fn panel_bg(theme: &Theme) -> Color {
    color(theme.surface)
}

/// Draw a line on `back` wherever it has no background of its own.
pub fn put_on(cx: &mut PaintCx<'_, '_>, x: u16, y: u16, width: u16, line: &Line, back: Color) {
    let spans = line
        .spans
        .iter()
        .map(|span| {
            let style = if span.style.bg.is_none() {
                span.style.bg(back)
            } else {
                span.style
            };
            Span::styled(span.content.clone(), style)
        })
        .collect::<Vec<_>>();
    ui::put(cx, x, y, width, &Line::from_spans(spans));
}

/// Draw a text box in `area`.
#[allow(clippy::too_many_arguments)] // what differs between the text boxes
pub fn text_box(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    field: &Field,
    id: &'static str,
    placeholder: &str,
    focused: bool,
    back: Color,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &app.theme;
    let component = TextInputComponent::new(id, &field.state, &POLICY)
        .style(theme.text().bg(back))
        .selection_style(theme.selected())
        .placeholder(placeholder, theme.muted().bg(back))
        .focused(focused);
    // The revision tells the painter what changed since the last frame.
    let _ = component.revision();
    cx.paint_component(&component, area);
    click(app, area, Click::Field);
}

fn top_bar(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    let back = color(theme.bg);
    let mut left = vec![Span::raw(" ")];
    left.extend(theme.gradient_text("bslackin", theme.title()).spans);
    if let Some(me) = &app.me {
        left.push(Span::styled("  ", theme.muted()));
        left.push(Span::styled(
            me.team.clone(),
            theme.text().add_modifier(Modifier::BOLD),
        ));
        left.push(Span::styled(format!("  @{}", me.user), theme.muted()));
    }
    put_on(
        cx,
        area.x,
        area.y,
        area.width,
        &Line::from_spans(left),
        back,
    );
    let (dot, label, tone) = match &app.live {
        Live::Connecting => ("○", "connecting", Tone::Muted),
        Live::On(LiveSource::Socket) => ("●", "live", Tone::Success),
        Live::On(LiveSource::Polling) | Live::Polling => ("●", "every 5s", Tone::Info),
        Live::Lost => ("○", "reconnecting", Tone::Warning),
    };
    let unread = app
        .channels
        .iter()
        .filter(|c| app.unread(&c.id) > 0 && app.open_channel() != Some(&c.id))
        .count();
    let mut right = Vec::new();
    if unread > 0 {
        right.push(ui::badge(
            &format!("{unread} unread"),
            theme.badge(Tone::Accent),
        ));
        right.push(Span::raw("  "));
    }
    right.push(Span::styled(dot, theme.tone_text(tone)));
    right.push(Span::styled(format!(" {label} "), theme.muted()));
    let right = Line::from_spans(right);
    let width = ui::line_width(&right);
    if width + 24 < area.width {
        let x = area.right() - width;
        put_on(cx, x, area.y, width, &right, back);
        if unread > 0 {
            let badge = Rect::new(x, area.y, width, 1);
            button(app, cx, badge, Click::Run(Action::NextUnread));
        }
    }
}

fn hints(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = &app.theme;
    let back = color(theme.bg);
    if app.keymap.is_pending() {
        let next = app.keymap.continuations(&app.scopes());
        let next: Vec<(&str, &str)> = next.iter().map(|(k, a)| (k.as_str(), a.hint())).collect();
        ui::key_hints(cx, area, &next, theme, back);
        return;
    }
    let actions: &[Action] = match (&app.modal, app.focus) {
        (Some(crate::modal::Modal::Confirm(_)), _) => &[Action::ConfirmYes, Action::ConfirmNo],
        (Some(crate::modal::Modal::Help(_)), _) => &[Action::PagerDown, Action::PagerClose],
        (Some(_), _) => &[Action::MenuAccept, Action::MenuClose],
        (None, Focus::Composer | Focus::ThreadComposer) => &[
            Action::LeaveInput,
            Action::NewLine,
            Action::Switcher,
            Action::ToggleAssistant,
            Action::NextUnread,
            Action::Palette,
        ],
        (None, Focus::Assistant) => &[
            Action::AssistantNew,
            Action::AssistantChats,
            Action::AssistantModel,
            Action::ToggleAssistant,
        ],
        (None, Focus::Sidebar) => &[
            Action::OpenConversation,
            Action::Switcher,
            Action::NextUnread,
            Action::Search,
            Action::Favorite,
            Action::ToggleAssistant,
            Action::Help,
            Action::Quit,
        ],
        (None, _) => &[
            Action::Compose,
            Action::OpenThread,
            Action::React,
            Action::Copy,
            Action::Switcher,
            Action::Search,
            Action::ToggleAssistant,
            Action::Help,
        ],
    };
    let keys: Vec<(String, Action)> = actions
        .iter()
        .filter_map(|a| Some((app.keymap.key(*a)?, *a)))
        .collect();
    let shown: Vec<(&str, &str)> = keys.iter().map(|(k, a)| (k.as_str(), a.hint())).collect();
    let rects = ui::key_hints(cx, area, &shown, theme, back);
    for (rect, (_, action)) in rects.into_iter().zip(&keys) {
        button(app, cx, rect, Click::Run(*action));
    }
}

fn toasts(app: &App, cx: &mut PaintCx<'_, '_>, full: Rect) {
    let theme = &app.theme;
    let mut y = full.bottom().saturating_sub(2);
    for toast in app.toasts.iter().rev() {
        let icon = match toast.tone {
            Tone::Success => "✓",
            Tone::Error => "✗",
            Tone::Warning => "!",
            _ => "•",
        };
        let room = usize::from(full.width.saturating_sub(8)).min(72);
        let lines = ui::wrap(&toast.text, room);
        let lines = &lines[..lines.len().min(3)];
        let height = u16::try_from(lines.len()).unwrap_or(1);
        if y < full.y + height + 2 {
            break;
        }
        let width = lines.iter().map(|l| ui::width_of(l)).max().unwrap_or(0) + 4;
        let area = Rect::new(full.right() - width - 1, y - height, width, height);
        images::occlude(cx, area);
        let back = color(theme.overlay);
        ui::fill(cx, area, Style::new().bg(back));
        for (index, line) in (0u16..).zip(lines) {
            let lead = if index == 0 { icon } else { " " };
            let line = Line::from_spans(vec![
                Span::styled(format!(" {lead} "), theme.tone_text(toast.tone)),
                Span::styled(line.clone(), theme.text()),
            ]);
            put_on(cx, area.x, area.y + index, width, &line, back);
        }
        y -= height + 1;
    }
}

/// Centered lines, for empty states.
pub fn message(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, title: &str, text: &str) {
    let theme = &app.theme;
    let back = panel_bg(theme);
    let width = usize::from(area.width.saturating_sub(4)).clamp(1, 60);
    let lines = ui::wrap(text, width);
    let height = u16::try_from(lines.len()).unwrap_or(1) + 2;
    let mut y = area.y + area.height.saturating_sub(height) / 2;
    let strong = theme.text().add_modifier(Modifier::BOLD);
    let mut center = |text: &str, style: Style| {
        if y < area.bottom() {
            let w = ui::width_of(text).min(area.width);
            let x = area.x + (area.width - w) / 2;
            ui::put_str(cx, x, y, w, text, style.bg(back));
        }
        y += 1;
    };
    center(title, strong);
    center("", strong);
    for line in &lines {
        center(line, theme.muted());
    }
}
