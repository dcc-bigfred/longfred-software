//! Transmit power index per rate (rtw88 `phy.c` `rtw_phy_get_tx_power_index`,
//! `rtw88xxa.c` `rtw88xxa_set_tx_power_index`), 8821A 1T1R:
//!
//! index = base (eFuse, per channel group) + min(by-rate offset, regulatory
//! limit), at most 0x3F. By-rate offsets and limits are made relative to
//! the "base" rate of their section (the last legacy/HT rate, VHT MCS7), as
//! the driver does. Limits are looked up in the table for one regulatory
//! domain instead of the driver's RAM arrays. Power tracking (temperature
//! remnant) is added with stage `WR2c`.

use crate::hci::RegIo;
use crate::lz::table;
use crate::phy::{Band, Bw};
use crate::txpower_tables::RTW8821A_TXPWR_LMT;

/// `max_power_index` of the 8821A.
pub const MAX_POWER_INDEX: u8 = 0x3F;
/// The same as a signed value (limits and offsets are `s8`).
#[allow(clippy::cast_possible_wrap, reason = "0x3F fits")]
const MAX_POWER_INDEX_S8: i8 = MAX_POWER_INDEX as i8;
/// `REG_TX_AGC_A_CCK_11_CCK_1`, `REG_TX_PWR_TRAINING_A`.
const REG_TXAGC_A: u16 = 0x0C20;
const REG_TX_PWR_TRAINING_A: u16 = 0x0C54;

/// `RTW_REGD_*` with limits in the 8821A table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Regd {
    Fcc = 0,
    Mkk = 1,
    Etsi = 2,
    /// Worldwide: the lowest limit of all domains.
    Ww = 12,
}

/// `DESC_RATE*` values used by a 1T1R chip.
pub mod rate {
    pub const R1M: u8 = 0x00;
    pub const R11M: u8 = 0x03;
    pub const R6M: u8 = 0x04;
    pub const R54M: u8 = 0x0B;
    pub const MCS0: u8 = 0x0C;
    pub const MCS7: u8 = 0x13;
    pub const VHT1SS_MCS0: u8 = 0x2C;
    pub const VHT1SS_MCS7: u8 = 0x33;
    pub const VHT1SS_MCS9: u8 = 0x35;
    /// Size of the per-rate tables (up to VHT 2SS MCS1, written by C44).
    pub const N: usize = 0x38;
}

/// Rate sections (`RTW_RATE_SECTION_*`) of a 1T1R chip: (section, first,
/// last rate, base rate).
const SECTIONS: [(u8, u8, u8, u8); 4] = [
    (0, rate::R1M, rate::R11M, rate::R11M),
    (1, rate::R6M, rate::R54M, rate::R54M),
    (2, rate::MCS0, rate::MCS7, rate::MCS7),
    (4, rate::VHT1SS_MCS0, rate::VHT1SS_MCS9, rate::VHT1SS_MCS7),
];

fn section_of(r: u8) -> Option<(u8, u8)> {
    SECTIONS
        .iter()
        .find(|s| (s.1..=s.2).contains(&r))
        .map(|s| (s.0, s.3))
}

/// Sign-extend a 4-bit field.
const fn s4(v: u8) -> i8 {
    #[allow(clippy::cast_possible_wrap, reason = "sign extension of the nibble")]
    let s = ((v << 4) as i8) >> 4;
    s
}

/// Transmit power fields of path A in the eFuse (`struct rtw_txpwr_idx` at
/// 0x10: 2.4 GHz 18 bytes, 5 GHz 24 bytes); only what 1T1R uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxPwrEfuse {
    pub cck_base: [u8; 6],
    pub bw40_base_2g: [u8; 5],
    pub ofdm_diff_2g: i8,
    pub bw20_diff_2g: i8,
    pub bw40_base_5g: [u8; 14],
    pub ofdm_diff_5g: i8,
    pub bw20_diff_5g: i8,
    pub bw80_diff_5g: i8,
}

impl TxPwrEfuse {
    /// From the logical map (path A).
    #[must_use]
    pub fn from_map(log: &[u8; crate::efuse::LOG_SIZE]) -> Self {
        let p = &log[0x10..0x10 + 42];
        let mut cck_base = [0; 6];
        cck_base.copy_from_slice(&p[0..6]);
        let mut bw40_base_2g = [0; 5];
        bw40_base_2g.copy_from_slice(&p[6..11]);
        let g5 = &p[18..42];
        let mut bw40_base_5g = [0; 14];
        bw40_base_5g.copy_from_slice(&g5[0..14]);
        Self {
            cck_base,
            bw40_base_2g,
            // ht_1s_diff: ofdm = low nibble, bw20 = high nibble.
            ofdm_diff_2g: s4(p[11] & 0x0F),
            bw20_diff_2g: s4(p[11] >> 4),
            bw40_base_5g,
            ofdm_diff_5g: s4(g5[14] & 0x0F),
            bw20_diff_5g: s4(g5[14] >> 4),
            // vht_1s_diff (after ht 2s/3s/4s and ofdm_diff): bw80 = high nibble.
            bw80_diff_5g: s4(g5[20] >> 4),
        }
    }
}

/// `rtw_get_channel_group`.
#[must_use]
pub const fn channel_group(ch: u8, r: u8) -> usize {
    match ch {
        3..=5 | 44..=50 => 1,
        6..=8 | 52..=58 => 2,
        9..=11 | 60..=64 => 3,
        12 | 13 | 100..=106 => 4,
        14 => {
            if r <= rate::R11M {
                5
            } else {
                4
            }
        }
        108..=114 => 5,
        116..=122 => 6,
        124..=130 => 7,
        132..=138 => 8,
        140..=144 => 9,
        149..=155 => 10,
        157..=161 => 11,
        165..=171 => 12,
        173..=177 => 13,
        _ => 0,
    }
}

const fn is_mcs(r: u8) -> bool {
    r >= rate::MCS0
}

/// Base index from the eFuse (`rtw_phy_get_2g/5g_tx_power_index`, factor 1).
#[must_use]
pub fn base_index(e: &TxPwrEfuse, band: Band, bw: Bw, r: u8, ch: u8) -> u8 {
    let g = channel_group(ch, r);
    match band {
        Band::G2 => {
            let mut p = if r <= rate::R11M {
                e.cck_base[g.min(5)]
            } else {
                e.bw40_base_2g[g.min(4)]
            };
            if (rate::R6M..=rate::R54M).contains(&r) {
                p = p.wrapping_add_signed(e.ofdm_diff_2g);
            }
            if is_mcs(r) && bw == Bw::B20 {
                p = p.wrapping_add_signed(e.bw20_diff_2g);
            }
            p
        }
        Band::G5 => {
            let mut p = e.bw40_base_5g[g.min(13)];
            if !is_mcs(r) {
                return p.wrapping_add_signed(e.ofdm_diff_5g);
            }
            match bw {
                Bw::B20 => p = p.wrapping_add_signed(e.bw20_diff_5g),
                Bw::B40 => {}
                Bw::B80 => {
                    let lower = u16::from(e.bw40_base_5g[g.min(13)]);
                    let upper = u16::from(e.bw40_base_5g[(g + 1).min(13)]);
                    p = lower.midpoint(upper).to_le_bytes()[0];
                    p = p.wrapping_add_signed(e.bw80_diff_5g);
                }
            }
            p
        }
    }
}

/// Power-by-rate offsets relative to their section base
/// (`rtw_phy_tx_power_by_rate_config`), per band.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByRate {
    offset: [[i8; rate::N]; 2],
    /// Section base per band, indexed like `SECTIONS`.
    base: [[i8; 4]; 2],
}

/// BCD byte → decimal (`is_pwr_by_rate_dec`).
const fn bcd(v: u8) -> i8 {
    #[allow(clippy::cast_possible_wrap, reason = "BCD power values are below 100")]
    let d = ((v >> 4) * 10 + (v & 0x0F)) as i8;
    d
}

/// First rate of each TXAGC register of path A (0xC20..0xC44).
const fn first_rate(addr: u32) -> Option<u8> {
    Some(match addr {
        0xC20 => rate::R1M,
        0xC24 => rate::R6M,
        0xC28 => 0x08,
        0xC2C => rate::MCS0,
        0xC30 => 0x10,
        0xC34 => 0x14,
        0xC38 => 0x18,
        0xC3C => rate::VHT1SS_MCS0,
        0xC40 => 0x30,
        0xC44 => 0x34,
        _ => return None,
    })
}

impl ByRate {
    /// Parse `rtw8821a_bb_pg` (`rtw_parse_tbl_bb_pg`, path A) and make the
    /// offsets relative.
    #[must_use]
    pub fn new() -> Self {
        let mut offset = [[0i8; rate::N]; 2];
        let mut words = table::BB_PG.words();
        while let (Some(w0), Some(w1), Some(w2), Some(w3), Some(w4), Some(w5)) = (
            words.next(),
            words.next(),
            words.next(),
            words.next(),
            words.next(),
            words.next(),
        ) {
            let row = [w0, w1, w2, w3, w4, w5];
            let (band, path, addr, data) = (row[0] as usize, row[1], row[3], row[4 + 1]);
            let Some(first) = first_rate(addr) else {
                continue;
            };
            if path != 0 || band > 1 {
                continue;
            }
            for (i, b) in data.to_le_bytes().iter().enumerate() {
                let r = usize::from(first) + i;
                if r < rate::N {
                    offset[band][r] = bcd(*b);
                }
            }
        }
        let mut base = [[0i8; 4]; 2];
        for band in 0..2 {
            for (k, &(_, first, last, b)) in SECTIONS.iter().enumerate() {
                let bv = offset[band][usize::from(b)];
                base[band][k] = bv;
                for r in first..=last {
                    offset[band][usize::from(r)] -= bv;
                }
            }
        }
        Self { offset, base }
    }

    #[must_use]
    pub fn offset(&self, band: Band, r: u8) -> i8 {
        self.offset[band as usize][usize::from(r)]
    }

    fn base(&self, band: Band, section: u8) -> i8 {
        let k = SECTIONS.iter().position(|s| s.0 == section).unwrap_or(0);
        self.base[band as usize][k]
    }
}

impl Default for ByRate {
    fn default() -> Self {
        Self::new()
    }
}

/// Center channel per bandwidth (`hal->cch_by_bw`): 20 MHz = primary.
pub type ChByBw = [u8; 3];

/// Limit from the table as the driver stores it (`rtw_phy_set_tx_power_limit`):
/// `max` when absent, WW = minimum of all domains.
fn table_limit(regd: Regd, band: Band, bw: usize, rs: u8, ch: u8) -> i8 {
    let max = MAX_POWER_INDEX_S8;
    let mut lmt = max;
    for e in RTW8821A_TXPWR_LMT {
        let ok_regd = regd == Regd::Ww || e[0] == regd as u8;
        if ok_regd && e[1] == band as u8 && usize::from(e[2]) == bw && e[3] == rs && e[4] == ch {
            // Table values are 0..=63 (unsigned in the source table).
            lmt = lmt.min(i8::try_from(e[5]).unwrap_or(max));
        }
    }
    lmt
}

/// Stored limit after `rtw_xref_txpwr_lmt`: on 5 GHz at 20/40 MHz an absent
/// HT 1SS limit takes the VHT 1SS one and vice versa.
fn stored_limit(regd: Regd, band: Band, bw: usize, rs: u8, ch: u8) -> i8 {
    let max = MAX_POWER_INDEX_S8;
    let lmt = table_limit(regd, band, bw, rs, ch);
    let other = match rs {
        2 => 4,
        4 => 2,
        _ => return lmt,
    };
    if band == Band::G5 && bw <= 1 && lmt == max {
        table_limit(regd, band, bw, other, ch)
    } else {
        lmt
    }
}

/// Regulatory limit relative to the section base
/// (`rtw_phy_get_tx_power_limit`): minimum over 20 MHz up to `bw` (CCK/OFDM
/// at 20 MHz only, HT up to 40 MHz). An absent entry is `max − base`, as in
/// the driver (`rtw_phy_tx_power_limit_config` subtracts from every entry).
#[must_use]
pub fn limit(by_rate: &ByRate, regd: Regd, band: Band, bw: Bw, r: u8, ch_by_bw: ChByBw) -> i8 {
    let max = MAX_POWER_INDEX_S8;
    let Some((rs, _)) = section_of(r) else {
        return max;
    };
    let top = match rs {
        0 | 1 => 0,
        2 => (bw as usize).min(1),
        _ => bw as usize,
    };
    let base = by_rate.base(band, rs);
    ch_by_bw
        .iter()
        .enumerate()
        .take(top + 1)
        .map(|(cur_bw, &ch)| stored_limit(regd, band, cur_bw, rs, ch) - base)
        .fold(max, i8::min)
}

/// Transmit power state of path A: eFuse calibration, by-rate offsets and
/// the regulatory domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxPower {
    pub efuse: TxPwrEfuse,
    pub by_rate: ByRate,
    pub regd: Regd,
    /// Power-tracking remnants (`txagc_remnant_cck/ofdm`, set by
    /// [`crate::pwrtrack`]).
    pub remnant_cck: i8,
    pub remnant_ofdm: i8,
}

impl TxPower {
    #[must_use]
    pub fn new(log: &[u8; crate::efuse::LOG_SIZE], regd: Regd) -> Self {
        Self {
            efuse: TxPwrEfuse::from_map(log),
            by_rate: ByRate::new(),
            regd,
            remnant_cck: 0,
            remnant_ofdm: 0,
        }
    }

    /// Index for one rate (`rtw_phy_get_tx_power_index`, no SAR): base +
    /// min(by-rate, limit) + remnant in `u8` arithmetic as in C, at most 0x3F.
    #[must_use]
    pub fn index(&self, band: Band, bw: Bw, r: u8, ch_by_bw: ChByBw) -> u8 {
        let center = ch_by_bw[bw as usize];
        let base = base_index(&self.efuse, band, bw, r, center);
        let off = self.by_rate.offset(band, r).min(limit(
            &self.by_rate,
            self.regd,
            band,
            bw,
            r,
            ch_by_bw,
        ));
        let remnant = if r <= rate::R11M {
            self.remnant_cck
        } else {
            self.remnant_ofdm
        };
        base.wrapping_add_signed(off)
            .wrapping_add_signed(remnant)
            .min(MAX_POWER_INDEX)
    }

    /// Indices of all 1T1R rates (`rtw_phy_set_tx_power_level`; the driver
    /// fills the whole table even while scanning).
    #[must_use]
    pub fn table(&self, band: Band, bw: Bw, ch_by_bw: ChByBw) -> [u8; rate::N] {
        let mut tbl = [0u8; rate::N];
        for &(_, first, last, _) in &SECTIONS {
            for r in first..=last {
                tbl[usize::from(r)] = self.index(band, bw, r, ch_by_bw);
            }
        }
        tbl
    }

    /// Compute and write the TXAGC registers of path A
    /// (`rtw88xxa_set_tx_power_index` + `tx_power_training`). CCK is skipped
    /// on 5 GHz; while scanning only CCK/OFDM are written.
    ///
    /// # Errors
    /// I/O error.
    pub async fn apply<I: RegIo>(
        &self,
        io: &mut I,
        band: Band,
        bw: Bw,
        ch_by_bw: ChByBw,
        scanning: bool,
    ) -> Result<[u8; rate::N], I::Error> {
        let tbl = self.table(band, bw, ch_by_bw);
        let mut word = 0u32;
        for &(rs, first, last, _) in &SECTIONS {
            if band == Band::G5 && rs == 0 || scanning && rs > 1 {
                continue;
            }
            for r in first..=last {
                word |= u32::from(tbl[usize::from(r)]) << ((r & 3) * 8);
                let mcs9 = r == rate::VHT1SS_MCS9;
                if r & 3 == 3 || mcs9 {
                    let mut idx = u16::from(r & 0xFC);
                    if r >= rate::VHT1SS_MCS0 {
                        idx -= 0x10;
                    }
                    let mask = if mcs9 { 0xFFFF } else { 0xFFFF_FFFF };
                    io.write32_mask(REG_TXAGC_A + idx, mask, word).await?;
                    word = 0;
                }
            }
        }
        io.write32_mask(
            REG_TX_PWR_TRAINING_A,
            0xFF_FFFF,
            training(tbl[usize::from(rate::MCS7)]),
        )
        .await?;
        Ok(tbl)
    }
}

/// Power training levels from the MCS7 index (u32 arithmetic as in the
/// driver, including its wrap-around below 10).
#[must_use]
pub fn training(mcs7: u8) -> u32 {
    let mut level = u32::from(mcs7);
    let mut data = 0u32;
    for (shift, step) in [(0u32, 10u32), (8, 8), (16, 6)] {
        level = level.wrapping_sub(step);
        data |= level.max(2).wrapping_shl(shift);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_rate_relative_to_section_base() {
        let b = ByRate::new();
        // 2.4 GHz C20 = 0x32343638 → 1M 38, 2M 36, 5.5M 34, 11M 32 (base).
        assert_eq!(b.offset(Band::G2, rate::R1M), 6);
        assert_eq!(b.offset(Band::G2, rate::R11M), 0);
        assert_eq!(b.base(Band::G2, 0), 32);
        // OFDM base 54M: C28 = 0x28303234 → 54M = 28.
        assert_eq!(b.base(Band::G2, 1), 28);
        // VHT base is MCS7 (C40 byte 3 = 0x24).
        assert_eq!(b.base(Band::G5, 4), 24);
        assert_eq!(b.offset(Band::G5, rate::VHT1SS_MCS9), 20 - 24);
    }

    #[test]
    fn training_levels() {
        // 0x30 → 0x26, 0x1E, 0x18.
        assert_eq!(training(0x30), 0x0018_1E26);
        // 0x14: 0x0A, 0x02, then the u32 wraps (as in the driver) → 0xFC.
        assert_eq!(training(0x14) & 0xFF_FFFF, 0x00FC_020A);
    }

    #[test]
    fn groups_and_nibbles() {
        assert_eq!(channel_group(1, rate::R6M), 0);
        assert_eq!(channel_group(14, rate::R1M), 5);
        assert_eq!(channel_group(14, rate::R6M), 4);
        assert_eq!(channel_group(36, rate::MCS0), 0);
        assert_eq!(channel_group(149, rate::MCS0), 10);
        assert_eq!(s4(0x0F), -1);
        assert_eq!(s4(0x07), 7);
    }

    #[test]
    fn limits_are_relative_and_minimum() {
        let b = ByRate::new();
        let ch: ChByBw = [1, 3, 0];
        // OFDM on channel 1: FCC/MKK/ETSI rows exist; WW is the minimum.
        let ww = limit(&b, Regd::Ww, Band::G2, Bw::B20, rate::R6M, ch);
        for r in [Regd::Fcc, Regd::Mkk, Regd::Etsi] {
            assert!(limit(&b, r, Band::G2, Bw::B20, rate::R6M, ch) >= ww);
        }
        assert!(ww < MAX_POWER_INDEX as i8, "a limit applies");
        // Absent entry (channel 15 does not exist): max minus the OFDM base.
        let none = limit(&b, Regd::Etsi, Band::G2, Bw::B20, rate::R6M, [15, 0, 0]);
        assert_eq!(none, MAX_POWER_INDEX as i8 - b.base(Band::G2, 1));
    }

    #[test]
    fn index_is_base_plus_bounded_offset() {
        let mut map = [0xFFu8; crate::efuse::LOG_SIZE];
        map[0x10..0x16].fill(0x2A); // CCK base
        map[0x16..0x1B].fill(0x2C); // 2.4 GHz BW40 base
        map[0x1B] = 0xFE; // ht_1s: bw20 (high nibble) −1, ofdm (low) −2
        let e = TxPwrEfuse::from_map(&map);
        assert_eq!((e.bw20_diff_2g, e.ofdm_diff_2g), (-1, -2));
        let b = ByRate::new();
        let ch: ChByBw = [6, 0, 0];
        let mut pwr = TxPower {
            efuse: e,
            by_rate: b.clone(),
            regd: Regd::Etsi,
            remnant_cck: 0,
            remnant_ofdm: 0,
        };
        let cck = pwr.index(Band::G2, Bw::B20, rate::R1M, ch);
        let off = b.offset(Band::G2, rate::R1M).min(limit(
            &b,
            Regd::Etsi,
            Band::G2,
            Bw::B20,
            rate::R1M,
            ch,
        ));
        assert_eq!(i16::from(cck), (0x2Ai16 + i16::from(off)).min(0x3F));
        let mcs = pwr.index(Band::G2, Bw::B20, rate::MCS0, ch);
        let off = b.offset(Band::G2, rate::MCS0).min(limit(
            &b,
            Regd::Etsi,
            Band::G2,
            Bw::B20,
            rate::MCS0,
            ch,
        ));
        assert_eq!(i16::from(mcs), (0x2Ci16 - 1 + i16::from(off)).min(0x3F));
        // Remnant: OFDM/HT only; a sum below zero wraps in u8 and ends at 0x3F (C).
        pwr.remnant_ofdm = -3;
        assert_eq!(pwr.index(Band::G2, Bw::B20, rate::MCS0, ch), mcs - 3);
        assert_eq!(pwr.index(Band::G2, Bw::B20, rate::R1M, ch), cck);
        pwr.remnant_ofdm = -100;
        assert_eq!(
            pwr.index(Band::G2, Bw::B20, rate::MCS0, ch),
            MAX_POWER_INDEX
        );
    }
}
