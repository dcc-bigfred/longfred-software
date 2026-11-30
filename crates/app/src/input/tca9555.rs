//! TCA9555 I²C expanders: buttons, joystick and the three-position direction
//! lever of LongFred v1b (plan v1b §6.2, `b2-tca9555.md`).
//!
//! [`ExpanderInputs`] is the I/O-free decoder (host-tested): 16-bit input
//! reads in, [`RawEvent`]s out. [`run`] polls the chips over any
//! `embedded-hal-async` I²C bus and rewrites the configuration every second
//! (002 §5.6: a brown-out or ESD reset returns the chip to its defaults).

use embassy_time::{Duration, Instant, Timer};
use embedded_hal_async::i2c::I2c;

use crate::board::raw::{ButtonId, DIRECTION_NEUTRAL, RAW_CHANNEL, RawEvent, SwitchId};

/// Input port 0/1 registers (read 2 bytes from 0x00).
const REG_INPUT0: u8 = 0x00;
/// Polarity inversion 0/1.
const REG_POLARITY0: u8 = 0x04;
/// Configuration 0/1 (1 = input).
const REG_CONFIG0: u8 = 0x06;

/// Re-read period while a change is being debounced, and the minimum gap
/// between reads (a stuck-low INT cannot turn into a busy loop).
pub const POLL: Duration = Duration::from_millis(10);
/// Back-up read period when INT stays high (a missed edge, §6.2).
pub const IDLE_POLL: Duration = Duration::from_millis(50);
/// Configuration refresh period.
pub const RECONFIGURE: Duration = Duration::from_secs(1);

/// What an expander pin is wired to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinFn {
    /// Push button to GND (active low).
    Button(ButtonId),
    /// Lever contact "forward" to GND.
    DirForward,
    /// Lever contact "reverse" to GND.
    DirReverse,
}

/// One mapped pin: expander index (0/1), bit (`P00..P07` = 0..7, `P10..P17` = 8..15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinMap {
    pub chip: u8,
    pub bit: u8,
    pub function: PinFn,
}

/// Debounce and edge detection for up to two expanders.
pub struct ExpanderInputs {
    map: &'static [PinMap],
    /// Last accepted (debounced) input word per chip.
    stable: [Option<u16>; 2],
    /// Candidate seen once, accepted when read again.
    candidate: [Option<u16>; 2],
    lever: Option<u8>,
}

impl ExpanderInputs {
    #[must_use]
    pub const fn new(map: &'static [PinMap]) -> Self {
        Self {
            map,
            stable: [None, None],
            candidate: [None, None],
            lever: None,
        }
    }

    /// Feed one input read of `chip`; emits button edges and lever changes.
    /// A value is accepted after two identical consecutive reads (20 ms).
    pub fn on_read(&mut self, chip: usize, bits: u16, out: &mut impl FnMut(RawEvent)) {
        let Some(slot) = self.candidate.get_mut(chip) else {
            return;
        };
        if *slot != Some(bits) {
            *slot = Some(bits);
            return;
        }
        let prev = self.stable[chip];
        if prev == Some(bits) {
            return;
        }
        self.stable[chip] = Some(bits);
        // First accepted read: report every pressed button and the lever.
        let changed = prev.map_or(0xFFFF, |p| p ^ bits);
        for m in self.map.iter().filter(|m| usize::from(m.chip) == chip) {
            let mask = 1u16 << m.bit;
            if let PinFn::Button(id) = m.function
                && changed & mask != 0
            {
                let pressed = bits & mask == 0;
                if prev.is_some() || pressed {
                    out(RawEvent::Button(id, pressed));
                }
            }
        }
        self.update_lever(out);
    }

    /// A read differs from the accepted state and waits for confirmation.
    #[must_use]
    pub fn settling(&self) -> bool {
        self.candidate
            .iter()
            .zip(self.stable.iter())
            .any(|(c, s)| c.is_some() && c != s)
    }

    /// Forget the state of `chip` (I²C error / chip reset).
    pub fn reset_chip(&mut self, chip: usize) {
        if let (Some(s), Some(c)) = (self.stable.get_mut(chip), self.candidate.get_mut(chip)) {
            *s = None;
            *c = None;
        }
    }

    fn pin_low(&self, f: PinFn) -> Option<bool> {
        let m = self.map.iter().find(|m| m.function == f)?;
        let bits = self.stable[usize::from(m.chip)]?;
        Some(bits & (1 << m.bit) == 0)
    }

    fn update_lever(&mut self, out: &mut impl FnMut(RawEvent)) {
        let (Some(fwd), Some(rev)) = (
            self.pin_low(PinFn::DirForward),
            self.pin_low(PinFn::DirReverse),
        ) else {
            return;
        };
        // Both low cannot happen mechanically: treat as centre (b2 §DIR).
        let pos = match (fwd, rev) {
            (true, false) => 1,
            (false, true) => 0,
            _ => DIRECTION_NEUTRAL,
        };
        if self.lever != Some(pos) {
            self.lever = Some(pos);
            out(RawEvent::Switch(SwitchId::Direction, pos));
        }
    }
}

async fn configure<I: I2c>(i2c: &mut I, addr: u8) -> Result<(), I::Error> {
    // All pins inputs (unused pins stay inputs, 002 §5.2), no inversion.
    i2c.write(addr, &[REG_CONFIG0, 0xFF, 0xFF]).await?;
    i2c.write(addr, &[REG_POLARITY0, 0x00, 0x00]).await
}

async fn read_inputs<I: I2c>(i2c: &mut I, addr: u8) -> Result<u16, I::Error> {
    let mut buf = [0u8; 2];
    i2c.write_read(addr, &[REG_INPUT0], &mut buf).await?;
    Ok(u16::from_le_bytes(buf))
}

/// Expander task body: `addrs[i]` is chip `i` of `map`. `int_low` resolves
/// while the shared open-drain INT line is low (any input changed); the chips
/// are read on INT, every [`POLL`] while a change settles and every
/// [`IDLE_POLL`] otherwise.
pub async fn run<I: I2c>(
    mut i2c: I,
    addrs: [u8; 2],
    map: &'static [PinMap],
    mut int_low: impl AsyncFnMut(),
) -> ! {
    let mut inputs = ExpanderInputs::new(map);
    let tx = RAW_CHANNEL.sender();
    let mut configured = [false; 2];
    let mut last_config = Instant::now();
    loop {
        let refresh = last_config.elapsed() >= RECONFIGURE;
        if refresh {
            last_config = Instant::now();
        }
        for (chip, &addr) in addrs.iter().enumerate() {
            if refresh || !configured[chip] {
                configured[chip] = configure(&mut i2c, addr).await.is_ok();
                if !configured[chip] {
                    crate::domain::disturbance::report();
                    inputs.reset_chip(chip);
                    continue;
                }
            }
            match read_inputs(&mut i2c, addr).await {
                Ok(bits) => inputs.on_read(chip, bits, &mut |ev| {
                    let _ = tx.try_send(ev);
                }),
                Err(e) => {
                    crate::domain::disturbance::report();
                    log::warn!("tca9555 {addr:#04x}: read failed: {e:?}");
                    configured[chip] = false;
                    inputs.reset_chip(chip);
                }
            }
        }
        Timer::after(POLL).await;
        if !inputs.settling() && configured.iter().all(|c| *c) {
            let _ =
                embassy_futures::select::select(int_low(), Timer::after(IDLE_POLL - POLL)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec;

    use super::*;

    static MAP: [PinMap; 4] = [
        PinMap {
            chip: 0,
            bit: 8,
            function: PinFn::Button(ButtonId::F0),
        },
        PinMap {
            chip: 0,
            bit: 4,
            function: PinFn::Button(ButtonId::EStop),
        },
        PinMap {
            chip: 1,
            bit: 14,
            function: PinFn::DirForward,
        },
        PinMap {
            chip: 1,
            bit: 13,
            function: PinFn::DirReverse,
        },
    ];

    fn feed(i: &mut ExpanderInputs, chip: usize, bits: u16) -> std::vec::Vec<RawEvent> {
        let mut v = std::vec::Vec::new();
        i.on_read(chip, bits, &mut |e| v.push(e));
        v
    }

    #[test]
    fn debounce_needs_two_equal_reads() {
        let mut i = ExpanderInputs::new(&MAP);
        assert!(feed(&mut i, 0, 0xFFFF).is_empty());
        assert!(
            feed(&mut i, 0, 0xFFFF).is_empty(),
            "nothing pressed at start"
        );
        // F0 (P10 = bit 8) pressed: glitch first, then stable.
        assert!(feed(&mut i, 0, 0xFEFF).is_empty());
        assert_eq!(
            feed(&mut i, 0, 0xFEFF),
            vec![RawEvent::Button(ButtonId::F0, true)]
        );
        assert!(feed(&mut i, 0, 0xFFFF).is_empty());
        assert_eq!(
            feed(&mut i, 0, 0xFFFF),
            vec![RawEvent::Button(ButtonId::F0, false)]
        );
    }

    #[test]
    fn single_glitch_is_ignored() {
        let mut i = ExpanderInputs::new(&MAP);
        let _ = feed(&mut i, 0, 0xFFFF);
        let _ = feed(&mut i, 0, 0xFFFF);
        assert!(feed(&mut i, 0, 0xFFEF).is_empty(), "EStop spike, one read");
        assert!(feed(&mut i, 0, 0xFFFF).is_empty());
        assert!(feed(&mut i, 0, 0xFFFF).is_empty());
    }

    #[test]
    fn lever_three_positions() {
        let mut i = ExpanderInputs::new(&MAP);
        let fwd = !(1u16 << 14);
        let rev = !(1u16 << 13);
        let _ = feed(&mut i, 1, fwd);
        assert_eq!(
            feed(&mut i, 1, fwd),
            vec![RawEvent::Switch(SwitchId::Direction, 1)]
        );
        let _ = feed(&mut i, 1, 0xFFFF);
        assert_eq!(
            feed(&mut i, 1, 0xFFFF),
            vec![RawEvent::Switch(SwitchId::Direction, DIRECTION_NEUTRAL)]
        );
        let _ = feed(&mut i, 1, rev);
        assert_eq!(
            feed(&mut i, 1, rev),
            vec![RawEvent::Switch(SwitchId::Direction, 0)]
        );
        // Both contacts low: centre.
        let both = fwd & rev;
        let _ = feed(&mut i, 1, both);
        assert_eq!(
            feed(&mut i, 1, both),
            vec![RawEvent::Switch(SwitchId::Direction, DIRECTION_NEUTRAL)]
        );
    }

    #[test]
    fn settling_until_confirmed() {
        let mut i = ExpanderInputs::new(&MAP);
        assert!(!i.settling());
        let _ = feed(&mut i, 0, 0xFFFF);
        assert!(i.settling());
        let _ = feed(&mut i, 0, 0xFFFF);
        assert!(!i.settling());
        let _ = feed(&mut i, 0, 0xFEFF);
        assert!(i.settling());
    }

    #[test]
    fn chip_reset_reports_held_buttons_again() {
        let mut i = ExpanderInputs::new(&MAP);
        let held = 0xFEFF;
        let _ = feed(&mut i, 0, held);
        assert_eq!(
            feed(&mut i, 0, held),
            vec![RawEvent::Button(ButtonId::F0, true)]
        );
        i.reset_chip(0);
        let _ = feed(&mut i, 0, held);
        assert_eq!(
            feed(&mut i, 0, held),
            vec![RawEvent::Button(ButtonId::F0, true)]
        );
    }
}
