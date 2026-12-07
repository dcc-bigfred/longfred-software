//! The modelled board: chips on the I²C bus and the wires between them.
//!
//! Everything the window, the script and the embassy tasks share sits in one
//! [`Hw`]. A single lock covers the chips because a read of one expander
//! depends on what the other one drives (the J6 common probe).

pub mod i2c;
pub mod pin;
pub mod sgm41511;
pub mod ssd1306;
pub mod tca9555;
pub mod wiring;

use std::sync::Mutex;

use embedded_hal_async::i2c::Operation;

use crate::controls::{Control, Lever};
use pin::Line;
use sgm41511::Sgm41511;
use ssd1306::{Glass, Ssd1306};
use tca9555::Tca9555;
use wiring::{Revision, Wiring};

/// I²C addresses of U5 and U6.
const EXPANDERS: [u8; 2] = [0x20, 0x21];

struct Chips {
    expanders: [Tca9555; 2],
    wiring: Wiring,
    oled: Ssd1306,
    charger: Sgm41511,
    usb: bool,
    /// Charge in percent; 100 means the charger reports "done".
    battery: u8,
    /// The expanders and the SGM41511 are fitted. MarkWTech has neither: its
    /// buttons are on MCU pins and its charger has no bus.
    fitted: bool,
}

impl Chips {
    /// Voltage of every expander pin.
    fn levels(&self) -> [u16; 2] {
        self.wiring
            .levels(self.expanders.each_ref().map(Tca9555::drives_low))
    }

    /// `/MCP_INTA` is pulled low by either expander.
    fn int(&self) -> bool {
        if !self.fitted {
            return false;
        }
        let levels = self.levels();
        self.expanders
            .iter()
            .zip(levels)
            .any(|(chip, l)| chip.int(l))
    }

    fn transaction(&mut self, addr: u8, ops: &mut [Operation<'_>]) -> bool {
        if !self.fitted && addr != ssd1306::ADDR {
            return false;
        }
        if let Some(n) = EXPANDERS.iter().position(|&a| a == addr) {
            for op in ops {
                match op {
                    Operation::Write(bytes) => {
                        self.expanders[n].write(bytes);
                    }
                    Operation::Read(buf) => {
                        let levels = self.levels()[n];
                        self.expanders[n].read(buf, levels);
                    }
                }
            }
            return true;
        }
        match addr {
            ssd1306::ADDR => {
                for op in ops {
                    match op {
                        Operation::Write(bytes) => self.oled.write(bytes),
                        // The panel has no read-back on this bus.
                        Operation::Read(buf) => buf.fill(0xFF),
                    }
                }
            }
            sgm41511::ADDR => {
                let inputs = sgm41511::Inputs {
                    usb: self.usb,
                    battery_full: self.battery >= 100,
                };
                for op in ops {
                    match op {
                        Operation::Write(bytes) => self.charger.write(bytes),
                        Operation::Read(buf) => self.charger.read(buf, inputs),
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

pub struct Hw {
    chips: Mutex<Chips>,
    /// `/SW_ESTOP`: its own MCU pin, in parallel with U5.P04.
    pub estop: Line,
    /// Encoder push (GPIO0).
    pub encoder_button: Line,
    /// `/MCP_INTA`: both expanders, open drain, pulled up.
    pub expander_int: Line,
}

impl Hw {
    pub fn new(revision: Revision, usb: bool, battery: u8) -> Self {
        Self::build(revision, true, usb, battery)
    }

    /// A board with only the OLED on the bus.
    pub fn without_expanders(usb: bool, battery: u8) -> Self {
        Self::build(Revision::Rev1, false, usb, battery)
    }

    fn build(revision: Revision, fitted: bool, usb: bool, battery: u8) -> Self {
        Self {
            chips: Mutex::new(Chips {
                expanders: [Tca9555::new(), Tca9555::new()],
                wiring: Wiring::new(revision),
                oled: Ssd1306::new(),
                charger: Sgm41511::new(),
                usb,
                battery,
                fitted,
            }),
            estop: Line::new(true),
            encoder_button: Line::new(true),
            expander_int: Line::new(true),
        }
    }

    /// Run `f` on the chips and publish INT before the lock is released, so
    /// two threads cannot publish it out of order. Setting a line wakes tasks
    /// but does not run them.
    fn chips<R>(&self, f: impl FnOnce(&mut Chips) -> R) -> R {
        let mut chips = self
            .chips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let r = f(&mut chips);
        self.expander_int.set(!chips.int());
        r
    }

    /// One I²C transaction; `false` = nobody answered at `addr`.
    pub fn i2c(&self, addr: u8, ops: &mut [Operation<'_>]) -> bool {
        self.chips(|c| c.transaction(addr, ops))
    }

    pub fn set_contact(&self, control: Control, pressed: bool) {
        self.chips(|c| {
            c.wiring.set(control, pressed);
        });
    }

    pub fn set_lever(&self, lever: Lever) {
        self.chips(|c| {
            c.wiring.set_lever(lever);
        });
    }

    pub fn set_usb(&self, plugged: bool) {
        self.chips(|c| c.usb = plugged);
    }

    pub fn usb(&self) -> bool {
        self.chips(|c| c.usb)
    }

    pub fn battery(&self) -> u8 {
        self.chips(|c| c.battery)
    }

    /// The picture on the glass.
    pub fn glass(&self) -> Glass {
        self.chips(|c| c.oled.glass())
    }

    /// Commands the OLED model did not understand.
    #[cfg(test)]
    pub fn oled_unsupported(&self) -> u32 {
        self.chips(|c| c.oled.unsupported)
    }

    /// The state of the charge LED (D3), as the charger reports it.
    pub fn charge_led(&self) -> sgm41511::ChargeLed {
        self.chips(|c| {
            c.charger.led(sgm41511::Inputs {
                usb: c.usb,
                battery_full: c.battery >= 100,
            })
        })
    }

    pub fn lever(&self) -> Lever {
        self.chips(|c| c.wiring.lever())
    }
}
