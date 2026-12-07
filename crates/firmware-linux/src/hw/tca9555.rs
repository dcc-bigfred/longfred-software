//! TCA9555 16-bit I/O expander: registers, output drivers and the INT line.
//!
//! The chip does not know what its pins are wired to; the levels come from
//! [`super::wiring`] and are passed in. A pin configured as output with a
//! zero latch drives its net low, which is what the firmware's self-test and
//! the J6 common probe rely on.

/// Register pairs (port 0, port 1).
const INPUT: u8 = 0;
const OUTPUT: u8 = 2;
const POLARITY: u8 = 4;
const CONFIG: u8 = 6;

pub struct Tca9555 {
    output: u16,
    polarity: u16,
    /// 1 = input (power-on state: all inputs).
    config: u16,
    /// Command byte of the register the next access starts at.
    pointer: u8,
    /// Pin levels at the last read of each port: INT compares against them.
    last_read: u16,
}

impl Tca9555 {
    pub const fn new() -> Self {
        Self {
            output: 0xFFFF,
            polarity: 0,
            config: 0xFFFF,
            pointer: 0,
            // Pull-ups hold every pin high after power-up.
            last_read: 0xFFFF,
        }
    }

    /// Pins this chip pulls low (output enabled, latch 0).
    pub const fn drives_low(&self) -> u16 {
        !self.config & !self.output
    }

    /// INT is asserted (open drain, active low): an input differs from its
    /// value at the last read. It is released by reading the port or by the
    /// input going back, so it follows the pins and needs no latch.
    pub const fn int(&self, levels: u16) -> bool {
        (levels ^ self.last_read) & self.config != 0
    }

    /// Bytes of one write transaction: command byte, then register data.
    pub fn write(&mut self, bytes: &[u8]) {
        let Some((&cmd, data)) = bytes.split_first() else {
            return;
        };
        self.pointer = cmd & 7;
        for &b in data {
            self.store(b);
            self.step();
        }
    }

    fn store(&mut self, b: u8) {
        let port = self.pointer & 1;
        let set = |reg: &mut u16| {
            *reg = if port == 0 {
                (*reg & 0xFF00) | u16::from(b)
            } else {
                (*reg & 0x00FF) | (u16::from(b) << 8)
            };
        };
        match self.pointer & !1 {
            OUTPUT => set(&mut self.output),
            POLARITY => set(&mut self.polarity),
            CONFIG => set(&mut self.config),
            // Input registers are read-only.
            _ => {}
        }
    }

    /// The pointer alternates between the two ports of a register pair.
    fn step(&mut self) {
        self.pointer ^= 1;
    }

    /// Fill `buf` from the current register; `levels` are the pin voltages.
    pub fn read(&mut self, buf: &mut [u8], levels: u16) {
        for b in buf {
            let port = self.pointer & 1;
            let word = match self.pointer & !1 {
                INPUT => {
                    // Reading a port records its pins as seen.
                    let mask = if port == 0 { 0x00FF } else { 0xFF00 };
                    self.last_read = (self.last_read & !mask) | (levels & mask);
                    levels ^ self.polarity
                }
                OUTPUT => self.output,
                POLARITY => self.polarity,
                _ => self.config,
            };
            *b = if port == 0 {
                word.to_le_bytes()[0]
            } else {
                word.to_le_bytes()[1]
            };
            self.step();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_on_state_is_all_inputs_and_nothing_driven() {
        let mut t = Tca9555::new();
        assert_eq!(t.drives_low(), 0);
        let mut b = [0u8; 2];
        t.write(&[CONFIG]);
        t.read(&mut b, 0);
        assert_eq!(b, [0xFF, 0xFF]);
    }

    #[test]
    fn an_output_with_a_zero_latch_drives_low() {
        let mut t = Tca9555::new();
        t.write(&[OUTPUT, 0xFD, 0xFF]);
        assert_eq!(t.drives_low(), 0, "latch alone does not drive");
        t.write(&[CONFIG, 0xFD, 0xFF]);
        assert_eq!(t.drives_low(), 0x0002);
        t.write(&[CONFIG, 0xFF, 0xFF]);
        assert_eq!(t.drives_low(), 0);
    }

    #[test]
    fn registers_read_back_and_the_pointer_toggles() {
        let mut t = Tca9555::new();
        t.write(&[POLARITY, 0x0F, 0xF0]);
        let mut b = [0u8; 4];
        t.write(&[POLARITY]);
        t.read(&mut b, 0);
        assert_eq!(b, [0x0F, 0xF0, 0x0F, 0xF0]);
    }

    #[test]
    fn polarity_inverts_the_input_port_only() {
        let mut t = Tca9555::new();
        t.write(&[POLARITY, 0xFF, 0x00]);
        let mut b = [0u8; 2];
        t.write(&[INPUT]);
        t.read(&mut b, 0xFFFF);
        assert_eq!(b, [0x00, 0xFF]);
    }

    #[test]
    fn int_asserts_on_a_change_and_follows_the_pin_back() {
        let t = Tca9555::new();
        assert!(!t.int(0xFFFF));
        assert!(t.int(0xFFFE));
        // TI datasheet: INT is also released when the input returns to the
        // value of the last read.
        assert!(!t.int(0xFFFF));
    }

    #[test]
    fn reading_the_port_releases_int_while_the_pin_stays_changed() {
        let mut t = Tca9555::new();
        assert!(t.int(0xFFFE));
        let mut b = [0u8; 2];
        t.write(&[INPUT]);
        t.read(&mut b, 0xFFFE);
        assert!(!t.int(0xFFFE));
        // Releasing the key is a change against the value just read.
        assert!(t.int(0xFFFF));
    }

    #[test]
    fn int_ignores_pins_that_are_outputs() {
        let mut t = Tca9555::new();
        t.write(&[CONFIG, 0xFE, 0xFF]);
        assert!(!t.int(0xFFFE));
    }

    #[test]
    fn int_stays_while_one_port_still_differs() {
        let mut t = Tca9555::new();
        assert!(t.int(0xFEFE));
        let mut b = [0u8; 1];
        t.write(&[INPUT]);
        t.read(&mut b, 0xFEFE);
        assert!(t.int(0xFEFE), "port 1 not read yet");
        t.read(&mut b, 0xFEFE);
        assert!(!t.int(0xFEFE));
    }
}
