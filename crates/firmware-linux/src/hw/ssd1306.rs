//! SSD1306 command decoder and GDDRAM.
//!
//! It implements what `longfred_ui::panel::ssd13xx` and `I2cPanel` send:
//! horizontal addressing with a column/page window, display on/off, the
//! segment and COM direction. Anything else is counted and logged, so a
//! driver change that the model does not know about shows up as a warning
//! rather than as a silent wrong picture.

/// Panel size of the glass.
pub const WIDTH: usize = 128;
const MAX_HEIGHT: usize = 64;

/// 7-bit address with SA0 low (`/EPD_DC` is low on the LongFred boards).
pub const ADDR: u8 = 0x3C;

const PAGES: usize = MAX_HEIGHT / 8;

/// What the user sees on the glass.
#[derive(Clone, PartialEq, Eq)]
pub struct Glass {
    pub height: usize,
    lit: [bool; WIDTH * MAX_HEIGHT],
}

impl Glass {
    pub fn lit(&self, x: usize, y: usize) -> bool {
        x < WIDTH && y < self.height && self.lit[y * WIDTH + x]
    }
}

/// Scan directions: `true` = A1 / C8, the picture as held.
#[derive(Clone, Copy)]
struct Scan {
    /// A1: column 0 is at the left edge.
    seg_remap: bool,
    /// C8: page 0 is at the top.
    com_remap: bool,
}

/// Parameter bytes still expected by the last command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    /// `n` more bytes of command `cmd`, already collected in `args`.
    Args {
        cmd: u8,
        left: u8,
    },
}

pub struct Ssd1306 {
    gddram: [u8; WIDTH * PAGES],
    on: bool,
    all_on: bool,
    inverted: bool,
    scan: Scan,
    multiplex: u8,
    /// 0 = horizontal, 1 = vertical, 2 = page.
    mode: u8,
    col_window: (u8, u8),
    page_window: (u8, u8),
    col: u8,
    page: u8,
    pending: Pending,
    args: [u8; 2],
    got: u8,
    /// Commands or modes the model does not implement.
    pub unsupported: u32,
}

impl Ssd1306 {
    /// State after reset: display off, all RAM zero, horizontal window full.
    pub const fn new() -> Self {
        Self {
            gddram: [0; WIDTH * PAGES],
            on: false,
            all_on: false,
            inverted: false,
            scan: Scan {
                seg_remap: false,
                com_remap: false,
            },
            multiplex: 63,
            mode: 2,
            col_window: (0, 127),
            page_window: (0, 7),
            col: 0,
            page: 0,
            pending: Pending::None,
            args: [0; 2],
            got: 0,
            unsupported: 0,
        }
    }

    /// One I²C write: control byte, then commands (`0x00`) or data (`0x40`).
    pub fn write(&mut self, bytes: &[u8]) {
        let Some((&control, rest)) = bytes.split_first() else {
            return;
        };
        if control & 0x40 != 0 {
            for &b in rest {
                self.data(b);
            }
        } else {
            for &b in rest {
                self.command(b);
            }
        }
    }

    fn data(&mut self, byte: u8) {
        if self.mode != 0 {
            self.unsupported += 1;
            log::warn!("ssd1306: data written in addressing mode {}", self.mode);
            return;
        }
        let idx = usize::from(self.page) * WIDTH + usize::from(self.col);
        if let Some(cell) = self.gddram.get_mut(idx) {
            *cell = byte;
        }
        if self.col >= self.col_window.1 {
            self.col = self.col_window.0;
            self.page = if self.page >= self.page_window.1 {
                self.page_window.0
            } else {
                self.page + 1
            };
        } else {
            self.col += 1;
        }
    }

    /// Parameter count of a command, `None` for an unknown one.
    const fn arg_count(cmd: u8) -> Option<u8> {
        match cmd {
            0x20 | 0x81 | 0x8D | 0xA8 | 0xD3 | 0xD5 | 0xD9 | 0xDA | 0xDB => Some(1),
            0x21 | 0x22 => Some(2),
            0xA0 | 0xA1 | 0xA4..=0xA7 | 0xAE | 0xAF | 0xC0 | 0xC8 | 0x2E | 0x40..=0x7F => Some(0),
            _ => None,
        }
    }

    fn command(&mut self, byte: u8) {
        if let Pending::Args { cmd, left } = self.pending {
            self.args[usize::from(self.got)] = byte;
            self.got += 1;
            if left == 1 {
                self.pending = Pending::None;
                self.finish(cmd);
            } else {
                self.pending = Pending::Args {
                    cmd,
                    left: left - 1,
                };
            }
            return;
        }
        match Self::arg_count(byte) {
            Some(0) => self.finish(byte),
            Some(n) => {
                self.got = 0;
                self.pending = Pending::Args { cmd: byte, left: n };
            }
            None => {
                self.unsupported += 1;
                log::warn!("ssd1306: unknown command {byte:#04x}");
            }
        }
    }

    fn finish(&mut self, cmd: u8) {
        let [a, b] = self.args;
        match cmd {
            0xAE => self.on = false,
            0xAF => self.on = true,
            0xA4 => self.all_on = false,
            0xA5 => self.all_on = true,
            0xA6 => self.inverted = false,
            0xA7 => self.inverted = true,
            0xA0 => self.scan.seg_remap = false,
            0xA1 => self.scan.seg_remap = true,
            0xC0 => self.scan.com_remap = false,
            0xC8 => self.scan.com_remap = true,
            0xA8 => self.multiplex = a & 0x3F,
            0x20 => self.mode = a & 3,
            0x21 => {
                self.col_window = (a & 0x7F, b & 0x7F);
                self.col = self.col_window.0;
            }
            0x22 => {
                self.page_window = (a & 7, b & 7);
                self.page = self.page_window.0;
            }
            // Display offset and start line: the driver leaves both at 0.
            0xD3 if a != 0 => self.not_modelled("display offset"),
            0x40..=0x7F if cmd != 0x40 => self.not_modelled("start line"),
            // Contrast, charge pump, clock, pre-charge, COM pins, VCOMH and
            // scroll off do not change the picture the model shows.
            _ => {}
        }
    }

    fn not_modelled(&mut self, what: &str) {
        self.unsupported += 1;
        log::warn!("ssd1306: {what} is not modelled");
    }

    /// The picture on the glass.
    pub fn glass(&self) -> Glass {
        let height = usize::from(self.multiplex) + 1;
        let mut lit = [false; WIDTH * MAX_HEIGHT];
        if self.on {
            for row in 0..height {
                for col in 0..WIDTH {
                    let ram = self.gddram[(row / 8) * WIDTH + col] & (1 << (row % 8)) != 0;
                    let pixel = (ram != self.inverted) || self.all_on;
                    // A0 / C0 put the picture upside down on this glass.
                    let x = if self.scan.seg_remap {
                        col
                    } else {
                        WIDTH - 1 - col
                    };
                    let y = if self.scan.com_remap {
                        row
                    } else {
                        height - 1 - row
                    };
                    lit[y * WIDTH + x] = pixel;
                }
            }
        }
        Glass { height, lit }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(chip: &mut Ssd1306, bytes: &[u8]) {
        let mut v = vec![0x00];
        v.extend_from_slice(bytes);
        chip.write(&v);
    }

    fn data(chip: &mut Ssd1306, bytes: &[u8]) {
        let mut v = vec![0x40];
        v.extend_from_slice(bytes);
        chip.write(&v);
    }

    /// Display on, A1 / C8, 64 rows, horizontal addressing, full window.
    fn upright() -> Ssd1306 {
        let mut chip = Ssd1306::new();
        commands(
            &mut chip,
            &[
                0xAE, 0xA8, 63, 0x20, 0x00, 0xA1, 0xC8, 0x21, 0, 127, 0x22, 0, 7, 0xAF,
            ],
        );
        chip
    }

    #[test]
    fn a_byte_is_eight_pixels_of_a_column_lsb_on_top() {
        let mut chip = upright();
        // Page 1, column 5: rows 8 and 10.
        commands(&mut chip, &[0x21, 5, 127, 0x22, 1, 7]);
        data(&mut chip, &[0b101]);
        let g = chip.glass();
        assert!(g.lit(5, 8) && g.lit(5, 10));
        assert!(!g.lit(5, 9) && !g.lit(4, 8) && !g.lit(6, 8));
        assert_eq!(chip.unsupported, 0);
    }

    #[test]
    fn data_wraps_inside_the_window_and_advances_the_page() {
        let mut chip = upright();
        commands(&mut chip, &[0x21, 10, 11, 0x22, 2, 3]);
        // Columns 10, 11 of page 2, then 10, 11 of page 3, then page 2 again.
        data(&mut chip, &[1, 1, 1, 1, 1]);
        let g = chip.glass();
        assert!(g.lit(10, 16) && g.lit(11, 16) && g.lit(10, 24) && g.lit(11, 24));
        assert!(!g.lit(12, 16) && !g.lit(10, 32));
    }

    #[test]
    fn a0_c0_turn_the_picture_upside_down() {
        let mut chip = upright();
        data(&mut chip, &[0x01]); // column 0, row 0
        assert!(chip.glass().lit(0, 0));
        commands(&mut chip, &[0xA0, 0xC0]);
        let g = chip.glass();
        assert!(g.lit(127, 63), "both axes flipped");
        assert!(!g.lit(0, 0));
        commands(&mut chip, &[0xA1]);
        assert!(chip.glass().lit(0, 63), "only the rows flipped");
    }

    #[test]
    fn display_off_blanks_the_glass_and_keeps_the_ram() {
        let mut chip = upright();
        data(&mut chip, &[0xFF]);
        assert!(chip.glass().lit(0, 3));
        commands(&mut chip, &[0xAE]);
        let g = chip.glass();
        assert!((0..8).all(|y| !g.lit(0, y)));
        commands(&mut chip, &[0xAF]);
        assert!(chip.glass().lit(0, 3));
    }

    #[test]
    fn it_is_off_after_reset() {
        let mut chip = Ssd1306::new();
        data(&mut chip, &[0xFF]);
        assert!(!chip.glass().lit(0, 0));
    }

    #[test]
    fn a_32_row_panel_flips_within_its_height() {
        let mut chip = Ssd1306::new();
        commands(&mut chip, &[0xA8, 31, 0x20, 0x00, 0xA0, 0xC0, 0xAF]);
        data(&mut chip, &[0x01]);
        let g = chip.glass();
        assert_eq!(g.height, 32);
        assert!(g.lit(127, 31));
    }

    #[test]
    fn commands_with_parameters_do_not_leak_into_the_next_command() {
        let mut chip = Ssd1306::new();
        // 0x81 takes one byte: 0xAF is its argument, not display-on.
        commands(&mut chip, &[0x20, 0x00, 0x81, 0xAF]);
        data(&mut chip, &[0xFF]);
        assert!(!chip.glass().lit(127, 63), "still off");
        assert_eq!(chip.unsupported, 0);
    }

    #[test]
    fn unknown_commands_are_counted() {
        let mut chip = Ssd1306::new();
        commands(&mut chip, &[0xE3, 0x26]);
        assert_eq!(chip.unsupported, 2);
    }
}
