//! Fitting frames to the terminal: how many colors it shows and whether it
//! draws Unicode.
//!
//! Color depth is the encoder's job (`Terminal::set_color_depth`); the rest
//! adapts a painted frame before it is shown ([`Output::adapt`]): without
//! color, highlighted cells are drawn in reverse video, and in ASCII mode
//! every other glyph becomes a one-cell stand-in, so the layout is unchanged.

use bmux_tui::buffer::Buffer;
use bmux_tui::capabilities::{TerminalCapabilities, TerminalColorDepth};
use bmux_tui::geometry::{Point, Rect};
use bmux_tui::style::{Color, Modifier};
use bslackin_theme::{Rgb, Theme};

/// How the terminal shows a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    /// Colors it shows.
    pub depth: TerminalColorDepth,
    /// Plain ASCII only.
    pub ascii: bool,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            depth: TerminalColorDepth::TrueColor,
            ascii: false,
        }
    }
}

impl Output {
    /// From the environment.
    #[must_use]
    pub fn detect() -> Self {
        Self::detect_with(|name| std::env::var(name).ok())
    }

    /// Like [`Self::detect`] with an explicit environment.
    #[must_use]
    pub fn detect_with(mut env: impl FnMut(&str) -> Option<String>) -> Self {
        let depth = TerminalCapabilities::detect_with(&mut env).color_depth;
        // The effective locale: the first of these that is set.
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()));
        let ascii = env("TERM").is_some_and(|term| term == "linux")
            || locale.is_some_and(|l| {
                let l = l.to_ascii_lowercase();
                !(l.contains("utf-8") || l.contains("utf8"))
            });
        Self { depth, ascii }
    }

    /// Whether frames need adapting for this theme.
    #[must_use]
    pub fn adapts(self) -> bool {
        self.ascii || self.depth == TerminalColorDepth::Monochrome
    }

    /// Adapt a painted frame in place.
    pub fn adapt(self, buffer: &mut Buffer, theme: &Theme) {
        let mono = self.depth == TerminalColorDepth::Monochrome;
        // Backgrounds that are just the page, not emphasis.
        let base = [theme.bg, theme.surface, theme.raised, theme.overlay];
        let is_base = |c: Option<Color>| match c {
            None | Some(Color::Default) => true,
            Some(Color::Rgb(r, g, b)) => base.contains(&Rgb::new(r, g, b)),
            Some(_) => false,
        };
        let area = buffer.area();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = Point::new(x, y);
                let Some(cell) = buffer.get(point) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let wide = cell.width() > 1;
                let mut style = cell.style;
                if mono && !is_base(style.bg) {
                    style.modifiers |= Modifier::REVERSED;
                }
                let replacement = if self.ascii {
                    ascii(cell.symbol.as_str())
                } else {
                    None
                };
                match replacement {
                    Some(symbol) => {
                        buffer.set_cell(point, symbol, style);
                        // A wide glyph's second cell becomes a space.
                        if wide {
                            buffer.set_cell(Point::new(x + 1, y), " ", style);
                        }
                    }
                    None => buffer.restyle(Rect::new(x, y, 1, 1), |_| style),
                }
            }
        }
    }
}

/// A one-cell ASCII stand-in for a glyph (`None` when it is ASCII already).
#[must_use]
#[allow(clippy::match_same_arms)] // grouped by kind of glyph, not by stand-in
pub fn ascii(symbol: &str) -> Option<&'static str> {
    let mut chars = symbol.chars();
    let c = chars.next()?;
    if c.is_ascii() && chars.next().is_none() {
        return None;
    }
    Some(match c {
        // Box drawing and rules.
        '─' | '━' | '═' | '┄' | '┅' | '╌' | '╍' | '⎯' => "-",
        '│' | '┃' | '║' | '┆' | '┇' | '╎' | '╏' => "|",
        '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘' | '┏' | '┓' | '┗' | '┛' | '╔' | '╗' | '╚'
        | '╝' | '├' | '┤' | '┬' | '┴' | '┼' | '┣' | '┫' | '┳' | '┻' | '╋' | '╠' | '╣' | '╦'
        | '╩' | '╬' => "+",
        // Blocks and bars.
        '▏' | '▎' | '▍' | '▌' | '▐' | '▕' => "|",
        '█' | '▉' | '▊' | '▋' | '▓' | '▒' => "#",
        '░' => ":",
        '▀' | '▔' => "\"",
        '▄' | '▁' | '▂' | '▃' => "_",
        '▅' | '▆' | '▇' => "#",
        '▬' => "=",
        // Dots, marks and status.
        '●' | '•' | '◆' | '◉' | '⬤' => "*",
        '○' | '◌' | '◇' | '◯' | '◦' => "o",
        '·' | '⋅' | '∙' => ".",
        '…' => ".",
        '✓' | '✔' => "v",
        '✗' | '✘' | '×' | '✕' => "x",
        '⚠' | '❗' => "!",
        '⊘' => "/",
        '↷' | '⟳' | '↻' => "@",
        '▦' | '▣' | '▤' | '▥' | '▧' | '▨' | '▩' => "#",
        '≡' | '☰' => "=",
        '⌂' => "^",
        '⤢' => "^",
        '≥' => ">",
        '≤' => "<",
        '◈' => "*",
        // Arrows and pointers.
        '▶' | '▸' | '►' | '→' | '⟶' | '➜' | '›' | '»' => ">",
        '◀' | '◂' | '◄' | '←' | '⟵' | '‹' | '«' => "<",
        '▲' | '▴' | '↑' | '⇡' | '△' => "^",
        '▼' | '▾' | '↓' | '⇣' | '▽' | '⌄' => "v",
        '⇄' | '↔' => "=",
        // Braille (graph edges, spinners): by how many dots are raised.
        '\u{2800}' => " ",
        '\u{2801}'..='\u{28ff}' => match (c as u32 - 0x2800).count_ones() {
            1 | 2 => ".",
            3..=5 => ":",
            _ => "#",
        },
        // Anything else that is one cell wide.
        _ => "?",
    })
}
