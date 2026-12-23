//! The panes: sidebar, messages, thread, assistant.
//!
//! One BMUX [`PanelLayout`] keeps sizes and what is minimized, maximized or
//! closed. Width rules hide the sidebar when narrow, and narrow terminals
//! show only the focused pane. The layout is saved between runs.

use std::cell::RefCell;

use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_chrome::PanelShape;
use bmux_tui_components::panel_group::{PanelDividerMode, PanelGroupAxis};
use bmux_tui_components::panel_layout::{
    CloseBehavior, PanelCommand, PanelEvent, PanelLayout, PanelLayoutOptions, PanelSnapshot,
    PanelSpec, Size, panel, row,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, Focus};

/// Below this width only the focused pane is shown.
const NARROW: u16 = 72;
/// Room each open pane beside the sidebar needs; with less, the sidebar gives
/// way until the keyboard goes there.
const ROOM: u16 = 38;
/// Cells a resize key moves a divider.
const STEP: i32 = 4;

/// A pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// Conversations.
    Sidebar,
    /// The open conversation.
    Messages,
    /// The open thread.
    Thread,
    /// The assistant.
    Assistant,
}

impl PaneId {
    /// Every pane, left to right.
    pub const ALL: [Self; 4] = [Self::Sidebar, Self::Messages, Self::Thread, Self::Assistant];

    /// Name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sidebar => "Conversations",
            Self::Messages => "Messages",
            Self::Thread => "Thread",
            Self::Assistant => "Assistant",
        }
    }

    const fn size(self) -> Size {
        match self {
            Self::Sidebar => Size::cells(30),
            Self::Messages => Size::weight(1),
            Self::Thread | Self::Assistant => Size::cells(50),
        }
    }

    fn spec(self) -> PanelSpec {
        match self {
            Self::Sidebar => PanelSpec::new().min_width(18),
            Self::Messages => PanelSpec::new().min_width(32).closable(false),
            Self::Thread | Self::Assistant => PanelSpec::new()
                .min_width(28)
                .on_close(CloseBehavior::Request),
        }
    }

    /// Where the keyboard goes when the pane is entered.
    const fn focus(self) -> Focus {
        match self {
            Self::Sidebar => Focus::Sidebar,
            Self::Messages => Focus::Messages,
            Self::Thread => Focus::Thread,
            Self::Assistant => Focus::Assistant,
        }
    }
}

fn new_layout() -> PanelLayout<PaneId> {
    let root = row(PaneId::ALL.map(|pane| {
        let member = panel(pane).size(pane.size());
        if pane == PaneId::Messages {
            member.fill()
        } else {
            member
        }
    }))
    .keep_one_expanded();
    let mut layout = PanelLayout::new(root).with_options(PanelLayoutOptions {
        divider_mode: PanelDividerMode::Overlay {
            before: 1,
            after: 1,
        },
        focus_only_below: Some(NARROW),
        ..PanelLayoutOptions::default()
    });
    for pane in PaneId::ALL {
        layout.set_spec(&pane, pane.spec());
    }
    let _ = layout.drain_events();
    layout
}

/// A pane as laid out this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneFrame {
    /// Which.
    pub id: PaneId,
    /// Where, in terminal cells.
    pub rect: Rect,
    /// How it is shown.
    pub shape: PanelShape,
}

/// The layout.
#[derive(Debug)]
pub struct Panes {
    /// Borrowed by the component that draws and drives it.
    pub layout: RefCell<PanelLayout<PaneId>>,
    /// The area the panes fill.
    pub body: Rect,
    /// A press on a title or divider is followed until its release.
    pub gesture: bool,
}

impl Panes {
    /// The default layout, or a saved one.
    #[must_use]
    pub fn new(saved: Option<PanelSnapshot<PaneId>>) -> Self {
        let mut layout = new_layout();
        if let Some(snapshot) = saved {
            layout.restore(snapshot);
            let _ = layout.drain_events();
        }
        Self {
            layout: RefCell::new(layout),
            body: Rect::new(0, 0, 0, 0),
            gesture: false,
        }
    }

    /// The panes laid out this frame.
    #[must_use]
    pub fn frames(&self) -> Vec<PaneFrame> {
        let (x, y) = (self.body.x, self.body.y);
        self.layout
            .borrow()
            .arrangement()
            .map_or_default(|arrangement| {
                arrangement
                    .panels
                    .iter()
                    .map(|p| PaneFrame {
                        id: p.key,
                        rect: Rect::new(p.rect.x + x, p.rect.y + y, p.rect.width, p.rect.height),
                        shape: p.shape,
                    })
                    .collect()
            })
    }

    /// Whether a cell is on a title, a minimized strip or a divider.
    #[must_use]
    pub fn is_chrome(&self, x: u16, y: u16) -> bool {
        let on_title = self.frames().into_iter().any(|f| {
            let bottom = if f.shape.minimized() {
                f.rect.bottom()
            } else {
                f.rect.y + 1
            };
            x >= f.rect.x && x < f.rect.right() && y >= f.rect.y && y < bottom
        });
        let layout = self.layout.borrow();
        on_title
            || layout.arrangement().is_some_and(|arrangement| {
                arrangement.dividers.iter().any(|d| {
                    let r = Rect::new(
                        d.rect.x + self.body.x,
                        d.rect.y + self.body.y,
                        d.rect.width,
                        d.rect.height,
                    );
                    d.resizable && x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
                })
            })
    }
}

impl App {
    fn present_panes(&self) -> Vec<PaneId> {
        PaneId::ALL
            .into_iter()
            .filter(|pane| match pane {
                PaneId::Sidebar | PaneId::Messages => true,
                PaneId::Thread => self.thread.is_some(),
                PaneId::Assistant => self.assistant.open,
            })
            .collect()
    }

    /// Lay out the panes in `body` for the current focus.
    pub(crate) fn layout_panes(&mut self, body: Rect) -> Vec<PaneFrame> {
        self.panes.body = body;
        let mut present = self.present_panes();
        if !present.contains(&self.focus.pane()) {
            self.focus = Focus::Messages;
        }
        let pane = self.focus.pane();
        let beside = u16::try_from(present.len() - 1).unwrap_or(1);
        if pane != PaneId::Sidebar && body.width < 30 + ROOM * beside {
            present.retain(|p| *p != PaneId::Sidebar);
        }
        let area = Rect::new(0, 0, body.width, body.height);
        let layout = self.panes.layout.get_mut();
        layout.retain_present(&present);
        if layout.is_closed(&pane) {
            let _ = layout.reopen(&pane);
        }
        let _ = layout.focus(&pane);
        let _ = layout.arrange_in(area);
        self.settle_panes(false);
        self.panes.frames()
    }

    /// React to layout changes: the keyboard follows the focused pane,
    /// closing a pane closes what it shows, and the layout is saved.
    pub(crate) fn settle_panes(&mut self, follow: bool) {
        let layout = self.panes.layout.get_mut();
        let changed = layout.has_layout_changes();
        let _ = layout.take_refusal();
        for event in layout.drain_events() {
            match event {
                PanelEvent::Focused(Some(pane)) if follow => self.focus_pane(pane),
                PanelEvent::Minimized(pane, true) if self.focus.pane() == pane => {
                    self.focus = Focus::Messages;
                }
                PanelEvent::CloseRequested(PaneId::Thread) => self.close_thread(),
                PanelEvent::CloseRequested(PaneId::Assistant) => {
                    self.assistant.open = false;
                }
                _ => {}
            }
        }
        if changed {
            let snapshot = self.panes.layout.get_mut().snapshot();
            self.store.change(|file| file.layout = Some(snapshot));
        }
    }

    /// Move the keyboard to a pane, keeping it in the pane's text box.
    pub(crate) fn focus_pane(&mut self, pane: PaneId) {
        if self.focus.pane() != pane {
            self.focus = pane.focus();
        }
    }

    /// The next (or previous) pane that can be shown.
    pub(crate) fn cycle_pane(&mut self, step: isize) {
        let panes = self.present_panes();
        let at = panes.iter().position(|p| *p == self.focus.pane());
        let count = isize::try_from(panes.len()).unwrap_or(1);
        let at = isize::try_from(at.unwrap_or(0)).unwrap_or(0);
        let next = usize::try_from((at + step).rem_euclid(count)).unwrap_or(0);
        self.focus = panes[next].focus();
    }

    pub(crate) fn pane_command(&mut self, command: PanelCommand) -> Update<Msg> {
        let pane = self.focus.pane();
        let layout = self.panes.layout.get_mut();
        let _ = layout.focus(&pane);
        let _ = layout.drain_events();
        let _ = layout.command(command);
        self.settle_panes(true);
        Update::redraw()
    }

    pub(crate) fn close_pane(&mut self) -> Update<Msg> {
        match self.focus.pane() {
            PaneId::Thread => self.close_thread(),
            PaneId::Assistant => self.assistant.open = false,
            PaneId::Messages => return Update::none(),
            PaneId::Sidebar => {
                let _ = self.panes.layout.get_mut().close(&PaneId::Sidebar);
                self.focus = Focus::Messages;
                self.settle_panes(false);
            }
        }
        Update::redraw()
    }

    pub(crate) fn resize_pane(&mut self, sign: i32) -> Update<Msg> {
        // The messages take the room left over, so they grow by shrinking
        // the sidebar.
        let (pane, sign) = match self.focus.pane() {
            PaneId::Messages => (PaneId::Sidebar, -sign),
            pane => (pane, sign),
        };
        let layout = self.panes.layout.get_mut();
        let _ = layout.resize(&pane, Some(PanelGroupAxis::Horizontal), sign * STEP);
        self.settle_panes(false);
        Update::redraw()
    }

    pub(crate) fn reset_panes(&mut self) -> Update<Msg> {
        self.panes.layout.replace(new_layout());
        self.store.change(|file| file.layout = None);
        Update::redraw()
    }
}
