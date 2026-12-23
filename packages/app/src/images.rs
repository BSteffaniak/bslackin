//! Thumbnails of images in messages.

use std::collections::BTreeMap;
use std::sync::Arc;

use bmux_tui::geometry::Rect;
use bmux_tui::image::{
    ImageContribution, ImageFit, ImageKey, ImageLifecycle, ImagePayload, ImagePixelFormat,
    ImagePlacement,
};
use bmux_tui::paint::{LocalRect, PaintCx};
use bmux_tui::style::{Color, Style};

use crate::ui;

/// Largest picture, in cells.
const MAX_COLUMNS: u16 = 44;
const MAX_ROWS: u16 = 12;
/// Pixels a cell stands for when sizing.
const CELL: (u32, u32) = (9, 18);
/// Pictures kept.
const KEEP: usize = 64;
/// Largest side decoded.
const MAX_SIDE: u32 = 2048;

/// A picture's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picture {
    /// Being fetched.
    Loading,
    /// Decoded, RGBA.
    Ready {
        /// Pixels.
        bytes: Arc<[u8]>,
        /// Width.
        width: u32,
        /// Height.
        height: u32,
    },
    /// Not available.
    Failed,
}

impl Picture {
    /// Decode an image file.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Self {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format();
        let decoded = reader.ok().and_then(|mut reader| {
            reader.limits(limits);
            reader.decode().ok()
        });
        decoded.map_or(Self::Failed, |decoded| {
            let pixels = decoded.into_rgba8();
            let (width, height) = pixels.dimensions();
            Self::Ready {
                bytes: pixels.into_raw().into(),
                width,
                height,
            }
        })
    }

    /// The cells it fills, within `columns`.
    #[must_use]
    pub fn cells(&self, columns: u16) -> Option<(u16, u16)> {
        let Self::Ready { width, height, .. } = self else {
            return None;
        };
        if *width == 0 || *height == 0 {
            return None;
        }
        let limit_w = u32::from(columns.min(MAX_COLUMNS)) * CELL.0;
        let limit_h = u32::from(MAX_ROWS) * CELL.1;
        // Scale down to fit, never up: compare as fractions.
        let (mut w, mut h) = (*width, *height);
        if w > limit_w {
            h = (h * limit_w / w).max(1);
            w = limit_w;
        }
        if h > limit_h {
            w = (w * limit_h / h).max(1);
            h = limit_h;
        }
        let cells = |pixels: u32, cell: u32| u16::try_from(pixels.div_ceil(cell)).unwrap_or(1);
        Some((cells(w, CELL.0).max(1), cells(h, CELL.1).max(1)))
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let Self::Ready { bytes, width, .. } = self else {
            return [0; 4];
        };
        let at = usize::try_from((u64::from(y) * u64::from(*width) + u64::from(x)) * 4)
            .unwrap_or(usize::MAX);
        bytes
            .get(at..at.saturating_add(4))
            .and_then(|p| p.try_into().ok())
            .unwrap_or([0; 4])
    }
}

/// The pictures fetched so far, by URL.
#[derive(Debug, Default)]
pub struct Images {
    pictures: BTreeMap<String, Picture>,
    order: Vec<String>,
    /// The terminal draws images; otherwise colored half blocks stand in.
    pub native: bool,
}

impl Images {
    /// A picture's state.
    #[must_use]
    pub fn get(&self, url: &str) -> Option<&Picture> {
        self.pictures.get(url)
    }

    /// Record a picture, forgetting the oldest ones.
    pub fn set(&mut self, url: &str, picture: Picture) {
        if self.pictures.insert(url.to_owned(), picture).is_none() {
            self.order.push(url.to_owned());
        }
        while self.order.len() > KEEP {
            self.pictures.remove(&self.order.remove(0));
        }
    }

    /// Paint a picture into `area` (which may start above or end below
    /// `clip`).
    pub fn paint(&self, cx: &mut PaintCx<'_, '_>, url: &str, slot: Slot, clip: Rect, back: Color) {
        let Some(
            picture @ Picture::Ready {
                bytes,
                width,
                height,
            },
        ) = self.get(url)
        else {
            return;
        };
        let first = u16::try_from(i32::from(clip.y) - slot.y).unwrap_or(0);
        let top = u16::try_from(slot.y.max(i32::from(clip.y))).unwrap_or(0);
        let bottom = u16::try_from(slot.y + i32::from(slot.height)).unwrap_or(0);
        let visible = Rect::new(
            slot.x,
            top,
            slot.width.min(clip.right().saturating_sub(slot.x)),
            bottom.min(clip.bottom()).saturating_sub(top),
        );
        if visible.width == 0 || visible.height == 0 {
            return;
        }
        // Protocols cannot start above the view, so a picture cut at the top
        // is drawn with blocks until it is whole.
        if self.native && first == 0 {
            let destination = Rect::new(slot.x, top, slot.width, slot.height);
            cx.push_image(ImageContribution::Present(ImagePlacement {
                key: ImageKey::new(format!("bslackin.{url}")),
                payload: ImagePayload::Pixels {
                    bytes: Arc::clone(bytes),
                    width: *width,
                    height: *height,
                    format: ImagePixelFormat::Rgba8,
                },
                destination,
                fit: ImageFit::Contain,
                allocation: None,
                clip: visible,
                lifecycle: ImageLifecycle::Frame,
                z: 0,
            }));
            return;
        }
        let base = match back {
            Color::Rgb(r, g, b) => [r, g, b],
            _ => [0; 3],
        };
        let sample = |column: u16, half: u16| {
            let across = (u32::from(column) * 2 + 1) * width / (u32::from(slot.width) * 2);
            let down = (u32::from(half) * 2 + 1) * height / (u32::from(slot.height) * 4);
            let [r, g, b, a] = picture.pixel(across.min(width - 1), down.min(height - 1));
            let mix = |over: u8, under: u8| {
                let a = u16::from(a);
                u8::try_from((u16::from(over) * a + u16::from(under) * (255 - a)) / 255)
                    .unwrap_or(u8::MAX)
            };
            Color::Rgb(mix(r, base[0]), mix(g, base[1]), mix(b, base[2]))
        };
        for row in 0..visible.height {
            for column in 0..visible.width {
                let half = (first + row) * 2;
                let style = Style::new()
                    .fg(sample(column, half))
                    .bg(sample(column, half + 1));
                ui::put_str(cx, visible.x + column, top + row, 1, "▀", style);
            }
        }
    }
}

/// Where a picture goes; `y` may be above the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    /// Column.
    pub x: u16,
    /// Row of its top.
    pub y: i32,
    /// Columns.
    pub width: u16,
    /// Rows.
    pub height: u16,
}

/// Hide images under an overlay.
pub fn occlude(cx: &mut PaintCx<'_, '_>, area: Rect) {
    cx.occlude_images(LocalRect::terminal(area));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_proportions() {
        let picture = |width, height| Picture::Ready {
            bytes: Vec::new().into(),
            width,
            height,
        };
        assert_eq!(picture(360, 180).cells(80), Some((40, 10)));
        assert_eq!(picture(360, 180).cells(20), Some((20, 5)));
        assert_eq!(picture(90, 1800).cells(80), Some((2, 12)));
        assert_eq!(picture(9, 18).cells(80), Some((1, 1)));
        assert_eq!(Picture::Failed.cells(80), None);
        assert_eq!(Picture::decode(b"not an image"), Picture::Failed);
    }
}
