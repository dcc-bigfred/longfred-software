//! LocoNet slot data and the throttle ↔ slot value mappings.

use crate::command::LocoId;
use crate::model::{Direction, MAX_SPEED};

/// Slot status (STAT1 bits D5–D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotStatus {
    /// `00` — slot free.
    Free,
    /// `01` — refreshed by the command station, no throttle owns it.
    Common,
    /// `10` — idle (not refreshed).
    Idle,
    /// `11` — owned by a throttle.
    InUse,
}

impl SlotStatus {
    const MASK: u8 = 0x30;

    #[must_use]
    pub const fn from_stat1(stat1: u8) -> Self {
        match (stat1 & Self::MASK) >> 4 {
            0 => Self::Free,
            1 => Self::Common,
            2 => Self::Idle,
            _ => Self::InUse,
        }
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        (match self {
            Self::Free => 0,
            Self::Common => 1,
            Self::Idle => 2,
            Self::InUse => 3,
        }) << 4
    }
}

/// Decoder speed-step mode (STAT1 bits D2–D0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedSteps {
    /// `000` 28 steps (also `001` trinary, `100` advanced consist).
    S28,
    /// `010` 14 steps.
    S14,
    /// `011` 128 steps (also `111` advanced consist).
    S128,
}

impl SpeedSteps {
    const MASK: u8 = 0x07;

    #[must_use]
    pub const fn from_stat1(stat1: u8) -> Self {
        match stat1 & Self::MASK {
            0b010 => Self::S14,
            0b011 | 0b111 => Self::S128,
            _ => Self::S28,
        }
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        match self {
            Self::S28 => 0b000,
            Self::S14 => 0b010,
            Self::S128 => 0b011,
        }
    }
}

/// STAT1 bits other than status and speed steps (D6 and D3: consist/condition flags).
const STAT1_EXTRA_MASK: u8 = 0x48;

/// Ten data bytes of `OPC_SL_RD_DATA` / `OPC_WR_SL_DATA` after the length byte,
/// decoded. `addr` merges ADR and ADR2, `id` merges ID1 and ID2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotData {
    pub slot: u8,
    pub status: SlotStatus,
    pub steps: SpeedSteps,
    /// Remaining STAT1 bits, preserved on write-back.
    pub stat1_extra: u8,
    /// 14-bit DCC address.
    pub addr: u16,
    pub spd: u8,
    pub dirf: u8,
    pub trk: u8,
    pub ss2: u8,
    pub snd: u8,
    /// 14-bit throttle ID of the owner.
    pub id: u16,
}

impl SlotData {
    #[must_use]
    pub const fn stat1(&self) -> u8 {
        self.status.bits() | self.steps.bits() | (self.stat1_extra & STAT1_EXTRA_MASK)
    }

    /// Wire order: SLOT STAT1 ADR SPD DIRF TRK SS2 ADR2 SND ID1 ID2.
    #[must_use]
    pub const fn to_wire(&self) -> [u8; 11] {
        [
            self.slot,
            self.stat1(),
            (self.addr & 0x7F) as u8,
            self.spd,
            self.dirf,
            self.trk,
            self.ss2,
            ((self.addr >> 7) & 0x7F) as u8,
            self.snd,
            (self.id & 0x7F) as u8,
            ((self.id >> 7) & 0x7F) as u8,
        ]
    }

    #[must_use]
    pub const fn from_wire(w: &[u8; 11]) -> Self {
        Self {
            slot: w[0],
            status: SlotStatus::from_stat1(w[1]),
            steps: SpeedSteps::from_stat1(w[1]),
            stat1_extra: w[1] & STAT1_EXTRA_MASK,
            addr: ((w[7] as u16) << 7) | w[2] as u16,
            spd: w[3],
            dirf: w[4],
            trk: w[5],
            ss2: w[6],
            snd: w[8],
            id: ((w[10] as u16) << 7) | w[9] as u16,
        }
    }

    /// Track power bit (TRK D0: global power on).
    #[must_use]
    pub const fn track_power_on(&self) -> bool {
        self.trk & 0x01 != 0
    }
}

/// LocoNet speed value meaning emergency stop.
pub const LN_SPEED_ESTOP: u8 = 1;

/// Throttle speed `0..=126` → LocoNet slot speed (`0` stop, `2..=127` steps).
#[must_use]
pub const fn speed_to_ln(speed: u8) -> u8 {
    if speed == 0 {
        0
    } else if speed >= MAX_SPEED {
        MAX_SPEED + 1
    } else {
        speed + 1
    }
}

/// LocoNet slot speed → throttle speed `0..=126` (`0` and emergency stop map to 0).
#[must_use]
pub const fn speed_from_ln(spd: u8) -> u8 {
    let spd = spd & 0x7F;
    if spd <= LN_SPEED_ESTOP { 0 } else { spd - 1 }
}

/// DIRF bit 5: direction (set = reverse).
const DIRF_DIR: u8 = 0x20;
/// DIRF bit 4: F0.
const DIRF_F0: u8 = 0x10;

/// Direction from a DIRF byte.
#[must_use]
pub const fn direction_from_dirf(dirf: u8) -> Direction {
    if dirf & DIRF_DIR != 0 {
        Direction::Reverse
    } else {
        Direction::Forward
    }
}

/// Build DIRF from direction and the state of F0–F4.
#[must_use]
pub fn dirf_from(dir: Direction, functions: &[bool]) -> u8 {
    let f = |n: usize| functions.get(n).copied().unwrap_or(false);
    let mut b = if dir == Direction::Reverse {
        DIRF_DIR
    } else {
        0
    };
    if f(0) {
        b |= DIRF_F0;
    }
    for n in 1..=4 {
        if f(n) {
            b |= 1 << (n - 1);
        }
    }
    b
}

/// Build SND from the state of F5–F8.
#[must_use]
pub fn snd_from(functions: &[bool]) -> u8 {
    (5..=8).fold(0u8, |b, n| {
        if functions.get(n).copied().unwrap_or(false) {
            b | (1 << (n - 5))
        } else {
            b
        }
    })
}

/// State of F0–F8 encoded in a slot's DIRF and SND bytes.
#[must_use]
pub fn functions_from_slot(dirf: u8, snd: u8) -> [bool; 9] {
    let mut f = [false; 9];
    f[0] = dirf & DIRF_F0 != 0;
    for (bit, slot) in f[1..=4].iter_mut().enumerate() {
        *slot = dirf & (1 << bit) != 0;
    }
    for (bit, slot) in f[5..=8].iter_mut().enumerate() {
        *slot = snd & (1 << bit) != 0;
    }
    f
}

/// LocoNet slot address for a throttle loco id.
///
/// LocoNet cannot express a long DCC address below 128; such ids are sent as the
/// plain 14-bit number and the command station treats `< 128` as short.
#[must_use]
pub const fn ln_addr(loco: LocoId) -> u16 {
    loco.addr & 0x3FFF
}

/// Highest function number reachable through [`dcc_function_packet`].
pub const MAX_IMM_FUNCTION: u8 = 28;

/// DCC function-group instruction for `func` in 9..=28, carrying the state of
/// that whole group taken from `functions` (index = function number).
///
/// Returns the DCC packet **without** the error byte (what `OPC_IMM_PACKET`
/// expects), or `None` for functions sent natively in the slot (F0–F8) and
/// out-of-range numbers.
#[must_use]
pub fn dcc_function_packet(
    loco: LocoId,
    func: u8,
    functions: &[bool],
) -> Option<heapless::Vec<u8, 5>> {
    let f = |n: u8| functions.get(usize::from(n)).copied().unwrap_or(false);
    let group = |first: u8, count: u8| {
        (0..count).fold(0u8, |b, i| if f(first + i) { b | (1 << i) } else { b })
    };
    let mut pkt: heapless::Vec<u8, 5> = heapless::Vec::new();
    let addr = loco.addr & 0x3FFF;
    if loco.long || addr > 127 {
        pkt.push(0xC0 | ((addr >> 8) as u8 & 0x3F)).ok()?;
        pkt.push((addr & 0xFF) as u8).ok()?;
    } else {
        pkt.push(addr as u8).ok()?;
    }
    match func {
        9..=12 => pkt.push(0b1010_0000 | group(9, 4)).ok()?,
        13..=20 => {
            pkt.push(0xDE).ok()?;
            pkt.push(group(13, 8)).ok()?;
        }
        21..=28 => {
            pkt.push(0xDF).ok()?;
            pkt.push(group(21, 8)).ok()?;
        }
        _ => return None,
    }
    Some(pkt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_mapping() {
        assert_eq!(speed_to_ln(0), 0);
        assert_eq!(speed_to_ln(1), 2);
        assert_eq!(speed_to_ln(126), 127);
        assert_eq!(speed_to_ln(200), 127);
        assert_eq!(speed_from_ln(0), 0);
        assert_eq!(speed_from_ln(LN_SPEED_ESTOP), 0);
        assert_eq!(speed_from_ln(2), 1);
        assert_eq!(speed_from_ln(127), 126);
        for s in 0..=126 {
            assert_eq!(speed_from_ln(speed_to_ln(s)), s);
        }
    }

    #[test]
    fn stat1_bits() {
        let stat1 = SlotStatus::InUse.bits() | SpeedSteps::S128.bits();
        assert_eq!(stat1, 0x33);
        assert_eq!(SlotStatus::from_stat1(stat1), SlotStatus::InUse);
        assert_eq!(SpeedSteps::from_stat1(stat1), SpeedSteps::S128);
        assert_eq!(SlotStatus::from_stat1(0x10), SlotStatus::Common);
        assert_eq!(SpeedSteps::from_stat1(0x02), SpeedSteps::S14);
        assert_eq!(SpeedSteps::from_stat1(0x01), SpeedSteps::S28);
    }

    #[test]
    fn dirf_and_snd() {
        let mut f = [false; 32];
        f[0] = true;
        f[2] = true;
        f[5] = true;
        f[8] = true;
        let dirf = dirf_from(Direction::Reverse, &f);
        assert_eq!(dirf, 0x20 | 0x10 | 0x02);
        assert_eq!(direction_from_dirf(dirf), Direction::Reverse);
        assert_eq!(snd_from(&f), 0b1001);
        let back = functions_from_slot(dirf, snd_from(&f));
        assert_eq!(&back[..], &f[..9]);
    }

    #[test]
    fn function_packets() {
        let mut f = [false; 32];
        f[9] = true;
        f[12] = true;
        f[13] = true;
        f[28] = true;
        let short = LocoId {
            addr: 3,
            long: false,
        };
        assert_eq!(
            &dcc_function_packet(short, 9, &f).unwrap()[..],
            &[0x03, 0b1010_1001]
        );
        assert_eq!(
            &dcc_function_packet(short, 20, &f).unwrap()[..],
            &[0x03, 0xDE, 0x01]
        );
        assert_eq!(
            &dcc_function_packet(short, 28, &f).unwrap()[..],
            &[0x03, 0xDF, 0x80]
        );
        let long = LocoId {
            addr: 1234,
            long: true,
        };
        // 1234 = 0x04D2 → 0xC4 0xD2.
        assert_eq!(
            &dcc_function_packet(long, 10, &f).unwrap()[..],
            &[0xC4, 0xD2, 0b1010_1001]
        );
        assert!(dcc_function_packet(short, 8, &f).is_none());
        assert!(dcc_function_packet(short, 29, &f).is_none());
    }
}
