//! SGM41511 charger (U3, I²C 0x6B).
//!
//! Registers hold the power-on values of the BQ25601 map the chip is
//! compatible with (`longfred_app::power::charger` documents the layout), so
//! a contract that was not applied shows up as a read-back mismatch. REG08
//! follows the USB and battery state and REG09 (faults) reads 0. The watchdog is
//! not modelled: the driver switches it off in its contract.

pub const ADDR: u8 = 0x6B;

const REGS: usize = 0x0C;
const REG01: usize = 0x01;
const REG08: usize = 0x08;

/// Power-on values: the 40 s watchdog on, 2040 mA, 4.208 V.
const RESET: [u8; REGS] = [
    0x17, 0x1A, 0xA2, 0x22, 0x58, 0x9F, 0x66, 0x4C, 0x00, 0x00, 0x00, 0x00,
];

const WD_RST: u8 = 0x40;
const CHG_CONFIG: u8 = 0x10;

/// What the charger senses.
#[derive(Clone, Copy)]
pub struct Inputs {
    /// VBUS present.
    pub usb: bool,
    /// The cell has reached its termination voltage.
    pub battery_full: bool,
}

/// The charge LED, D3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargeLed {
    Off,
    Charging,
    Full,
}

pub struct Sgm41511 {
    regs: [u8; REGS],
    pointer: usize,
}

impl Sgm41511 {
    pub const fn new() -> Self {
        Self {
            regs: RESET,
            pointer: 0,
        }
    }

    /// One write: register address, then data for it and the registers after.
    pub fn write(&mut self, bytes: &[u8]) {
        let Some((&reg, data)) = bytes.split_first() else {
            return;
        };
        self.pointer = usize::from(reg);
        for &b in data {
            if let Some(cell) = self.regs.get_mut(self.pointer) {
                // REG08 / REG09 are status; WD_RST reads back as 0.
                if self.pointer < REG08 {
                    *cell = if self.pointer == REG01 {
                        b & !WD_RST
                    } else {
                        b
                    };
                }
            }
            self.pointer += 1;
        }
    }

    /// REG08: `VBUS_STAT`, `CHRG_STAT`, `PG_STAT`.
    fn status(&self, inp: Inputs) -> u8 {
        if !inp.usb {
            return 0;
        }
        let charging_on = self.regs[REG01] & CHG_CONFIG != 0;
        let chrg_stat = match (charging_on, inp.battery_full) {
            (false, _) => 0b00,
            (true, false) => 0b10,
            (true, true) => 0b11,
        };
        // 001 = USB host (SDP), power good.
        (0b001 << 5) | (chrg_stat << 3) | 0b100
    }

    /// What D3 shows: red while charging, green when charging has finished
    /// with USB present, dark without charging.
    pub fn led(&self, inp: Inputs) -> ChargeLed {
        match (self.status(inp) >> 3) & 0b11 {
            0b10 => ChargeLed::Charging,
            0b11 => ChargeLed::Full,
            _ => ChargeLed::Off,
        }
    }

    pub fn read(&mut self, buf: &mut [u8], inp: Inputs) {
        for b in buf {
            *b = match self.pointer {
                REG08 => self.status(inp),
                p => self.regs.get(p).copied().unwrap_or(0),
            };
            self.pointer += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNPLUGGED: Inputs = Inputs {
        usb: false,
        battery_full: false,
    };

    fn read(c: &mut Sgm41511, reg: u8, n: usize, inp: Inputs) -> Vec<u8> {
        let mut v = vec![0; n];
        c.write(&[reg]);
        c.read(&mut v, inp);
        v
    }

    #[test]
    fn power_on_values_and_masked_writes() {
        let mut c = Sgm41511::new();
        assert_eq!(read(&mut c, 0x05, 1, UNPLUGGED), [0x9F], "watchdog on");
        c.write(&[0x05, 0x8F]);
        assert_eq!(read(&mut c, 0x05, 1, UNPLUGGED), [0x8F]);
    }

    #[test]
    fn wd_rst_does_not_stick() {
        let mut c = Sgm41511::new();
        c.write(&[0x01, 0x5A]);
        assert_eq!(read(&mut c, 0x01, 1, UNPLUGGED), [0x1A]);
    }

    #[test]
    fn status_follows_usb_and_battery() {
        let mut c = Sgm41511::new();
        assert_eq!(read(&mut c, 0x08, 2, UNPLUGGED), [0, 0]);
        let usb = Inputs {
            usb: true,
            battery_full: false,
        };
        let r = read(&mut c, 0x08, 1, usb)[0];
        assert_eq!(r & 0b100, 0b100, "power good");
        assert_eq!(r >> 5, 0b001, "USB host");
        assert_eq!((r >> 3) & 3, 0b10, "fast charge, CHG_CONFIG is on at reset");
        let full = Inputs {
            usb: true,
            battery_full: true,
        };
        assert_eq!((read(&mut c, 0x08, 1, full)[0] >> 3) & 3, 0b11, "done");
        c.write(&[0x01, 0x0A]);
        assert_eq!((read(&mut c, 0x08, 1, usb)[0] >> 3) & 3, 0, "charging off");
    }

    #[test]
    fn status_registers_are_read_only() {
        let mut c = Sgm41511::new();
        c.write(&[0x08, 0xFF, 0xFF]);
        assert_eq!(read(&mut c, 0x08, 2, UNPLUGGED), [0, 0]);
    }
}
