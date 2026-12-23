//! Pickers, search, prompts, confirmations and help.

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bslackin_engine::{SearchView, Write};
use bslackin_theme::{Tone, color};

use super::{button, click, put_on, text_box};
use crate::field::Field;
use crate::images::occlude;
use crate::keymap::{Action, Scope};
use crate::modal::{Ask, Confirm, Modal, Picker, Purpose};
use crate::state::{App, Click};
use crate::{lines, ui};

/// Draw the modal over `stage`.
pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    click(app, cx.clip(), Click::Dismiss);
    match &app.modal {
        Some(Modal::Pick(picker)) => pick(app, cx, stage, picker),
        Some(Modal::Search {
            query,
            searched,
            found,
            selected,
        }) => search(
            app,
            cx,
            stage,
            query,
            searched.as_deref(),
            found.as_ref(),
            *selected,
        ),
        Some(Modal::Confirm(confirm)) => ask_first(app, cx, stage, confirm),
        Some(Modal::Ask(ask, field)) => prompt(app, cx, stage, ask, field),
        Some(Modal::Help(top)) => help(app, cx, stage, *top),
        None => {}
    }
}

/// A box over everything; returns its inside.
fn frame(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, title: &str) -> Rect {
    let theme = &app.theme;
    let back = color(theme.overlay);
    occlude(cx, area);
    let title = Line::from_spans(vec![Span::styled(title.to_owned(), theme.title().bg(back))]);
    let inner = ui::panel(cx, area, theme, Some(&title), true, back);
    ui::shadow(cx, area, theme);
    click(app, area, Click::Nothing);
    inner
}

fn input(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, field: &Field, placeholder: &str) {
    let theme = &app.theme;
    let back = color(theme.raised);
    ui::fill(cx, area, Style::new().bg(back));
    let lead = Line::from_spans(vec![Span::styled(" › ", theme.accent())]);
    put_on(cx, area.x, area.y, 3, &lead, back);
    let text = Rect::new(area.x + 3, area.y, area.width.saturating_sub(4), 1);
    text_box(
        app,
        cx,
        text,
        field,
        "bslackin.query",
        placeholder,
        true,
        back,
    );
}

fn pick(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect, picker: &Picker) {
    let theme = &app.theme;
    let (title, placeholder, empty) = match &picker.purpose {
        Purpose::Switcher => (
            "Jump to",
            "A channel or person",
            "Nobody and nothing by that name",
        ),
        Purpose::Palette => ("Commands", "What to do", "No such command"),
        Purpose::Themes => ("Theme", "A theme", "No such theme"),
        Purpose::React(_) => ("React", "An emoji", "No such emoji"),
        Purpose::Links => ("Open link", "A link", "No such link"),
        Purpose::Models => ("Model", "A model", "No models: is Bcode set up?"),
        Purpose::Chats => ("Chats", "A chat", "No earlier chats"),
    };
    let rows = u16::try_from(picker.items.len()).unwrap_or(u16::MAX);
    let height = rows.min(14).saturating_add(4).min(stage.height);
    let mut area = ui::center(stage, 64, height);
    // Pinned near the top, so the list shrinking does not move the query.
    area.y = stage.y + (stage.height - height) / 4;
    let inner = frame(app, cx, area, title);
    input(app, cx, ui::row(inner, 0), &picker.query, placeholder);
    let list = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    let back = color(theme.overlay);
    if picker.shown.is_empty() {
        ui::put_str(
            cx,
            list.x + 1,
            list.y,
            list.width,
            empty,
            theme.muted().bg(back),
        );
        return;
    }
    let height = usize::from(list.height);
    let top = (picker.selected + 1).saturating_sub(height);
    for (row, (y, at)) in (list.y..list.bottom())
        .zip(&picker.shown[top..])
        .enumerate()
    {
        let item = &picker.items[*at];
        let chosen = top + row == picker.selected;
        let back = if chosen { color(theme.selection) } else { back };
        let place = Rect::new(list.x, y, list.width, 1);
        ui::fill(cx, place, Style::new().bg(back));
        let detail = ui::ellipsize(&item.detail, usize::from(list.width / 2));
        let used = ui::width_of(&detail);
        let room = usize::from(list.width.saturating_sub(used + 3));
        let mut style = theme.text();
        if chosen {
            style = style.add_modifier(Modifier::BOLD);
        }
        let label = Line::from_spans(vec![Span::styled(ui::ellipsize(&item.label, room), style)]);
        put_on(cx, list.x + 1, y, list.width - 1, &label, back);
        let x = list.right().saturating_sub(used + 1);
        ui::put_str(cx, x, y, used, &detail, theme.muted().bg(back));
        button(app, cx, place, Click::Choose(top + row));
    }
}

#[allow(clippy::too_many_lines)] // one pass, top to bottom
fn search(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    stage: Rect,
    query: &Field,
    searched: Option<&str>,
    found: Option<&Result<SearchView, String>>,
    selected: usize,
) {
    const EACH: usize = 4;
    let theme = &app.theme;
    let back = color(theme.overlay);
    let area = ui::center(stage, stage.width.min(100), stage.height.saturating_sub(2));
    let inner = frame(app, cx, area, "Search");
    input(
        app,
        cx,
        ui::row(inner, 0),
        query,
        "Words, from:@ann, in:#general, after:2026-01-31",
    );
    let list = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    let mut say = |text: &str| {
        for (y, line) in (list.y..list.bottom()).zip(ui::wrap(text, usize::from(list.width))) {
            ui::put_str(cx, list.x, y, list.width, &line, theme.muted().bg(back));
        }
    };
    let found = match (searched, found) {
        (None, _) => return say("Enter searches everything you can see in Slack."),
        (_, None) => return say(&format!("{} Searching…", ui::spinner(app.tick))),
        (_, Some(Err(e))) => return say(e),
        (_, Some(Ok(found))) if found.messages.is_empty() => return say("Nothing found."),
        (_, Some(Ok(found))) => found,
    };
    // Each result: where, who and when; up to two lines of text; a gap.
    let fits = (usize::from(list.height) + 1) / EACH;
    let top = (selected + 1).saturating_sub(fits.max(1));
    let mut y = list.y;
    for (index, message) in found
        .messages
        .iter()
        .enumerate()
        .skip(top)
        .take(fits.max(1))
    {
        let chosen = index == selected;
        let back = if chosen { color(theme.selection) } else { back };
        let place = Rect::new(
            list.x,
            y,
            list.width,
            3.min(list.bottom().saturating_sub(y)),
        );
        ui::fill(cx, place, Style::new().bg(back));
        let author = message.user.as_deref().unwrap_or(&message.user_name);
        let when = lines::local(&message.ts).map_or_else(String::new, |t| {
            format!(
                "{} {}",
                lines::day(&t, &chrono::Local::now()),
                t.format("%-H:%M")
            )
        });
        let head = Line::from_spans(vec![
            Span::styled(
                format!(" {}", message.channel_name),
                theme.tone_text(Tone::Info).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {}", message.user_name),
                Style::new()
                    .fg(theme.person(author))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {when}"), theme.muted()),
        ]);
        put_on(cx, place.x, y, place.width, &head, back);
        let text = message.text.replace('\n', " ");
        let wrapped = ui::wrap(&text, usize::from(list.width.saturating_sub(2)));
        for (row, line) in (y + 1..place.bottom()).zip(&wrapped) {
            let cut = row == y + 2 && wrapped.len() > 2;
            let line = if cut {
                format!("{line}…")
            } else {
                line.clone()
            };
            ui::put_str(
                cx,
                place.x + 1,
                row,
                place.width - 1,
                &line,
                theme.text().bg(back),
            );
        }
        button(app, cx, place, Click::Choose(index));
        y += 4;
    }
    let count = format!(" {} of {} ", selected + 1, found.total);
    let width = ui::width_of(&count);
    let x = area.right().saturating_sub(width + 2);
    ui::put_str(
        cx,
        x,
        area.bottom() - 1,
        width,
        &count,
        theme.muted().bg(back),
    );
}

fn prompt(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect, ask: &Ask, field: &Field) {
    let theme = &app.theme;
    let (title, placeholder, hint) = match ask {
        Ask::Message(handle) => (
            format!("Message {handle}"),
            "Hello!",
            "Starts a new conversation.",
        ),
        Ask::Upload => (
            "Upload a file".to_owned(),
            "Its path, or drag it here",
            "Posted to the open conversation or thread.",
        ),
        Ask::Status => (
            "Your status".to_owned(),
            ":palm_tree: On vacation",
            "An emoji and some words. Empty clears it.",
        ),
    };
    let area = ui::center(stage, 64, 5);
    let inner = frame(app, cx, area, &title);
    input(app, cx, ui::row(inner, 0), field, placeholder);
    let style = theme.muted().bg(color(theme.overlay));
    ui::put_str(cx, inner.x, inner.y + 2, inner.width, hint, style);
}

/// Slack's references in a text about to be sent, by name.
fn readable(app: &App, text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((head, tail)) = rest.split_once('<') {
        out.push_str(head);
        let Some((inner, after)) = tail.split_once('>') else {
            out.push('<');
            rest = tail;
            continue;
        };
        let name = match inner.split_at_checked(1) {
            Some(("@", id)) => app
                .people
                .iter()
                .find(|p| p.id == id)
                .map(|p| format!("@{}", p.handle)),
            Some(("#", id)) => app.channel(id).map(|c| c.name.clone()),
            Some(("!", group)) => Some(format!("@{group}")),
            _ => Some(inner.replace('|', " ")),
        };
        out.push_str(&name.unwrap_or_else(|| inner.to_owned()));
        rest = after;
    }
    out.push_str(rest);
    bslackin_engine::text::unescape(&out)
}

/// What a change is, and the text it involves.
fn describe(app: &App, write: &Write) -> (String, Tone, Option<String>) {
    let known = |channel: &str, ts: &str| {
        [&app.feed, &app.thread]
            .into_iter()
            .flatten()
            .filter(|f| f.key.channel == channel)
            .flat_map(|f| &f.messages)
            .find(|m| m.ts == ts)
            .map(|m| format!("{}: {}", m.user_name, m.text))
    };
    match write {
        Write::Send {
            to,
            text,
            thread_ts,
            broadcast,
        } => {
            let how = match (thread_ts, broadcast) {
                (Some(_), true) => "Reply in a thread and post in",
                (Some(_), false) => "Reply in a thread in",
                (None, _) => "Post in",
            };
            let title = format!("{how} {}", to.label);
            (title, Tone::Accent, Some(readable(app, text)))
        }
        Write::Edit { at, text } => (
            format!("Edit your message in {}", at.place.label),
            Tone::Warning,
            Some(readable(app, text)),
        ),
        Write::Delete { at } => (
            format!("Delete your message in {}", at.place.label),
            Tone::Error,
            known(&at.channel, &at.ts),
        ),
        Write::React { at, emoji, add } => {
            let what = if *add { "React with" } else { "Take back" };
            (
                format!("{what} {} in {}", lines::emoji(emoji), at.place.label),
                Tone::Accent,
                known(&at.channel, &at.ts),
            )
        }
        Write::Upload {
            to, name, comment, ..
        } => (
            format!("Upload {name} to {}", to.label),
            Tone::Accent,
            comment.clone(),
        ),
        Write::MarkRead { at } => (
            format!("Mark {} as read", at.place.label),
            Tone::Accent,
            None,
        ),
        Write::Status { text, emoji, .. } => (
            "Set your status".to_owned(),
            Tone::Accent,
            Some(format!("{} {text}", lines::emoji(emoji))),
        ),
    }
}

fn ask_first(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect, confirm: &Confirm) {
    let theme = &app.theme;
    let back = color(theme.overlay);
    let (title, tone, text) = describe(app, &confirm.write);
    let width = stage.width.min(72);
    let room = usize::from(width.saturating_sub(6));
    let mut body = text.map_or_default(|t| ui::wrap(&t, room));
    let most = usize::from(stage.height.saturating_sub(8)).max(1);
    let hidden = body.len().saturating_sub(most);
    if hidden > 0 {
        // Never approve what was not shown.
        body.truncate(most - 1);
        body.push(format!("… and {} more lines", hidden + 1));
    }
    let heading = ui::wrap(&title, room);
    let rows = heading.len() + body.len() + usize::from(!body.is_empty()) + 2;
    let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(2);
    let area = ui::center(stage, width, height);
    let who = if confirm.reply.is_some() {
        "The assistant wants to"
    } else {
        "Are you sure?"
    };
    let inner = frame(app, cx, area, who);
    let mut y = inner.y;
    for line in &heading {
        let style = theme.tone_text(tone).bg(back).add_modifier(Modifier::BOLD);
        ui::put_str(cx, inner.x, y, inner.width, line, style);
        y += 1;
    }
    if !body.is_empty() {
        y += 1;
        for line in &body {
            ui::put_str(cx, inner.x, y, 2, "▎ ", theme.accent().bg(back));
            ui::put_str(
                cx,
                inner.x + 2,
                y,
                inner.width - 2,
                line,
                theme.text().bg(back),
            );
            y += 1;
        }
    }
    y += 1;
    let mut x = inner.x;
    for (action, style) in [
        (Action::ConfirmYes, theme.badge(tone)),
        (Action::ConfirmNo, theme.key()),
    ] {
        let key = app.keymap.key(action).unwrap_or_default();
        let label = format!(" {key}  {} ", action.hint());
        let width = ui::width_of(&label);
        ui::put_str(cx, x, y, width, &label, style);
        button(app, cx, Rect::new(x, y, width, 1), Click::Run(action));
        x += width + 2;
    }
}

fn help(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect, top: usize) {
    let theme = &app.theme;
    let back = color(theme.overlay);
    let area = ui::center(stage, 78, stage.height.saturating_sub(2));
    let inner = frame(app, cx, area, "Keys");
    let mut rows: Vec<Line> = Vec::new();
    for scope in Scope::ALL {
        if !rows.is_empty() {
            rows.push(Line::from_spans(Vec::new()));
        }
        let style = theme.accent().add_modifier(Modifier::BOLD);
        rows.push(Line::from_spans(vec![Span::styled(scope.label(), style)]));
        for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
            let keys: Vec<String> = app
                .keymap
                .keys(*action)
                .iter()
                .map(|k| crate::keymap::display_key(k))
                .collect();
            rows.push(Line::from_spans(vec![
                Span::styled(ui::pad(&format!("  {}", keys.join("  ")), 18), theme.text()),
                Span::styled(action.label(), theme.muted()),
            ]));
        }
    }
    rows.push(Line::from_spans(Vec::new()));
    rows.push(Line::from_spans(vec![Span::styled(
        "Change any of them under [keys] in config.toml.",
        theme.muted(),
    )]));
    let top = top.min(rows.len().saturating_sub(usize::from(inner.height)));
    for (y, line) in (inner.y..inner.bottom()).zip(&rows[top..]) {
        put_on(cx, inner.x, y, inner.width, line, back);
    }
}
