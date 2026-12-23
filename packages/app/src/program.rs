//! Glue between [`App`] and `bmux_tui_runtime`.

use std::io::{Stdout, Write as _, stdout};
use std::time::Duration;

use bmux_image::host_caps::detect_from_env;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::terminal::Terminal;
use bmux_tui::terminal_io::{TerminalGuard, terminal_size};
use bmux_tui_runtime::{
    ImagePresentationError, ImageTerminalPresenter, MessageKey, Program, Runtime, RuntimeConfig,
    RuntimeError, RuntimeEvent, TerminalInput, Update,
};

use crate::msg::Msg;
use crate::output::Output;
use crate::state::App;
use crate::view::render;

/// Why the UI stopped.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    /// The terminal failed.
    #[error("terminal: {0}")]
    Io(#[from] std::io::Error),
}

pub struct SlackProgram {
    pub app: App,
}

impl Program for SlackProgram {
    type Message = Msg;
    type Error = std::io::Error;

    fn update(&mut self, event: RuntimeEvent<Msg>) -> Result<Update<Msg>, std::io::Error> {
        let update = match event {
            RuntimeEvent::Message(Msg::Tick) => return Ok(self.app.on_message(Msg::Tick)),
            RuntimeEvent::Terminal(event) => self.app.on_event(&event),
            RuntimeEvent::Message(Msg::InputError(error)) => return Err(error),
            RuntimeEvent::Message(msg) => self.app.on_message(msg),
            RuntimeEvent::Timer(_) => Update::none(),
        };
        self.app.show_viewer();
        Ok(update)
    }
}

pub fn render_program(program: &mut SlackProgram, cx: &mut PaintCx<'_, '_>) {
    let app = &mut program.app;
    if !app.output.adapts() {
        render(app, cx);
        return;
    }
    // Draw aside, adapt the cells, then copy them with their hit regions.
    let area = cx.clip();
    let mut buffer = bmux_tui::buffer::Buffer::empty(area);
    let hits = {
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        {
            let mut aside = PaintCx::new(&mut frame);
            render(app, &mut aside);
        }
        frame.hits().regions().to_vec()
    };
    app.output.adapt(&mut buffer, &app.theme);
    for y in 0..area.height {
        cx.copy_cells(&buffer, y, 0..area.width);
    }
    for hit in hits {
        cx.push_hit(hit);
    }
}

/// Run the UI until the user quits. The terminal is always restored.
///
/// # Errors
///
/// * [`TuiError::Io`] if the terminal cannot be used
#[allow(clippy::future_not_send)] // the UI stays on the thread it starts on
pub async fn run(app: App) -> Result<(), TuiError> {
    crate::tasks::capture_tokio();
    let mut guard = TerminalGuard::enter(stdout())?;
    let say = |bytes: &[u8]| stdout().write_all(bytes).and_then(|()| stdout().flush());
    // Focus reports: nothing is marked as read while the user is elsewhere.
    let _ = say(b"\x1b[?1004h");
    let result = Box::pin(run_in_terminal(&mut guard, app)).await;
    let _ = say(b"\x1b[?1004l");
    let restored = guard.leave().map(|_: Stdout| ());
    result?;
    Ok(restored?)
}

#[allow(clippy::future_not_send)] // as `run`
async fn run_in_terminal(guard: &mut TerminalGuard<Stdout>, mut app: App) -> Result<(), TuiError> {
    let writer = guard
        .writer_mut()
        .ok_or_else(|| std::io::Error::other("terminal guard does not own stdout"))?;
    let size = terminal_size()?;
    let mut terminal = Terminal::new(writer, Rect::new(0, 0, size.width, size.height));
    app.output = Output::detect();
    terminal.set_color_depth(app.output.depth);
    let host = detect_from_env();
    app.images.native =
        !app.output.adapts() && (host.kitty_graphics || host.iterm2_inline || host.sixel);
    let presenter = ImageTerminalPresenter::new(
        terminal,
        render_program,
        host,
        bmux_image::ImageConfig::default(),
    );
    let hub = app.hub.clone();
    let (runtime, handle) = Runtime::new(SlackProgram { app }, presenter, RuntimeConfig::default());
    let _ = hub.set(handle.clone());

    // Ticks are coalesced, so a slow frame never builds a backlog.
    let tick_handle = handle.clone();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(125)).await;
            if tick_handle
                .send_latest(MessageKey::new("tick"), Msg::Tick)
                .is_err()
            {
                break;
            }
        }
    });
    let _ = handle.try_send(Msg::Start);
    let mut input = TerminalInput::start::<SlackProgram>(handle, Msg::InputError);
    let result = Box::pin(runtime.run()).await;
    input.shutdown().await;
    ticker.abort();
    match result {
        Ok(_) => Ok(()),
        Err(RuntimeError::Program { error, .. }) => Err(error.into()),
        Err(RuntimeError::Presenter { error, .. }) => Err(match error {
            ImagePresentationError::Io(error) => error,
            other @ ImagePresentationError::Image(_) => std::io::Error::other(other),
        }
        .into()),
    }
}
