//! 1-bpp OLED framebuffer and SSD1306/SSD1315 command encoding (no I/O).
//!
//! Firmware draws with embedded-graphics into [`Framebuffer`] and sends the
//! dirty window with the bytes from [`ssd13xx`] over I²C or SPI (plan v1b §6.5).
//! [`ssd13xx::PanelProfile::Classic`] matches the `ssd1306` crate 0.10 byte for
//! byte (MarkWTech); [`ssd13xx::PanelProfile::InternalPump`] is the setting for
//! the bare J10 glass of LongFred v1a / v1b (`v1a/oled.md` §5).

use embedded_graphics_core::Pixel;
use embedded_graphics_core::draw_target::DrawTarget;
use embedded_graphics_core::geometry::{OriginDimensions, Size};
use embedded_graphics_core::pixelcolor::BinaryColor;

/// Panel width in pixels (all supported panels).
pub const WIDTH: usize = 128;
/// Largest supported height.
pub const MAX_HEIGHT: usize = 64;
/// Bytes of the largest frame.
pub const MAX_BYTES: usize = WIDTH * MAX_HEIGHT / 8;

const WIDTH_U32: u32 = 128;
const LAST_COL: u8 = 127;
const MAX_HEIGHT_U16: u16 = 64;

/// `(page, column)` of byte `i` in the frame (always fits: `i < MAX_BYTES`).
fn page_col(i: usize) -> (u8, u8) {
    let page = u8::try_from(i / WIDTH).unwrap_or(u8::MAX);
    let col = u8::try_from(i % WIDTH).unwrap_or(LAST_COL);
    (page, col)
}

/// Columns `col0..=col1` of pages `page0..=page1` changed since the last flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// First column.
    pub col0: u8,
    /// Last column (inclusive).
    pub col1: u8,
    /// First page (8-pixel row).
    pub page0: u8,
    /// Last page (inclusive).
    pub page1: u8,
}

/// Page-major 1-bpp frame (SSD1306 GDDRAM layout: byte = 8 vertical pixels).
pub struct Framebuffer {
    buf: [u8; MAX_BYTES],
    height: u8,
    dirty: Option<Window>,
}

impl Framebuffer {
    /// Blank frame of `height` (32 or 64; other values clamp to 8..=64, multiple of 8).
    #[must_use]
    pub fn new(height: u16) -> Self {
        let h = u8::try_from(height.clamp(8, MAX_HEIGHT_U16) / 8 * 8).unwrap_or(64);
        Self {
            buf: [0; MAX_BYTES],
            height: h,
            dirty: None,
        }
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u8 {
        self.height
    }

    fn pages(&self) -> u8 {
        self.height / 8
    }

    /// Set or clear one pixel; out-of-range coordinates are ignored.
    pub fn set_pixel(&mut self, x: u32, y: u32, on: bool) {
        if x >= WIDTH_U32 || y >= u32::from(self.height) {
            return;
        }
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        let idx = (y / 8) * WIDTH + x;
        let mask = 1u8 << (y % 8);
        let old = self.buf[idx];
        let new = if on { old | mask } else { old & !mask };
        if new != old {
            self.buf[idx] = new;
            let (page, col) = page_col(idx);
            self.mark(col, page);
        }
    }

    /// Pixel state.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> bool {
        if x >= WIDTH_U32 || y >= u32::from(self.height) {
            return false;
        }
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return false;
        };
        self.buf[(y / 8) * WIDTH + x] & (1 << (y % 8)) != 0
    }

    /// Clear every pixel (only set pixels become dirty).
    pub fn clear_buffer(&mut self) {
        let used = usize::from(self.pages()) * WIDTH;
        for i in 0..used {
            if self.buf[i] != 0 {
                self.buf[i] = 0;
                let (page, col) = page_col(i);
                self.mark(col, page);
            }
        }
    }

    /// Mark the whole frame dirty (after a panel re-init).
    pub fn mark_all_dirty(&mut self) {
        self.dirty = Some(Window {
            col0: 0,
            col1: LAST_COL,
            page0: 0,
            page1: self.pages() - 1,
        });
    }

    /// Take the dirty window (`None` when nothing changed).
    pub fn take_dirty(&mut self) -> Option<Window> {
        self.dirty.take()
    }

    /// Bytes of `page` for columns `col0..=col1`.
    #[must_use]
    pub fn page_bytes(&self, page: u8, col0: u8, col1: u8) -> &[u8] {
        let start = usize::from(page) * WIDTH + usize::from(col0);
        let end = usize::from(page) * WIDTH + usize::from(col1) + 1;
        self.buf.get(start..end).unwrap_or(&[])
    }

    fn mark(&mut self, col: u8, page: u8) {
        self.dirty = Some(match self.dirty {
            Some(w) => Window {
                col0: w.col0.min(col),
                col1: w.col1.max(col),
                page0: w.page0.min(page),
                page1: w.page1.max(page),
            },
            None => Window {
                col0: col,
                col1: col,
                page0: page,
                page1: page,
            },
        });
    }
}

impl OriginDimensions for Framebuffer {
    fn size(&self) -> Size {
        Size::new(WIDTH_U32, u32::from(self.height))
    }
}

impl DrawTarget for Framebuffer {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, c) in pixels {
            if let (Ok(x), Ok(y)) = (u32::try_from(p.x), u32::try_from(p.y)) {
                self.set_pixel(x, y, c.is_on());
            }
        }
        Ok(())
    }
}

/// SSD1306 / SSD1315 command bytes.
pub mod ssd13xx {
    use super::Window;

    /// Command bytes of one init sequence.
    pub type Commands = heapless::Vec<u8, 32>;

    /// Pre-charge and contrast of the panel glass.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PanelProfile {
        /// Modules with their own settings tuned for the `ssd1306` crate
        /// (pre-charge `0x21`, contrast `0x5F`).
        Classic,
        /// Bare glass on the internal charge pump (pre-charge `0xF1`,
        /// contrast `0xCF`, `v1a/oled.md` §5).
        InternalPump,
    }

    impl PanelProfile {
        const fn precharge_contrast(self) -> (u8, u8) {
            match self {
                Self::Classic => (0x21, 0x5F),
                Self::InternalPump => (0xF1, 0xCF),
            }
        }
    }

    /// Init sequence for a 128×`height` panel with internal charge pump,
    /// horizontal addressing, panel on at the end. `rotate_180` flips segment
    /// and COM direction (Waveshare module mounted the other way, §6.5).
    #[must_use]
    pub fn init_sequence(height: u8, rotate_180: bool, profile: PanelProfile) -> Commands {
        let (precharge, contrast) = profile.precharge_contrast();
        let mut c = Commands::new();
        let com_pins = if height > 32 { 0x12 } else { 0x02 };
        let (seg, com) = if rotate_180 {
            (0xA0, 0xC0)
        } else {
            (0xA1, 0xC8)
        };
        let bytes: [u8; 26] = [
            0xAE, // display off
            0xD5,
            0x80, // clock div
            0xA8,
            height.saturating_sub(1), // multiplex
            0xD3,
            0x00, // display offset
            0x40, // start line 0
            0x8D,
            0x14, // charge pump on
            0x20,
            0x00, // horizontal addressing
            0xDA,
            com_pins, // COM pins
            seg,
            com, // rotation
            0xD9,
            precharge,
            0x81,
            contrast,
            0xDB,
            0x40, // VCOMH deselect: auto
            0xA4, // resume RAM content
            0xA6, // normal (not inverted)
            0x2E, // scroll off
            0xAF, // display on
        ];
        let _ = c.extend_from_slice(&bytes);
        c
    }

    /// Column/page window for a GDDRAM write.
    #[must_use]
    pub fn window(w: Window) -> [u8; 6] {
        [0x21, w.col0, w.col1, 0x22, w.page0, w.page1]
    }

    /// Display on / off.
    #[must_use]
    pub const fn display_on(on: bool) -> u8 {
        if on { 0xAF } else { 0xAE }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_matches_ssd1306_crate() {
        use ssd13xx::PanelProfile::{Classic, InternalPump};
        let s = ssd13xx::init_sequence(64, false, Classic);
        assert_eq!(
            &s[..],
            &[
                0xAE, 0xD5, 0x80, 0xA8, 0x3F, 0xD3, 0x00, 0x40, 0x8D, 0x14, 0x20, 0x00, 0xDA, 0x12,
                0xA1, 0xC8, 0xD9, 0x21, 0x81, 0x5F, 0xDB, 0x40, 0xA4, 0xA6, 0x2E, 0xAF
            ]
        );
        let s32 = ssd13xx::init_sequence(32, false, Classic);
        assert_eq!(s32[4], 0x1F);
        assert_eq!(s32[13], 0x02);
        let r = ssd13xx::init_sequence(64, true, Classic);
        assert_eq!((r[14], r[15]), (0xA0, 0xC0));
        let p = ssd13xx::init_sequence(64, false, InternalPump);
        assert_eq!(&p[16..20], &[0xD9, 0xF1, 0x81, 0xCF]);
        assert_eq!(p.len(), s.len());
    }

    #[test]
    fn pixels_and_dirty_window() {
        let mut fb = Framebuffer::new(64);
        assert_eq!(fb.take_dirty(), None);
        fb.set_pixel(3, 9, true);
        fb.set_pixel(120, 40, true);
        fb.set_pixel(500, 9, true); // ignored
        assert!(fb.pixel(3, 9));
        assert_eq!(fb.page_bytes(1, 3, 3), &[0b10]);
        assert_eq!(
            fb.take_dirty(),
            Some(Window {
                col0: 3,
                col1: 120,
                page0: 1,
                page1: 5
            })
        );
        // Setting an already-set pixel is not a change.
        fb.set_pixel(3, 9, true);
        assert_eq!(fb.take_dirty(), None);
        fb.clear_buffer();
        assert_eq!(
            fb.take_dirty(),
            Some(Window {
                col0: 3,
                col1: 120,
                page0: 1,
                page1: 5
            })
        );
        assert!(!fb.pixel(3, 9));
    }

    #[test]
    fn height_32_clips_and_full_dirty() {
        let mut fb = Framebuffer::new(32);
        fb.set_pixel(0, 40, true);
        assert_eq!(fb.take_dirty(), None);
        fb.mark_all_dirty();
        assert_eq!(
            fb.take_dirty(),
            Some(Window {
                col0: 0,
                col1: 127,
                page0: 0,
                page1: 3
            })
        );
    }

    #[test]
    fn draw_target_size() {
        let fb = Framebuffer::new(64);
        assert_eq!(fb.size(), Size::new(128, 64));
    }
}
