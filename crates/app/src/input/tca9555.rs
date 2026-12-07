//! TCA9555 I²C expanders: buttons, joystick and the three-position direction
//! lever of LongFred v1b (plan v1b §6.2, `b2-tca9555.md`).
//!
//! [`ExpanderInputs`] is the I/O-free decoder (host-tested): 16-bit input
//! reads in, [`RawEvent`]s out. [`run`] polls the chips over any
//! `embedded-hal-async` I²C bus and rewrites the configuration every second
//! (002 §5.6: a brown-out or ESD reset returns the chip to its defaults).

use crate::brief::Brief;
use embassy_time::{Duration, Instant, Timer};
use embedded_hal_async::i2c::I2c;

use crate::board::raw::{ButtonId, DIRECTION_NEUTRAL, RAW_CHANNEL, RawEvent, SwitchId};

/// Input port 0/1 registers (read 2 bytes from 0x00).
const REG_INPUT0: u8 = 0x00;
/// Output port 0/1 (latch; drives only pins configured as outputs).
const REG_OUTPUT0: u8 = 0x02;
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
    /// Common of a multi-way switch that landed on this pin instead of GND
    /// (LongFred v1a J6). Read as an input it is the button whose contact
    /// sits on GND; every cycle it is also driven low for a second read, in
    /// which the other contacts pull their own pins low.
    Common(ButtonId),
}

impl PinFn {
    /// Button read from this pin in the plain (all-inputs) read.
    const fn button(self) -> Option<ButtonId> {
        match self {
            Self::Button(id) | Self::Common(id) => Some(id),
            Self::DirForward | Self::DirReverse => None,
        }
    }
}

/// Pin of `chip` that is a switch common ([`PinFn::Common`]), if any.
#[must_use]
pub fn common_pin(map: &[PinMap], chip: usize) -> Option<u8> {
    map.iter()
        .find(|m| usize::from(m.chip) == chip && matches!(m.function, PinFn::Common(_)))
        .map(|m| m.bit)
}

/// Input word of a chip with a switch common on `bit`: that bit from the
/// plain read, every other bit from the read with `bit` driven low.
#[must_use]
pub const fn merge_common(bit: u8, plain: u16, probed: u16) -> u16 {
    let mask = 1u16 << bit;
    (probed & !mask) | (plain & mask)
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
    /// Bits of buttons reported pressed and not yet reported released; kept
    /// over [`Self::reset_chip`], so a release during an outage is not lost.
    held: [u16; 2],
    lever: Option<u8>,
}

impl ExpanderInputs {
    #[must_use]
    pub const fn new(map: &'static [PinMap]) -> Self {
        Self {
            map,
            stable: [None, None],
            candidate: [None, None],
            held: [0, 0],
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
        // Raw pins (low = contact closed): bring-up check of wiring.
        log::info!("tca9555 chip {chip}: inputs {bits:#06x}");
        // First accepted read: report every pressed button, the releases of
        // buttons that were held before the reset, and the lever.
        let changed = prev.map_or(0xFFFF, |p| p ^ bits);
        // A shift pressed in the same read goes first, so that the keys of
        // that read are taken in its layer.
        for shifts_first in [true, false] {
            for m in self.map.iter().filter(|m| usize::from(m.chip) == chip) {
                let mask = 1u16 << m.bit;
                let Some(id) = m.function.button() else {
                    continue;
                };
                if changed & mask == 0 {
                    continue;
                }
                let pressed = bits & mask == 0;
                let is_shift = matches!(id, ButtonId::Shift1 | ButtonId::Shift2);
                if (pressed && is_shift) != shifts_first {
                    continue;
                }
                if prev.is_none() && !pressed && self.held[chip] & mask == 0 {
                    continue;
                }
                log::info!(
                    "input: {id:?} {}",
                    if pressed { "pressed" } else { "released" }
                );
                if pressed {
                    self.held[chip] |= mask;
                } else {
                    self.held[chip] &= !mask;
                }
                out(RawEvent::Button(id, pressed));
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
            log::info!(
                "input: lever {}",
                match pos {
                    1 => "forward",
                    0 => "reverse",
                    _ => "centre",
                }
            );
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

/// `P0x` / `P1x` name of `bit` (0..16).
fn pin_name(bit: u8) -> (u8, u8) {
    (bit / 8, bit % 8)
}

/// What `map` wires to `bit` of `chip`, for the self-test report.
fn pin_role(map: &[PinMap], chip: usize, bit: u8) -> &'static str {
    match map
        .iter()
        .find(|m| usize::from(m.chip) == chip && m.bit == bit)
        .map(|m| m.function)
    {
        Some(PinFn::DirForward) => "lever forward",
        Some(PinFn::DirReverse) => "lever reverse",
        Some(PinFn::Button(_)) => "button",
        Some(PinFn::Common(_)) => "switch common",
        None => "unused",
    }
}

/// Self-test verdict for one pin driven low: `idle` read before, `driven`
/// read while only `bit` is an output at 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinCheck {
    /// The pin read low at rest (closed contact or short to GND).
    pub low_at_rest: bool,
    /// The pin stayed high while driven low (short to +3V3).
    pub stuck_high: bool,
    /// Other pins that fell with it (solder bridge).
    pub bridged: u16,
}

/// Compare the reads around one driven-low pin.
#[must_use]
pub fn check_pin(bit: u8, idle: u16, driven: u16) -> PinCheck {
    let mask = 1u16 << bit;
    PinCheck {
        low_at_rest: idle & mask == 0,
        stuck_high: driven & mask != 0,
        bridged: idle & !driven & !mask,
    }
}

/// Boot self-test of one expander: every pin in turn is driven low for 2 ms
/// while the others stay inputs. Finds shorts to GND, shorts to +3V3 and
/// bridges between pins; an open joint cannot be seen from the chip. Only
/// low is driven: a contact closes to GND, so a pressed key cannot short it.
async fn self_test<I: I2c>(i2c: &mut I, addr: u8, chip: usize, map: &[PinMap]) {
    let mut faults = 0u8;
    for bit in 0..16u8 {
        let Ok(idle) = read_inputs(i2c, addr).await else {
            log::warn!("tca9555 {addr:#04x} self-test: read failed");
            return;
        };
        let (port, n) = pin_name(bit);
        let role = pin_role(map, chip, bit);
        if idle & (1 << bit) == 0 {
            faults += 1;
            log::warn!(
                "tca9555 {addr:#04x} self-test: P{port}{n} ({role}) low at rest — contact held or short to GND"
            );
            continue;
        }
        let out = !(1u16 << bit);
        let [o0, o1] = out.to_le_bytes();
        let driven = async {
            i2c.write(addr, &[REG_OUTPUT0, o0, o1]).await?;
            i2c.write(addr, &[REG_CONFIG0, o0, o1]).await?;
            Timer::after(Duration::from_millis(2)).await;
            read_inputs(i2c, addr).await
        }
        .await;
        // Back to all inputs before anything else, whatever happened.
        let _ = i2c.write(addr, &[REG_CONFIG0, 0xFF, 0xFF]).await;
        let _ = i2c.write(addr, &[REG_OUTPUT0, 0xFF, 0xFF]).await;
        let Ok(driven) = driven else {
            log::warn!("tca9555 {addr:#04x} self-test: I²C failed at P{port}{n}");
            return;
        };
        let c = check_pin(bit, idle, driven);
        if c.stuck_high {
            faults += 1;
            log::warn!(
                "tca9555 {addr:#04x} self-test: P{port}{n} ({role}) stays high when driven low — short to +3V3"
            );
        }
        for other in (0..16u8).filter(|o| c.bridged & (1 << o) != 0) {
            faults += 1;
            let (op, on) = pin_name(other);
            log::warn!(
                "tca9555 {addr:#04x} self-test: P{port}{n} ({role}) bridged to P{op}{on} ({})",
                pin_role(map, chip, other)
            );
        }
    }
    if faults == 0 {
        log::info!("tca9555 {addr:#04x} self-test: no shorts or bridges (opens are not visible)");
    }
}

/// Bring-up probe (`LONGFRED_DIAG_PROBE=<chip>:<bit>` at build time): that
/// pin is driven low around a second read every cycle, so a switch whose
/// common landed on it instead of GND still pulls its other lines low.
#[must_use]
pub fn diag_probe() -> Option<(usize, u8)> {
    parse_probe(option_env!("LONGFRED_DIAG_PROBE")?)
}

fn parse_probe(s: &str) -> Option<(usize, u8)> {
    let (c, b) = s.split_once(':')?;
    let chip: usize = c.trim().parse().ok()?;
    let bit: u8 = b.trim().parse().ok()?;
    (chip < 2 && bit < 16).then_some((chip, bit))
}

/// One read with `bit` driven low; the chip is back to all inputs after.
async fn read_probed<I: I2c>(i2c: &mut I, addr: u8, bit: u8) -> Result<u16, I::Error> {
    let [o0, o1] = (!(1u16 << bit)).to_le_bytes();
    let r = async {
        i2c.write(addr, &[REG_OUTPUT0, o0, o1]).await?;
        i2c.write(addr, &[REG_CONFIG0, o0, o1]).await?;
        Timer::after(Duration::from_millis(1)).await;
        read_inputs(i2c, addr).await
    }
    .await;
    let _ = i2c.write(addr, &[REG_CONFIG0, 0xFF, 0xFF]).await;
    let _ = i2c.write(addr, &[REG_OUTPUT0, 0xFF, 0xFF]).await;
    r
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
    let mut tested = [false; 2];
    let commons = [common_pin(map, 0), common_pin(map, 1)];
    let probe = diag_probe().filter(|&(c, _)| commons[c].is_none());
    if let Some((c, b)) = probe {
        let (port, n) = pin_name(b);
        log::warn!("tca9555 diag: probing chip {c} P{port}{n} driven low every cycle");
    }
    let mut last_probe: Option<u16> = None;
    let mut last_config = Instant::now();
    loop {
        let refresh = last_config.elapsed() >= RECONFIGURE;
        if refresh {
            last_config = Instant::now();
        }
        for (chip, &addr) in addrs.iter().enumerate() {
            if refresh || !configured[chip] {
                let was = configured[chip];
                configured[chip] = configure(&mut i2c, addr).await.is_ok();
                if was != configured[chip] || (!was && refresh) {
                    if configured[chip] {
                        log::info!("tca9555 {addr:#04x}: configured");
                    } else {
                        log::warn!("tca9555 {addr:#04x}: configure failed (no ACK?)");
                    }
                }
                if !configured[chip] {
                    crate::domain::disturbance::report();
                    inputs.reset_chip(chip);
                    continue;
                }
                if !tested[chip] {
                    tested[chip] = true;
                    self_test(&mut i2c, addr, chip, map).await;
                }
            }
            if let Some((pc, pb)) = probe
                && pc == chip
                && let Ok(bits) = read_probed(&mut i2c, addr, pb).await
                && last_probe != Some(bits)
            {
                last_probe = Some(bits);
                let (port, n) = pin_name(pb);
                log::info!("tca9555 chip {chip} with P{port}{n} low: inputs {bits:#06x}");
            }
            // Probe before the plain read: restoring the common to an input
            // is an input change, and the plain read clears INT again.
            let read = match commons[chip] {
                Some(cb) => match read_probed(&mut i2c, addr, cb).await {
                    Ok(probed) => read_inputs(&mut i2c, addr)
                        .await
                        .map(|plain| merge_common(cb, plain, probed)),
                    Err(e) => Err(e),
                },
                None => read_inputs(&mut i2c, addr).await,
            };
            match read {
                Ok(bits) => inputs.on_read(chip, bits, &mut |ev| {
                    let _ = tx.try_send(ev);
                }),
                Err(e) => {
                    crate::domain::disturbance::report();
                    log::warn!("tca9555 {addr:#04x}: read failed: {e:?}", e = Brief(&e));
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
    fn common_pin_merge() {
        // Common on P11: plain read gives P11 (contact on GND), the probed
        // read gives the rest (P14 pulled through the common).
        let plain = 0xFFFF & !(1 << 9);
        let probed = 0xFFFF & !(1 << 9) & !(1 << 12);
        assert_eq!(merge_common(9, plain, probed), !(1u16 << 9) & !(1 << 12));
        // Nothing pressed: the driven common must not read as pressed.
        assert_eq!(merge_common(9, 0xFFFF, !(1 << 9)), 0xFFFF);
    }

    #[test]
    fn probe_spec() {
        assert_eq!(parse_probe("1:9"), Some((1, 9)));
        assert_eq!(parse_probe(" 0 : 15 "), Some((0, 15)));
        assert_eq!(parse_probe("2:1"), None);
        assert_eq!(parse_probe("1:16"), None);
        assert_eq!(parse_probe("x"), None);
    }

    #[test]
    fn self_test_verdicts() {
        // P13 driven low, P14 falls with it: bridge.
        let c = check_pin(11, 0xFFFF, !(1 << 11) & !(1 << 12));
        assert_eq!(c.bridged, 1 << 12);
        assert!(!c.stuck_high && !c.low_at_rest);
        // P15 does not follow: short to +3V3.
        assert!(check_pin(13, 0xFFFF, 0xFFFF).stuck_high);
        // P10 already low at rest.
        assert!(check_pin(8, !(1 << 8), !(1 << 8)).low_at_rest);
        // Healthy pin.
        assert_eq!(
            check_pin(9, 0xFFFF, !(1 << 9)),
            PinCheck {
                low_at_rest: false,
                stuck_high: false,
                bridged: 0
            }
        );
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

    /// Input word of chip 0 of the LongFred map with `pins` (`P0x` = x,
    /// `P1x` = 8 + x) held low.
    fn held_pins(pins: &[u8]) -> u16 {
        pins.iter().fold(0xFFFF, |w, p| w & !(1u16 << p))
    }

    fn settle(i: &mut ExpanderInputs, chip: usize, bits: u16) -> std::vec::Vec<RawEvent> {
        let mut v = feed(i, chip, bits);
        v.extend(feed(i, chip, bits));
        v
    }

    #[test]
    fn a_shift_is_reported_before_the_keys_of_the_same_read() {
        use crate::board::surfaces::LONGFRED_TCA9555;
        // F7 = P00, F8 = P01, Shift1 = P02, Shift2 = P03.
        for (pins, expected) in [
            (
                &[0u8, 2][..],
                vec![
                    RawEvent::Button(ButtonId::Shift1, true),
                    RawEvent::Button(ButtonId::F7, true),
                ],
            ),
            (
                &[1, 3],
                vec![
                    RawEvent::Button(ButtonId::Shift2, true),
                    RawEvent::Button(ButtonId::F8, true),
                ],
            ),
            (
                &[0, 1, 2, 3],
                vec![
                    RawEvent::Button(ButtonId::Shift1, true),
                    RawEvent::Button(ButtonId::Shift2, true),
                    RawEvent::Button(ButtonId::F7, true),
                    RawEvent::Button(ButtonId::F8, true),
                ],
            ),
            // No shift: the order of the map is kept.
            (
                &[0, 8, 4],
                vec![
                    RawEvent::Button(ButtonId::F7, true),
                    RawEvent::Button(ButtonId::EStop, true),
                    RawEvent::Button(ButtonId::F0, true),
                ],
            ),
        ] {
            let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
            assert!(settle(&mut i, 0, 0xFFFF).is_empty());
            assert_eq!(settle(&mut i, 0, held_pins(pins)), expected, "{pins:?}");
        }
    }

    #[test]
    fn a_shift_released_during_an_outage_is_reported_released() {
        use crate::board::surfaces::LONGFRED_TCA9555;
        let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
        assert_eq!(
            settle(&mut i, 0, held_pins(&[2])),
            vec![RawEvent::Button(ButtonId::Shift1, true)]
        );
        i.reset_chip(0);
        assert_eq!(
            settle(&mut i, 0, 0xFFFF),
            vec![RawEvent::Button(ButtonId::Shift1, false)]
        );
        // Reported once: later reads continue from the new state.
        assert!(settle(&mut i, 0, 0xFFFF).is_empty());
        assert_eq!(
            settle(&mut i, 0, held_pins(&[2])),
            vec![RawEvent::Button(ButtonId::Shift1, true)]
        );
    }

    #[test]
    fn after_an_outage_held_buttons_are_pressed_and_the_others_released() {
        use crate::board::surfaces::LONGFRED_TCA9555;
        let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
        let _ = settle(&mut i, 0, held_pins(&[2, 8]));
        i.reset_chip(0);
        assert_eq!(
            settle(&mut i, 0, held_pins(&[8])),
            vec![
                RawEvent::Button(ButtonId::Shift1, false),
                RawEvent::Button(ButtonId::F0, true),
            ]
        );
    }

    #[test]
    fn a_button_released_before_the_outage_is_not_reported_again() {
        use crate::board::surfaces::LONGFRED_TCA9555;
        let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
        let _ = settle(&mut i, 0, held_pins(&[2]));
        let _ = settle(&mut i, 0, 0xFFFF);
        i.reset_chip(0);
        assert!(settle(&mut i, 0, 0xFFFF).is_empty());
    }

    #[test]
    fn the_first_read_after_power_on_reports_only_presses() {
        use crate::board::surfaces::LONGFRED_TCA9555;
        let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
        assert!(settle(&mut i, 0, 0xFFFF).is_empty());
        let mut i = ExpanderInputs::new(&LONGFRED_TCA9555);
        assert_eq!(
            settle(&mut i, 0, held_pins(&[2])),
            vec![RawEvent::Button(ButtonId::Shift1, true)]
        );
    }
}
