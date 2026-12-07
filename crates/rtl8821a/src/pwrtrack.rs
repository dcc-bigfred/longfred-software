//! Thermal power tracking of the 8821A (rtw88 `rtw8821a_pwr_track`,
//! `rtw88xxa_phy_pwrtrack`, `rtw88xxa_pwrtrack_set`, `phy.c` helpers),
//! path A.
//!
//! The driver calls it from its 2 s watchdog (not while scanning): one call
//! starts a thermal-meter reading, the next one evaluates it. The thermal
//! average is the kernel EWMA (`DECLARE_EWMA(thermal, 10, 4)`). A change of
//! the swing index rewrites `REG_TXSCALE_A`; what does not fit under the
//! rate's limit goes into the TX power index as a "remnant"
//! ([`crate::txpower::TxPower`]), after which the caller re-applies TX power.
//! A thermal drift of 8 or more since the last IQK asks for a new IQK.
//!
//! Re-create [`PwrTrack`] at power-on and on every band switch
//! (`rtw88xxa_pwrtrack_init` from `set_channel_bb_swing`).

use crate::hci::RegIo;
use crate::phy::{Band, PhyEfuse, read_rf, write_rf};
use crate::txpower::TxPower;

const REG_TXSCALE_A: u16 = 0x0C1C;
/// `GENMASK(31, 21)`.
const TXSCALE_MASK: u32 = 0xFFE0_0000;
const RF_T_METER: u8 = 0x42;
/// `RTW_PWR_TRK_TBL_SZ`.
const TBL_SZ: usize = 30;
/// `iqk_threshold` of the 8821A.
const IQK_THRESHOLD: u8 = 8;

/// `rtw88xxa_txscale_tbl`.
pub const TXSCALE: [u32; 37] = [
    0x081, 0x088, 0x090, 0x099, 0x0A2, 0x0AC, 0x0B6, 0x0C0, 0x0CC, 0x0D8, 0x0E5, 0x0F2, 0x101,
    0x110, 0x120, 0x131, 0x143, 0x156, 0x16A, 0x180, 0x197, 0x1AF, 0x1C8, 0x1E3, 0x200, 0x21E,
    0x23E, 0x261, 0x285, 0x2AB, 0x2D3, 0x2FE, 0x32B, 0x35C, 0x38E, 0x3C4, 0x3FE,
];

// `rtw8821a_rtw_pwr_track_tbl`, path A. In the source the CCK tables equal
// the 2.4 GHz OFDM ones and the three 5 GHz groups are identical with
// positive = negative, so three arrays cover every selection of
// `rtw_phy_config_swing_table`.
const SWING_2G_P: [u8; TBL_SZ] = [
    0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 12, 12, 12,
    12,
];
const SWING_2G_N: [u8; TBL_SZ] = [
    0, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 5, 6, 6, 6, 7, 7, 7, 8, 8, 8, 9, 9, 9, 10, 10, 10,
];
const SWING_5G: [u8; TBL_SZ] = [
    0, 0, 1, 2, 3, 3, 4, 5, 6, 6, 7, 8, 9, 9, 10, 11, 12, 12, 13, 14, 15, 15, 16, 16, 16, 16, 16,
    16, 16, 16,
];

/// Swing-index limit per TX rate (`rtw88xxa_pwrtrack_set`), `DESC_RATE*`.
#[must_use]
pub const fn tracking_limit(rate: u8) -> u8 {
    match rate {
        0x00..=0x03 => 32,
        0x04..=0x0A | 0x0F..=0x10 | 0x17..=0x18 | 0x2F..=0x30 | 0x39..=0x3A => 30,
        0x0B | 0x11..=0x13 | 0x19..=0x1B | 0x31..=0x32 | 0x3B..=0x3C => 28,
        0x0C..=0x0E | 0x14..=0x16 | 0x2C..=0x2E | 0x36..=0x38 => 34,
        0x33 | 0x3D => 26,
        0x35 | 0x3F => 22,
        _ => 24,
    }
}

/// What the caller has to do after [`PwrTrack::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Track {
    /// The remnant changed: apply TX power again
    /// ([`TxPower::apply`], `rtw_phy_set_tx_power_level`).
    pub tx_power: bool,
    /// Run [`crate::calib::do_iqk`].
    pub iqk: bool,
}

/// Power tracking state (`rtw_dm_info` fields of path A).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PwrTrack {
    thermal_efuse: u8,
    default_ofdm: u8,
    /// EWMA internal value (`<< 10`), 0 = empty.
    ewma: u32,
    thermal_k: u8,
    delta_last: i8,
    triggered: bool,
    init_trigger: bool,
}

impl PwrTrack {
    /// `rtw88xxa_pwrtrack_init` for `band` (default swing index from the
    /// eFuse BB swing).
    #[must_use]
    pub fn new(e: &PhyEfuse, band: Band) -> Self {
        let swing = e.bb_swing(band);
        let default_ofdm = TXSCALE
            .iter()
            .position(|&v| v == swing)
            .and_then(|i| u8::try_from(i).ok())
            .unwrap_or(24);
        Self {
            thermal_efuse: e.thermal_meter,
            default_ofdm,
            ewma: 0,
            thermal_k: e.thermal_meter,
            delta_last: 0,
            triggered: false,
            init_trigger: true,
        }
    }

    /// Kernel `ewma_thermal_add` (precision 10, weight 1/4) and read.
    fn ewma_add(&mut self, v: u8) -> u8 {
        let val = u32::from(v) << 10;
        self.ewma = if self.ewma == 0 {
            val
        } else {
            ((self.ewma << 2) - self.ewma + val) >> 2
        };
        u8::try_from(self.ewma >> 10).unwrap_or(u8::MAX)
    }

    /// One watchdog call (`rtw8821a_pwr_track`): `ch` selects the swing
    /// table, `tx_rate` (`DESC_RATE*` of the last transmissions) the limit.
    ///
    /// # Errors
    /// I/O error.
    pub async fn step<I: RegIo>(
        &mut self,
        io: &mut I,
        pwr: &mut TxPower,
        ch: u8,
        tx_rate: u8,
    ) -> Result<Track, I::Error> {
        if !self.triggered {
            write_rf(io, RF_T_METER, 0x3_0000, 0x03).await?;
            self.triggered = true;
            return Ok(Track::default());
        }
        self.triggered = false;
        if self.thermal_efuse == 0xFF {
            return Ok(Track::default());
        }
        #[allow(clippy::cast_possible_truncation, reason = "6-bit field")]
        let thermal = read_rf(io, RF_T_METER, 0xFC00).await? as u8;
        let avg = self.ewma_add(thermal);
        let mut out = Track::default();
        if avg.abs_diff(self.thermal_k) >= IQK_THRESHOLD {
            self.thermal_k = avg;
            out.iqk = true;
        }
        if self.init_trigger {
            self.init_trigger = false;
        } else if avg == thermal {
            return Ok(out);
        }
        let delta = usize::from(avg.abs_diff(self.thermal_efuse)).min(TBL_SZ - 1);
        let (p, n) = if ch > 14 {
            (&SWING_5G, &SWING_5G)
        } else {
            (&SWING_2G_P, &SWING_2G_N)
        };
        #[allow(clippy::cast_possible_wrap, reason = "table values ≤ 16")]
        let idx = if avg > self.thermal_efuse {
            p[delta] as i8
        } else {
            -(n[delta] as i8)
        };
        let remnant_pre = pwr.remnant_ofdm;
        if idx != self.delta_last {
            self.delta_last = idx;
            self.set(io, pwr, idx, tx_rate).await?;
        }
        out.tx_power = remnant_pre != pwr.remnant_ofdm;
        Ok(out)
    }

    /// `rtw88xxa_pwrtrack_set` (u8 / s8 arithmetic as in C; the 8821A
    /// `default_cck_index` is 0).
    #[allow(clippy::cast_possible_wrap, reason = "s8 assignment as in C")]
    async fn set<I: RegIo>(
        &self,
        io: &mut I,
        pwr: &mut TxPower,
        delta: i8,
        tx_rate: u8,
    ) -> Result<(), I::Error> {
        let limit = tracking_limit(tx_rate);
        let cck = 0u8.wrapping_add_signed(delta);
        let mut ofdm = self.default_ofdm.wrapping_add_signed(delta);
        if ofdm > limit {
            pwr.remnant_cck = cck.wrapping_sub(limit) as i8;
            pwr.remnant_ofdm = ofdm.wrapping_sub(limit) as i8;
            ofdm = limit;
        } else if ofdm == 0 {
            pwr.remnant_cck = cck as i8;
            pwr.remnant_ofdm = 0;
        } else {
            pwr.remnant_cck = 0;
            pwr.remnant_ofdm = 0;
        }
        let scale = TXSCALE[usize::from(ofdm).min(TXSCALE.len() - 1)];
        io.write32_mask(REG_TXSCALE_A, TXSCALE_MASK, scale).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewma_matches_kernel() {
        let e = PhyEfuse::from_map(&[0xFF; crate::efuse::LOG_SIZE]);
        let mut t = PwrTrack::new(&e, Band::G2);
        assert_eq!(t.default_ofdm, 24, "0xFF swing → 0x200");
        assert_eq!(t.ewma_add(40), 40);
        // (40·1024·3 + 48·1024) / 4 = 42·1024.
        assert_eq!(t.ewma_add(48), 42);
    }

    #[test]
    fn limits() {
        assert_eq!(tracking_limit(0x00), 32);
        assert_eq!(tracking_limit(0x0B), 28);
        assert_eq!(tracking_limit(0x0C), 34);
        assert_eq!(tracking_limit(0x33), 26);
        assert_eq!(tracking_limit(0x34), 24);
        assert_eq!(tracking_limit(0x35), 22);
    }
}
