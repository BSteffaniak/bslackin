//! Text boxes: the composer, pickers, prompts.

use std::cell::RefCell;

use bmux_keyboard::KeyStroke;
use bmux_text_edit::TextEditBuffer;
use bmux_tui::event::MouseEvent;
use bmux_tui::geometry::Rect;
use bmux_tui_components::text_input::{
    TextInputControl, TextInputOutcome, TextInputPolicy, TextInputState,
};

/// Editing keys, mouse and scrolling, the same in every box.
pub static POLICY: TextInputPolicy = TextInputPolicy::chat_composer();

/// An editable text box.
#[derive(Debug)]
pub struct Field {
    /// Borrowed by the component that draws it.
    pub state: RefCell<TextInputState>,
}

impl Default for Field {
    fn default() -> Self {
        Self::new("")
    }
}

impl Field {
    /// A box holding `text`, with the cursor at its end.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self {
            state: RefCell::new(TextInputState::new(TextEditBuffer::from_text(text))),
        }
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> String {
        self.state.borrow().buffer().text().to_owned()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.borrow().buffer().is_empty()
    }

    /// The text before the cursor.
    #[must_use]
    pub fn before_cursor(&self) -> String {
        let state = self.state.borrow();
        let buffer = state.buffer();
        buffer.text()[..buffer.cursor_byte_index()].to_owned()
    }

    /// Replace everything.
    pub fn set(&mut self, text: &str) {
        *self = Self::new(text);
    }

    /// Take the text, leaving the box empty.
    pub fn take(&mut self) -> String {
        let text = self.text();
        self.set("");
        text
    }

    /// Replace the last `bytes` before the cursor.
    pub fn complete(&mut self, bytes: usize, with: &str) {
        let before = self.before_cursor();
        let text = self.text();
        let head = &before[..before.len().saturating_sub(bytes)];
        let tail = &text[before.len()..];
        let mut buffer = TextEditBuffer::from_text(tail);
        buffer.move_cursor(bmux_text_edit::TextMotion::Start);
        buffer.insert_str(&format!("{head}{with}"));
        self.state = RefCell::new(TextInputState::new(buffer));
    }

    /// Handle a key.
    pub fn key(&mut self, stroke: KeyStroke) -> TextInputOutcome {
        TextInputControl::new(&POLICY).handle_key(self.state.get_mut(), stroke)
    }

    /// Handle pasted text.
    pub fn paste(&mut self, text: &str) {
        let _ = TextInputControl::new(&POLICY).handle_paste(self.state.get_mut(), text);
    }

    /// Start a new line.
    pub fn new_line(&mut self) {
        self.state.get_mut().buffer_mut().insert_newline();
    }

    /// Handle the mouse; `area` is where the text was drawn.
    pub fn mouse(&mut self, mouse: MouseEvent, area: Rect) {
        let state = self.state.get_mut();
        state.set_content_area(area, &POLICY);
        let _ = TextInputControl::new(&POLICY).handle_mouse(state, mouse);
    }

    /// Rows needed at `width`.
    #[must_use]
    pub fn rows(&self, width: u16) -> u16 {
        TextInputControl::new(&POLICY).visible_rows_for_width(&self.state.borrow(), width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completing_replaces_only_the_word_being_typed() {
        let mut field = Field::new("hi @an");
        field.complete(3, "@ann ");
        assert_eq!(field.text(), "hi @ann ");
        assert_eq!(field.before_cursor(), "hi @ann ");
    }
}
