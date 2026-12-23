//! The panes: borders and titles by BMUX's `PanelLayoutComponent`, then each
//! pane's content.

use bmux_tui::chrome::BorderSet;
use bmux_tui::composition::Column;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::pane::PaneStyles;
use bmux_tui_components::panel_layout::{
    PanelChrome, PanelContent, PanelKeymap, PanelLayoutComponent,
};
use bmux_tui_components::theme::ComponentChrome;
use bslackin_theme::{Theme, Tone, color};

use super::{assistant, feed, panel_bg, sidebar};
use crate::panes::{PaneFrame, PaneId};
use crate::state::{App, Focus};
use crate::ui;

/// Lay out and draw the panes.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect) {
    let frames = app.layout_panes(body);
    let titles = PaneId::ALL.map(|pane| (pane, title(app, pane))).to_vec();
    cx.paint_component(&component(app, titles), body);
    for frame in frames {
        if frame.shape.minimized() || frame.rect.width < 6 || frame.rect.height < 4 {
            continue;
        }
        draw(app, cx, frame);
    }
}

fn draw(app: &App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    let inner = ui::inset(frame.rect, 1, 1);
    let focus = match frame.id {
        PaneId::Sidebar => Focus::Sidebar,
        PaneId::Messages => Focus::Messages,
        PaneId::Thread => Focus::Thread,
        PaneId::Assistant => Focus::Assistant,
    };
    super::click(app, inner, crate::state::Click::Focus(focus));
    match frame.id {
        PaneId::Sidebar => sidebar::render(app, cx, inner),
        PaneId::Messages => feed::conversation(app, cx, inner),
        PaneId::Thread => feed::thread(app, cx, inner),
        PaneId::Assistant => assistant::render(app, cx, inner),
    }
}

fn title(app: &App, pane: PaneId) -> Line {
    let theme = &app.theme;
    let strong = theme.text().add_modifier(Modifier::BOLD);
    let mut spans = match pane {
        PaneId::Sidebar => vec![Span::styled("Conversations", strong)],
        PaneId::Messages => app.feed.as_ref().map_or_else(
            || vec![Span::styled("Welcome", strong)],
            |feed| {
                let channel = app.channel(&feed.key.channel);
                let mut spans = vec![Span::styled(feed.label.clone(), theme.title())];
                let person = channel
                    .and_then(|c| c.user.as_deref())
                    .and_then(|id| app.people.iter().find(|p| p.id == id));
                let detail = person
                    .map(|p| {
                        let name = p.real_name.as_ref().unwrap_or(&p.name);
                        let title = p.title.as_ref().map(|t| format!(" · {t}"));
                        format!("{name}{}", title.unwrap_or_default())
                    })
                    .or_else(|| channel.and_then(|c| c.topic.clone()));
                if let Some(detail) = detail {
                    let detail = detail.replace('\n', " ");
                    spans.push(Span::styled(
                        format!("  {}", ui::ellipsize(&detail, 60)),
                        theme.muted(),
                    ));
                }
                spans
            },
        ),
        PaneId::Thread => {
            let mut spans = vec![Span::styled("Thread", strong)];
            if let Some(thread) = &app.thread {
                spans.push(Span::styled(format!("  {}", thread.label), theme.muted()));
            }
            spans
        }
        PaneId::Assistant => {
            let mut spans = vec![Span::styled("✦ Assistant", theme.title())];
            let transcript = app.assistant.transcript.as_ref();
            if let Some(title) = transcript.and_then(|t| t.title.as_ref()) {
                spans.push(Span::styled(
                    format!("  {}", ui::ellipsize(title, 30)),
                    theme.muted(),
                ));
            }
            spans
        }
    };
    for span in &mut spans {
        span.style = span.style.bg(panel_bg(theme));
    }
    Line::from_spans(spans)
}

/// The layout with its titles, drawn in the theme's colors.
#[must_use]
pub fn component(app: &App, mut titles: Vec<(PaneId, Line)>) -> PanelLayoutComponent<'_, PaneId> {
    PanelLayoutComponent::new("bslackin.panes", &app.panes.layout)
        .contents(move |pane| {
            let title = titles
                .iter_mut()
                .find(|(p, _)| p == pane)
                .map_or_else(|| Line::from(pane.name()), |(_, title)| title.clone());
            let mut spans = vec![Span::raw(" ")];
            spans.extend(title.spans);
            spans.push(Span::raw(" "));
            PanelContent::new(Line::from_spans(spans), Column::new()).tab(pane.name())
        })
        .chrome(chrome(&app.theme))
        .keymap(PanelKeymap::empty())
}

fn chrome(theme: &Theme) -> PanelChrome {
    let bg = panel_bg(theme);
    PanelChrome {
        pane: PaneStyles {
            background: Some(Style::new().bg(bg).fg(color(theme.text))),
            border: theme.border().bg(bg),
            focused_border: theme.accent().bg(bg),
            title: Style::new().bg(bg),
            focused_title: Style::new().bg(bg),
        },
        control: theme.muted().bg(bg),
        control_hover: theme.accent().bg(bg).add_modifier(Modifier::BOLD),
        close_hover: theme.tone_text(Tone::Error).bg(bg),
        tab: theme.muted().bg(bg),
        active_tab: theme.title().bg(bg),
        divider: theme.border(),
        divider_hover: theme.accent(),
        divider_active: theme.accent().add_modifier(Modifier::BOLD),
        drop: Style::new().bg(color(theme.selection)),
        minimized_name: theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        borders: ComponentChrome {
            border_set: Some(BorderSet::ROUNDED),
            focus_gradient: Some(theme.gradient()),
        },
        ..PanelChrome::default()
    }
}
