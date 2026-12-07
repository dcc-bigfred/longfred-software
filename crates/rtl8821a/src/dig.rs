//! Dynamic initial gain and CCK packet detection of the 8821A (rtw88
//! `phy.c` `rtw_phy_dig`, `rtw_phy_cck_pd`, `rtw_phy_cck_pd_set`;
//! `rtw88xxa_false_alarm_statistics`), path A.
//!
//! The driver runs it from its 2 s watchdog, not while scanning; during a
//! scan the gain is set for maximum coverage and restored afterwards.
//! `min_rssi` is the averaged RSSI (0–100) of the associated AP, from the RX
//! path (WR3); `None` when not associated (the driver's `U8_MAX`).

use crate::hci::RegIo;
use crate::phy::Band;

const REG_RXPSEL: u16 = 0x0808;
const REG_FAS: u16 = 0x09A4;
const REG_CCK_PD_TH: u16 = 0x0A0A;
const REG_CCK0_FAREPORT: u16 = 0x0A2C;
const REG_FA_CCK: u16 = 0x0A5C;
const REG_CNTRST: u16 = 0x0B58;
const REG_RXIGI_A: u16 = 0x0C50;
const REG_FA_OFDM: u16 = 0x0F48;
/// `rtw8821a_dig[0].mask`.
const IGI_MASK: u32 = 0x7F;

const PERF_FA_TH: [u16; 3] = [750, 500, 250];
const CVRG_FA_TH: [u16; 3] = [5000, 4000, 2000];
const PERF_MAX: u8 = 0x5A;
const PERF_MID: u8 = 0x40;
/// `dig_min` of the 8821A.
const PERF_MIN: u8 = 0x20;
const CVRG_MAX: u8 = 0x2A;
const CVRG_MID: u8 = 0x26;
/// `DIG_CVRG_MIN`: also the scan gain (`rtw_phy_dig_set_max_coverage`).
pub const CVRG_MIN: u8 = 0x1C;
const RSSI_GAIN_OFFSET: u8 = 15;

/// `CCK_PD_LV0..4` thresholds (`rtw_phy_cck_pd_set`).
const CCK_PD: [u8; 5] = [0x40, 0x83, 0xCD, 0xDD, 0xED];
const CCK_PD_LV_MAX: u8 = 5;
const CCK_FA_AVG_RESET: u32 = u32::MAX;

/// `clamp_t`: `min(max(v, lo), hi)` (no panic when `lo > hi`).
fn clamp(v: u8, lo: u8, hi: u8) -> u8 {
    v.max(lo).min(hi)
}

/// DIG and CCK PD state (`rtw_dm_info` fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dig {
    igi: [u8; 4],
    fa: [u16; 4],
    bitmap: u8,
    damping: bool,
    damping_cnt: u8,
    damping_rssi: u8,
    min_rssi: u8,
    pre_min_rssi: u8,
    cck_fa_avg: u32,
    cck_pd_lv: u8,
}

impl Dig {
    /// `rtw_phy_dig_init` + `rtw_phy_cck_pd_init`: current gain from the BB.
    ///
    /// # Errors
    /// I/O error.
    pub async fn new<I: RegIo>(io: &mut I) -> Result<Self, I::Error> {
        #[allow(clippy::cast_possible_truncation, reason = "7-bit field")]
        let igi = io.read32_mask(REG_RXIGI_A, IGI_MASK).await? as u8;
        Ok(Self {
            igi: [igi, 0, 0, 0],
            fa: [0; 4],
            bitmap: 0,
            damping: false,
            damping_cnt: 0,
            damping_rssi: 0,
            min_rssi: 0,
            pre_min_rssi: 0,
            cck_fa_avg: CCK_FA_AVG_RESET,
            cck_pd_lv: 0,
        })
    }

    /// Current initial gain (last written).
    #[must_use]
    pub fn igi(&self) -> u8 {
        self.igi[0]
    }

    /// `rtw_phy_dig_write` (path A, no separate CCK gain on the 8821A).
    async fn write<I: RegIo>(io: &mut I, igi: u8) -> Result<(), I::Error> {
        io.write32_mask(REG_RXIGI_A, IGI_MASK, u32::from(igi)).await
    }

    /// Scan start (`rtw_phy_dig_set_max_coverage`).
    ///
    /// # Errors
    /// I/O error.
    pub async fn scan_start<I: RegIo>(&self, io: &mut I) -> Result<(), I::Error> {
        Self::write(io, CVRG_MIN).await
    }

    /// Scan end (`rtw_phy_dig_reset`): the last DIG value again.
    ///
    /// # Errors
    /// I/O error.
    pub async fn scan_end<I: RegIo>(&self, io: &mut I) -> Result<(), I::Error> {
        Self::write(io, self.igi[0]).await
    }

    /// One watchdog round (`rtw_phy_statistics` false alarms and RSSI,
    /// `rtw_phy_dig`, `rtw_phy_cck_pd`).
    ///
    /// # Errors
    /// I/O error.
    pub async fn step<I: RegIo>(
        &mut self,
        io: &mut I,
        band: Band,
        min_rssi: Option<u8>,
    ) -> Result<(), I::Error> {
        let linked = min_rssi.is_some();
        self.pre_min_rssi = self.min_rssi;
        self.min_rssi = min_rssi.unwrap_or(u8::MAX);
        let (total_fa, cck_fa) = false_alarms(io).await?;
        if !self.check_damping() {
            self.dig(io, total_fa, linked).await?;
        }
        if band == Band::G2 {
            self.cck_pd(io, cck_fa, linked).await?;
        }
        Ok(())
    }

    /// `rtw_phy_dig_check_damping`: `true` = skip this round.
    fn check_damping(&mut self) -> bool {
        let (fa_lo, fa_hi) = (PERF_FA_TH[2], PERF_FA_TH[1]);
        if self.damping {
            let diff = self.min_rssi.abs_diff(self.damping_rssi);
            let cnt = self.damping_cnt;
            if diff > 3 || {
                self.damping_cnt = cnt.saturating_add(1);
                cnt > 20
            } {
                self.damping = false;
                return false;
            }
            return true;
        }
        let (g, f) = (&self.igi, &self.fa);
        let damping = match self.bitmap & 0xF {
            // down → up → down → up
            5 => {
                g[0] > g[1]
                    && g[2] > g[3]
                    && g[0] - g[1] >= 2
                    && g[2] - g[3] >= 2
                    && f[0] > fa_hi
                    && f[1] < fa_lo
                    && f[2] > fa_hi
                    && f[3] < fa_lo
            }
            // up → down → down → up
            9 => {
                g[0] > g[1]
                    && g[3] > g[2]
                    && g[0] - g[1] >= 4
                    && g[3] - g[2] >= 2
                    && f[0] > fa_hi
                    && f[1] < fa_lo
                    && f[2] < fa_lo
                    && f[3] > fa_hi
            }
            _ => false,
        };
        if damping {
            self.damping = true;
            self.damping_cnt = 0;
            self.damping_rssi = self.min_rssi;
        }
        damping
    }

    async fn dig<I: RegIo>(
        &mut self,
        io: &mut I,
        total_fa: u32,
        linked: bool,
    ) -> Result<(), I::Error> {
        #[allow(clippy::cast_possible_truncation, reason = "u16 in the driver")]
        let fa = total_fa as u16;
        let pre = self.igi[0];
        let (th, step) = if linked {
            let step = if self.pre_min_rssi > self.min_rssi {
                [6, 4, 2]
            } else {
                [4, 3, 2]
            };
            (PERF_FA_TH, step)
        } else {
            (CVRG_FA_TH, [4, 3, 2])
        };
        let mut cur = pre;
        if let Some(l) = th.iter().position(|&t| fa > t) {
            cur = cur.wrapping_add(step[l]);
        }
        cur = cur.wrapping_sub(2);
        // rtw_phy_dig_get_boundary
        let (max, mid, min, rssi) = if linked {
            (PERF_MAX, PERF_MID, PERF_MIN, self.min_rssi.max(PERF_MIN))
        } else {
            (CVRG_MAX, CVRG_MID, CVRG_MIN, CVRG_MIN)
        };
        let max = max.min(rssi.wrapping_add(RSSI_GAIN_OFFSET));
        let lower = clamp(rssi, min, mid);
        let upper = clamp(lower.wrapping_add(RSSI_GAIN_OFFSET), min, max);
        cur = clamp(cur, lower, upper);
        // rtw_phy_dig_recorder
        self.bitmap = (self.bitmap << 1 & 0xFE) | u8::from(cur > self.igi[0]);
        self.igi.copy_within(0..3, 1);
        self.igi[0] = cur;
        self.fa.copy_within(0..3, 1);
        self.fa[0] = fa;
        if cur != pre {
            Self::write(io, cur).await?;
        }
        Ok(())
    }

    /// `rtw_phy_cck_pd` with the 8821A `cck_pd_set` (type-1 levels by RSSI
    /// when associated).
    async fn cck_pd<I: RegIo>(
        &mut self,
        io: &mut I,
        cck_fa: u32,
        linked: bool,
    ) -> Result<(), I::Error> {
        self.cck_fa_avg = if self.cck_fa_avg == CCK_FA_AVG_RESET {
            cck_fa
        } else {
            (self.cck_fa_avg.wrapping_mul(3).wrapping_add(cck_fa)) >> 2
        };
        let avg = self.cck_fa_avg;
        let generic = |rssi: u8, igi: u8| -> u8 {
            if linked {
                if igi > 0x38 && rssi > 32 {
                    return 4;
                }
                if igi > 0x2A && rssi > 32 {
                    return 3;
                }
                if igi > 0x24 || rssi > 24 {
                    return 2;
                }
            }
            if avg > 1000 {
                1
            } else if avg < 500 {
                0
            } else {
                CCK_PD_LV_MAX
            }
        };
        let mut lvl = generic(self.min_rssi, self.igi[0]);
        if lvl >= CCK_PD_LV_MAX {
            return Ok(());
        }
        if linked {
            lvl = match self.min_rssi {
                61.. => 3,
                36..=60 => 2,
                21..=35 if avg > 500 => 2,
                21..=35 if avg < 250 => 1,
                21..=35 => return Ok(()),
                _ => 1,
            };
        }
        if lvl == self.cck_pd_lv {
            return Ok(());
        }
        self.cck_fa_avg = CCK_FA_AVG_RESET;
        self.cck_pd_lv = lvl;
        io.write8(REG_CCK_PD_TH, CCK_PD[usize::from(lvl)]).await
    }
}

/// `rtw88xxa_false_alarm_statistics` (counters used here) and the counter
/// resets: (total, CCK).
async fn false_alarms<I: RegIo>(io: &mut I) -> Result<(u32, u32), I::Error> {
    let cck_enable = io.read32(REG_RXPSEL).await? & (1 << 28) != 0;
    let cck = u32::from(io.read16(REG_FA_CCK).await?);
    let ofdm = u32::from(io.read16(REG_FA_OFDM).await?);
    let total = if cck_enable { ofdm + cck } else { ofdm };
    for (addr, bit, set_first) in [
        (REG_FAS, 17, true),
        (REG_CCK0_FAREPORT, 15, false),
        (REG_CNTRST, 0, true),
    ] {
        let v = io.read32(addr).await?;
        let (a, b) = if set_first {
            (v | 1 << bit, v & !(1 << bit))
        } else {
            (v & !(1 << bit), v | 1 << bit)
        };
        io.write32(addr, a).await?;
        io.write32(addr, b).await?;
    }
    Ok((total, cck))
}
