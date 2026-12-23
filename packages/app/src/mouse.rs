//! The mouse.

use bmux_tui::component::{Component as _, Constraints, EventCx, LayoutCx};
use bmux_tui::event::{Event, EventOutcome, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::{Point, Rect};
use bmux_tui_runtime::Update;

use crate::field::Field;
use crate::lines::Hit;
use crate::modal::Modal;
use crate::msg::{Msg, at};
use crate::panes::PaneId;
use crate::state::{App, Click, Focus};

/// Rows a wheel step scrolls.
const WHEEL: isize = 3;

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    pub(crate) fn on_mouse(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        if let Some(area) = self.dragging {
            if matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_)) {
                if matches!(mouse.kind, MouseEventKind::Up(_)) {
                    self.dragging = None;
                }
                if let Some(field) = self.active_field() {
                    field.mouse(*mouse, area);
                }
                return Update::redraw();
            }
            self.dragging = None;
        }
        if self.modal.is_none()
            && let Some(update) = self.on_pane_mouse(mouse)
        {
            return update;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.on_click(mouse),
            MouseEventKind::ScrollUp => self.on_wheel(x, y, WHEEL),
            MouseEventKind::ScrollDown => self.on_wheel(x, y, -WHEEL),
            _ => Update::none(),
        }
    }

    /// The text box the keyboard is in.
    fn active_field(&mut self) -> Option<&mut Field> {
        if self.modal.is_some() {
            return self.modal.as_mut().and_then(Modal::field);
        }
        match self.focus {
            Focus::Assistant => Some(&mut self.assistant.field),
            Focus::Composer | Focus::ThreadComposer => {
                self.focused_feed().map(|f| &mut f.composer.field)
            }
            _ => None,
        }
    }

    /// Pane chrome: titles, window buttons, strips and dividers.
    fn on_pane_mouse(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        let body = self.panes.body;
        let (x, y) = (mouse.position.x, mouse.position.y);
        let pressed = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        let chrome = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                contains(body, x, y) && self.panes.is_chrome(x, y)
            }
            MouseEventKind::Drag(_) | MouseEventKind::Up(_) => self.panes.gesture,
            _ => false,
        };
        let hover = mouse.kind == MouseEventKind::Move;
        if !(chrome || hover) {
            return None;
        }
        let event = Event::Mouse(MouseEvent {
            position: Point::new(
                x.checked_sub(body.x).unwrap_or(u16::MAX),
                y.checked_sub(body.y).unwrap_or(u16::MAX),
            ),
            ..*mouse
        });
        let outcome = {
            let component = crate::view::panes::component(self, Vec::new());
            let node = component.layout(
                Constraints::tight(Rect::new(0, 0, body.width, body.height).size()),
                &mut LayoutCx::new(),
            );
            component.event(&event, &node, &mut EventCx::new(&node))
        };
        if pressed {
            self.panes.gesture = true;
        } else if matches!(mouse.kind, MouseEventKind::Up(_)) {
            self.panes.gesture = false;
        }
        self.settle_panes(true);
        Some(if chrome || outcome != EventOutcome::Ignored {
            Update::redraw()
        } else {
            Update::none()
        })
    }

    fn on_click(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        let hit = self
            .regions
            .borrow()
            .iter()
            .rev()
            .find(|(rect, _)| contains(*rect, x, y))
            .cloned();
        let Some((rect, click)) = hit else {
            return Update::none();
        };
        match click {
            Click::Focus(focus) => self.focus = focus,
            Click::Field => {
                // Focus came with the region around it.
                self.dragging = Some(rect);
                if let Some(focus) = self.focus_at(x, y) {
                    self.focus = focus;
                }
                if let Some(field) = self.active_field() {
                    field.mouse(*mouse, rect);
                }
            }
            Click::Conversation(id) => {
                let update = self.open(&id, None);
                self.focus = Focus::Composer;
                return update;
            }
            Click::Message(pane, ts) => self.select_message(pane, &ts),
            Click::Hit(pane, ts, hit) => {
                self.select_message(pane, &ts);
                return self.on_hit(&hit);
            }
            Click::Run(action) => return self.run(action),
            Click::Permit(approve) => {
                let request = self.assistant.permission().map(str::to_owned);
                if let Some(id) = request {
                    return self.request(crate::assistant::Request::Resolve(id, approve));
                }
            }
            Click::Choose(row) => return self.choose_row(row),
            Click::Nothing => {}
            Click::Dismiss => match self.modal {
                // A proposal needs an answer, not a stray click.
                Some(Modal::Confirm(_)) => {}
                _ => self.close_modal(),
            },
        }
        Update::redraw()
    }

    fn focus_at(&self, x: u16, y: u16) -> Option<Focus> {
        if self.modal.is_some() {
            return None;
        }
        let regions = self.regions.borrow();
        regions.iter().rev().find_map(|(rect, click)| match click {
            Click::Focus(focus) if contains(*rect, x, y) => Some(*focus),
            _ => None,
        })
    }

    fn select_message(&mut self, pane: PaneId, ts: &str) {
        let (focus, feed) = match pane {
            PaneId::Thread => (Focus::Thread, self.thread.as_mut()),
            _ => (Focus::Messages, self.feed.as_mut()),
        };
        self.focus = focus;
        if let Some(feed) = feed {
            feed.selected = Some(ts.to_owned());
        }
    }

    fn on_hit(&mut self, hit: &Hit) -> Update<Msg> {
        match hit {
            Hit::Link(url) => {
                self.browse(url);
                Update::redraw()
            }
            Hit::Channel(id) => self.open(id, None),
            Hit::Thread => self.run(crate::keymap::Action::OpenThread),
            Hit::Reaction(name) => {
                let target = self.focused_feed().and_then(|f| f.current()).map(at);
                target.map_or_else(Update::none, |at| self.react(at, name.clone()))
            }
        }
    }

    fn on_wheel(&mut self, x: u16, y: u16, rows: isize) -> Update<Msg> {
        if self.modal.is_some() {
            self.step_modal(if rows > 0 { -1 } else { 1 });
            return Update::redraw();
        }
        let pane = self
            .panes
            .frames()
            .into_iter()
            .find(|f| contains(f.rect, x, y))
            .map(|f| f.id);
        match pane {
            Some(PaneId::Sidebar) => {
                let top = self.sidebar_top.get();
                self.sidebar_top.set(top.saturating_add_signed(-rows));
            }
            Some(PaneId::Messages) => {
                if let Some(feed) = &mut self.feed {
                    feed.scroll_by(rows);
                }
                return self.load_older();
            }
            Some(PaneId::Thread) => {
                if let Some(thread) = &mut self.thread {
                    thread.scroll_by(rows);
                }
            }
            Some(PaneId::Assistant) => self.scroll_assistant(rows),
            None => return Update::none(),
        }
        Update::redraw()
    }
}
