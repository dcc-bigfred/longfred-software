//! Dynamic mechanisms of the 8852B BB, set-up part (rtw89 `phy.c`
//! `rtw89_phy_dm_init` for an AX chip, PHY 0, no DBCC): thermal statistics,
//! the environment monitor (CCX / IFS-CLM: false alarm and channel load
//! counters, used by DIG), the PHY status IE bitmaps (RSSI / CFO reports in
//! the RX path), DIG reset (packet detection thresholds), CFO (crystal cap
//! from the eFuse, DCFO compensation), EDCCA and the UL TB band edge.
//!
//! What `dm_init` does not do on the 8852B: NHM (`support_noise` off), BB
//! wrapper and channel info (`NULL` in `rtw89_phy_gen_ax`), RFE GPIO
//! (`NULL`), antenna diversity (one-path chips only), IGI gain codes
//! (`support_igi` only on 8852A cut ≤ B).
//!
//! The periodic part ([`track`], every 2 s as `rtw89_track_work`):
//! thermal average, environment monitor, DIG, DPK tracking, CFO, EDCCA. Its
//! inputs from the RX path (WX3) are the link RSSI and the per-packet CFO
//! ([`Dm::cfo_parse`]). Not ported: the CFO "enhance" mode with its own
//! timer (`tx_throughput` ≥ 100 Mbps), UL TB waveform control and TX path
//! diversity (HE trigger frames / traffic statistics), rate adaptation
//! (firmware, WX3), SAR / thermal protection (no SAR source, no quirk).

use crate::hci::RegIo;
use crate::ops::{Op, OpError, run};
use crate::phy_init::{self as phy, CR_BASE, RfBusy, read_rf};
use crate::power::{PowerError, read_xtal_si, write_xtal_si};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `CHIP_CAV`.
const CHIP_CAV: u8 = 0;
/// `CFO_BOUND`.
const CFO_BOUND: u8 = 64;
/// `rssi_nolink`.
pub const RSSI_NOLINK: u8 = 22;
/// `pd_low_th_offset`, `PD_TH_SB_FLTR_CMP_VAL` (AX), `PD_TH_BW40_CMP_VAL`,
/// `PD_TH_MIN_RSSI`, `PD_TH_MAX_RSSI`, `CCKPD_TH_MIN_RSSI`, `IGI_RSSI_MAX`.
const PD_LOW_TH_OFST: u8 = 16;
const PD_TH_SB_FLTR: u8 = 7;
const PD_TH_BW40: u8 = 3;
const PD_TH_MIN_RSSI: u8 = 8;
const PD_TH_MAX_RSSI: u8 = 70;
const CCKPD_TH_MIN_RSSI: i8 = -18;
const IGI_RSSI_MAX: i32 = 110;

/// Failure of the set-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmError<E> {
    Io(E),
    /// SWSI (RF) or crystal SI busy.
    Busy,
}

impl<E> From<E> for DmError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

impl<E> From<OpError<E>> for DmError<E> {
    fn from(e: OpError<E>) -> Self {
        match e {
            OpError::Io(e) => Self::Io(e),
            OpError::Busy => Self::Busy,
        }
    }
}

impl<E> From<PowerError<E>> for DmError<E> {
    fn from(e: PowerError<E>) -> Self {
        match e {
            PowerError::Io(e) => Self::Io(e),
            _ => Self::Busy,
        }
    }
}

/// `DECLARE_EWMA(thermal, 4, 4)`: precision 4 bits, weight ¼.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EwmaThermal(u32);

impl EwmaThermal {
    /// `ewma_thermal_add`.
    pub fn add(&mut self, v: u8) {
        let v = u32::from(v) << 4;
        self.0 = if self.0 == 0 {
            v
        } else {
            ((self.0 << 2) - self.0 + v) >> 2
        };
    }

    /// `ewma_thermal_read`.
    #[must_use]
    pub fn read(&self) -> u32 {
        self.0 >> 4
    }
}

/// `struct rtw89_cfo_tracking_info` (set-up fields).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cfo {
    pub crystal_cap_default: u8,
    pub crystal_cap: u8,
    pub def_x_cap: u8,
    pub x_cap_ub: u8,
    pub x_cap_lb: u8,
    pub x_cap_ofst: i8,
    pub is_adjust: bool,
    pub divergence_lock_en: bool,
    pub lock_cnt: u8,
    /// Statistics since the last `cfo_dm` (one station: `cfo_tail` /
    /// `cfo_cnt` of its MAC ID).
    pub tail: i32,
    pub cnt: i32,
    pub packet_count: u32,
    pub dcfo_avg: i32,
}

/// `struct rtw89_dig_info` (fields the 8852B uses: no IGI gain codes).
#[allow(clippy::struct_excessive_bools, reason = "the flags of rtw89_dig_info")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dig {
    /// RSSI of the link (`rssi_min >> 1`), [`RSSI_NOLINK`] without one.
    pub igi_rssi: u8,
    pub igi_fa_rssi: u8,
    pub fa_rssi_ofst: u8,
    pub dyn_igi_max: u8,
    pub dyn_igi_min: u8,
    pub dyn_pd_th_max: u8,
    pub dyn_pd_th_en: bool,
    pub is_linked_pre: bool,
    /// `fa_th` of the band and link state.
    pub fa_th: [u16; 4],
    /// Last OFDM PD lower bound written (`bak_dig`).
    pub bak_dig: u32,
    pub noisy_lv: u8,
    /// Skip one DIG run (set after a scan).
    pub bypass_dig: bool,
    /// DIG paused while joining (`rtw89_phy_dig_suspend`).
    pub pause_dig: bool,
}

/// The dynamic mechanism state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dm {
    /// `phystat.avg_thermal` per path.
    pub thermal: [EwmaThermal; 2],
    pub last_thermal_max: u8,
    pub cfo: Cfo,
    pub dig: Dig,
    /// `support_cckpd` (not on cut A).
    pub cckpd: bool,
    /// IFS-CLM thresholds (`ifs_clm_th_l` / `_h`, 32 µs units).
    pub ifs_th_l: [u16; 4],
    pub ifs_th_h: [u16; 4],
    /// `ul_tb_info.def_if_bandedge`.
    pub def_if_bandedge: bool,
    /// CCX period and unit (`ccx_period`, `ccx_unit_idx`), IFS-CLM
    /// monitor time.
    pub ccx_period: u16,
    pub ccx_unit: u8,
    pub ifs_mntr_ms: u16,
    /// `ifs_clm_cck_fa_permil`, `ifs_clm_ofdm_fa_permil`.
    pub cck_fa_permil: u16,
    pub ofdm_fa_permil: u16,
    /// `edcca_bak.th_old`.
    pub edcca_th_old: u8,
    /// `edcca_bak` `a`, `p`, `ppdu` saved for a scan.
    pub edcca_bak: [u32; 3],
}

/// `IFS_CLM_TH0_UPPER` µs and `IFS_CLM_TH_MUL` with the 32 µs CCX unit
/// (`rtw89_phy_ccx_us_to_idx`: µs >> (log2 `CCX_US_BASE_RATIO` + 3)).
const fn ifs_clm_th() -> ([u16; 4], [u16; 4]) {
    let mut l = [0u16; 4];
    let mut h = [0u16; 4];
    let mut us: u32 = 64;
    let mut i = 0;
    while i < 4 {
        #[allow(clippy::cast_possible_truncation, reason = "≤ 128")]
        {
            h[i] = (us >> 5) as u16;
        }
        if i > 0 {
            l[i] = h[i - 1] + 1;
        }
        us *= 4;
        i += 1;
    }
    (l, h)
}
const IFS_TH: ([u16; 4], [u16; 4]) = ifs_clm_th();

/// `rtw89_phy_ccx_top_setting_init` and `rtw89_phy_ifs_clm_setting_init`
/// (`RTW89_IFS_CLM_INIT`).
const ENV_MONITOR: [Op; 17] = {
    let (l, h) = IFS_TH;
    [
        Op::Bb(R_CCX, B_CCX_EN_MSK, 1),
        Op::Bb(R_CCX, B_CCX_TRIG_OPT_MSK, 1),
        Op::Bb(R_CCX, B_MEASUREMENT_TRIG_MSK, 1),
        // RTW89_CCX_EDCCA_BW20_0
        Op::Bb(R_CCX, B_CCX_EDCCA_OPT_MSK, 0),
        Op::Bb(R_IFS_T1, B_IFS_T1_TH_LOW_MSK, l[0] as u32),
        Op::Bb(R_IFS_T2, B_IFS_T2_TH_LOW_MSK, l[1] as u32),
        Op::Bb(R_IFS_T3, B_IFS_T3_TH_LOW_MSK, l[2] as u32),
        Op::Bb(R_IFS_T4, B_IFS_T4_TH_LOW_MSK, l[3] as u32),
        Op::Bb(R_IFS_T1, B_IFS_T1_TH_HIGH_MSK, h[0] as u32),
        Op::Bb(R_IFS_T2, B_IFS_T2_TH_HIGH_MSK, h[1] as u32),
        Op::Bb(R_IFS_T3, B_IFS_T3_TH_HIGH_MSK, h[2] as u32),
        Op::Bb(R_IFS_T4, B_IFS_T4_TH_HIGH_MSK, h[3] as u32),
        Op::Bb(R_IFS_COUNTER, B_IFS_COLLECT_EN, 1),
        Op::Bb(R_IFS_T1, B_IFS_T1_EN_MSK, 1),
        Op::Bb(R_IFS_T2, B_IFS_T2_EN_MSK, 1),
        Op::Bb(R_IFS_T3, B_IFS_T3_EN_MSK, 1),
        Op::Bb(R_IFS_T4, B_IFS_T4_EN_MSK, 1),
    ]
};

/// `RTW89_PHYSTS_IE01_CMN_OFDM`, `IE04..IE07_CMN_EXT_PATH_A..D`,
/// `IE13_DL_MU_DEF`, `IE20_DBG_OFDM_FD_USER_SEG_0`.
const IE01: u32 = 1 << 1;
const IE04_07: u32 = 0xF << 4;
const IE13: u32 = 1 << 13;
const IE20: u32 = 1 << 20;

/// Bits (cleared, set) of IE bitmap `i` (`enum rtw89_phy_status_bitmap`)
/// in `__rtw89_physts_parsing_init` (not monitor mode).
const fn physts_bits(i: u32) -> (u32, u32) {
    match i {
        // RTW89_HE_MU, RTW89_VHT_MU
        6 | 7 => (0, IE13),
        // RTW89_TRIG_BASE_PPDU
        10 => (0, IE13 | IE01),
        // RTW89_CCK_PKT
        11 => (IE04_07, IE01),
        // RTW89_LEGACY_OFDM_PKT
        12 => (IE04_07, 0),
        // RTW89_HT_PKT .. RTW89_HE_PKT
        13..=15 => (IE04_07, IE20),
        _ => (0, 0),
    }
}

/// `rtw89_physts_enable_fail_report(false)`, then every IE bitmap but
/// `RTW89_RSVD_9` and (AX) `RTW89_EHT_PKT` read, changed and written back;
/// pages after the reserved one move down by one
/// (`rtw89_physts_ie_page_valid`).
const PHYSTS: [Op; 17] = {
    let mut ops = [Op::Delay(0); 17];
    ops[0] = Op::BbSet(R_PLCP_HISTOGRAM, B_STS_DIS_TRIG_BY_FAIL);
    ops[1] = Op::BbSet(R_PLCP_HISTOGRAM, B_STS_DIS_TRIG_BY_BRK);
    let mut n = 2;
    let mut i = 0;
    while i < 16 {
        if i != 9 {
            let page = if i > 9 { i - 1 } else { i };
            let (clr, set) = physts_bits(i);
            ops[n] = Op::Rmw(
                CR_BASE + R_PHY_STS_BITMAP_ADDR_START + (page << 2),
                clr,
                set,
            );
            n += 1;
        }
        i += 1;
    }
    ops
};

/// `rtw89_phy_dig_sdagc_follow_pagc_config` (AX).
const fn sdagc(en: bool) -> [Op; 4] {
    let v = en as u32;
    [
        Op::Bb(
            R_PATH0_P20_FOLLOW_BY_PAGCUGC_V2,
            B_PATH0_P20_FOLLOW_BY_PAGCUGC_EN_MSK,
            v,
        ),
        Op::Bb(
            R_PATH0_S20_FOLLOW_BY_PAGCUGC_V2,
            B_PATH0_S20_FOLLOW_BY_PAGCUGC_EN_MSK,
            v,
        ),
        Op::Bb(
            R_PATH1_P20_FOLLOW_BY_PAGCUGC_V2,
            B_PATH1_P20_FOLLOW_BY_PAGCUGC_EN_MSK,
            v,
        ),
        Op::Bb(
            R_PATH1_S20_FOLLOW_BY_PAGCUGC_V2,
            B_PATH1_S20_FOLLOW_BY_PAGCUGC_EN_MSK,
            v,
        ),
    ]
}

/// `rtw89_dcfo_comp_init` (`cfo_hw_comp`) and `__rtw89_phy_edcca_init`.
const CFO_EDCCA: [Op; 4] = [
    Op::Bb(R_DCFO_OPT, B_DCFO_OPT_EN, 1),
    Op::Bb(R_DCFO_WEIGHT, B_DCFO_WEIGHT_MSK, 8),
    Op::M32(R_AX_PWR_UL_CTRL2, B_AX_PWR_UL_CFO_MASK, 0x6),
    Op::Bb(R_TX_COLLISION_T2R_ST, B_TX_COLLISION_T2R_ST_M, 0x29),
];

/// `rtw89_phy_dig_cal_under_region` (AX).
const fn under_region(bw40: bool) -> u8 {
    PD_LOW_TH_OFST + PD_TH_SB_FLTR + if bw40 { PD_TH_BW40 } else { 0 }
}

impl Dig {
    /// `rtw89_phy_dig_dyn_pd_th`: the OFDM PD lower bound and spatial
    /// reuse, and with `cckpd` the CCK RSSI limit (4 writes).
    #[must_use]
    pub fn dyn_pd_th(&mut self, rssi: u8, enable: bool, bw40: bool, cckpd: bool) -> [Op; 4] {
        let ur = under_region(bw40);
        // __rtw89_phy_dig_dyn_pd_th
        self.dyn_pd_th_max = self.igi_rssi;
        let final_rssi = rssi.min(self.igi_rssi);
        let ofdm_cca_th = final_rssi.clamp(PD_TH_MIN_RSSI + ur, PD_TH_MAX_RSSI + ur);
        let pd = if enable {
            u32::from((ofdm_cca_th - ur - PD_TH_MIN_RSSI) >> 1)
        } else {
            0
        };
        self.bak_dig = pd;
        let mut ops = [
            Op::Bb(R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK, pd),
            Op::Bb(
                R_SEG0R_PD_V1,
                B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1,
                u32::from(enable),
            ),
            Op::Delay(0),
            Op::Delay(0),
        ];
        if cckpd {
            #[allow(clippy::cast_possible_truncation, reason = "s8 as in rtw89")]
            let cck_th = ((i32::from(final_rssi) - i32::from(ur)) as i8).max(CCKPD_TH_MIN_RSSI);
            #[allow(clippy::cast_sign_loss, reason = "(u32) of a negative dB value")]
            let bmode_low = (i32::from(cck_th) - IGI_RSSI_MAX) as u32;
            ops[2] = Op::Bb(
                R_BMODE_PDTH_EN_V1,
                B_BMODE_PDTH_LIMIT_EN_MSK_V1,
                u32::from(enable),
            );
            ops[3] = Op::Bb(R_BMODE_PDTH_V1, B_BMODE_PDTH_LOWER_BOUND_MSK_V1, bmode_low);
        }
        ops
    }

    /// `rtw89_phy_dig_update_para` for 2.4 GHz: `fa_th_2g` linked,
    /// `fa_th_nolink` without a link.
    pub fn update_para(&mut self, linked: bool) {
        self.fa_th = if linked {
            [22, 44, 66, 88]
        } else {
            [196, 352, 440, 528]
        };
        self.dyn_pd_th_en = true;
    }
}

/// `__rtw8852bx_get_thermal`: in TSSI mode the BB copy, else trigger the
/// RF meter and read it.
///
/// # Errors
/// I/O, [`DmError::Busy`].
pub async fn read_thermal<I: RegIo>(
    io: &mut I,
    path: u8,
    tssi: bool,
) -> Result<u8, DmError<I::Error>> {
    if tssi {
        let a = 0x1C10 + (u32::from(path) << 13);
        #[allow(clippy::cast_possible_truncation, reason = "6-bit field")]
        return Ok(phy::read32_mask(io, a, 0x3F00_0000).await? as u8);
    }
    run(
        io,
        &[
            Op::Rf(path, RR_TM, RR_TM_TRI, 1),
            Op::Rf(path, RR_TM, RR_TM_TRI, 0),
            Op::Rf(path, RR_TM, RR_TM_TRI, 1),
            Op::Delay(200),
        ],
    )
    .await?;
    let v = read_rf(io, path, RR_TM, RR_TM_VAL)
        .await?
        .map_err(|RfBusy| DmError::Busy)?;
    #[allow(clippy::cast_possible_truncation, reason = "6-bit field")]
    Ok(v as u8)
}

impl Dm {
    /// `rtw89_phy_stat_thermal_update`.
    ///
    /// # Errors
    /// I/O, [`DmError::Busy`].
    pub async fn thermal_update<I: RegIo>(
        &mut self,
        io: &mut I,
        tssi: [bool; 2],
    ) -> Result<(), DmError<I::Error>> {
        let mut max = 0;
        for p in 0..2u8 {
            let th = read_thermal(io, p, tssi[usize::from(p)]).await?;
            if th != 0 {
                self.thermal[usize::from(p)].add(th);
            }
            max = max.max(th);
        }
        self.last_thermal_max = max;
        Ok(())
    }
}

/// `rtw89_phy_stat_init`: thermal averages started. Before `bb_sethw`.
///
/// # Errors
/// I/O, [`DmError::Busy`].
pub async fn stat_init<I: RegIo>(io: &mut I) -> Result<Dm, DmError<I::Error>> {
    let mut dm = Dm::default();
    dm.thermal_update(io, [false; 2]).await?;
    Ok(dm)
}

/// The rest of `rtw89_phy_dm_init` before the RF calibrations: environment
/// monitor, PHY status bitmaps, DIG reset (channel of 20 MHz), CFO with the
/// eFuse crystal cap, EDCCA, UL TB band edge. `cv`: chip cut.
///
/// # Errors
/// I/O, [`DmError::Busy`] (crystal SI).
pub async fn init<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    xtal_cap: u8,
    cv: u8,
) -> Result<(), DmError<I::Error>> {
    dm.ifs_th_l = IFS_TH.0;
    dm.ifs_th_h = IFS_TH.1;
    run(io, &ENV_MONITOR).await?;
    run(io, &PHYSTS).await?;

    // rtw89_phy_dig_reset: para reset, (no IGI), PD with no link, SDAGC off
    dm.cckpd = cv > CHIP_CAV;
    dm.dig = Dig {
        dyn_igi_max: 0x5A,
        dyn_igi_min: 0x20,
        ..Dig::default()
    };
    let pd = dm.dig.dyn_pd_th(RSSI_NOLINK, false, false, dm.cckpd);
    run(io, &pd).await?;
    run(io, &sdagc(false)).await?;
    dm.dig.update_para(false);

    // rtw89_phy_cfo_init
    let cap = xtal_cap & 0x7F;
    dm.cfo = Cfo {
        crystal_cap_default: cap,
        crystal_cap: cap,
        def_x_cap: cap,
        x_cap_ub: (cap + CFO_BOUND).min(0x7F),
        x_cap_lb: cap.saturating_sub(CFO_BOUND).max(1),
        ..Cfo::default()
    };
    set_crystal_cap(io, &mut dm.cfo, cap, true).await?;
    run(io, &CFO_EDCCA).await?;

    // rtw89_phy_ul_tb_info_init
    dm.def_if_bandedge = phy::read32_mask(io, R_BANDEDGE, B_BANDEDGE_EN).await? != 0;
    Ok(())
}

/// `rtw89_phy_dm_reinit` after leisure power save: environment monitor and
/// PHY status bitmaps set up again.
///
/// # Errors
/// I/O.
pub async fn reinit<I: RegIo>(io: &mut I, dm: &mut Dm) -> Result<(), DmError<I::Error>> {
    dm.ifs_th_l = IFS_TH.0;
    dm.ifs_th_h = IFS_TH.1;
    run(io, &ENV_MONITOR).await?;
    run(io, &PHYSTS).await?;
    Ok(())
}

/// `rtw89_phy_cfo_set_crystal_cap` (8852B: crystal SI XO / XI, read back);
/// without `force` nothing when the cap is already set.
///
/// # Errors
/// I/O, [`DmError::Busy`].
pub async fn set_crystal_cap<I: RegIo>(
    io: &mut I,
    cfo: &mut Cfo,
    cap: u8,
    force: bool,
) -> Result<(), DmError<I::Error>> {
    if !force && cfo.crystal_cap == cap {
        return Ok(());
    }
    #[allow(clippy::cast_possible_truncation, reason = "8-bit SI offsets / masks")]
    {
        write_xtal_si(io, XTAL_SI_XTAL_SC_XO as u8, cap, XTAL_SC_XO_MASK as u8).await?;
        write_xtal_si(io, XTAL_SI_XTAL_SC_XI as u8, cap, XTAL_SC_XI_MASK as u8).await?;
        read_xtal_si(io, XTAL_SI_XTAL_SC_XO as u8).await?;
        cfo.crystal_cap = read_xtal_si(io, XTAL_SI_XTAL_SC_XI as u8).await?;
    }
    #[allow(clippy::cast_possible_wrap, reason = "7-bit caps")]
    {
        cfo.x_cap_ofst = (cfo.crystal_cap as i8).wrapping_sub(cfo.def_x_cap as i8);
    }
    Ok(())
}

/// `CCX_MAX_PERIOD`, `CCX_MAX_PERIOD_UNIT`, `MS_TO_4US_RATIO`; IFS-CLM
/// monitor time of the background application.
const CCX_MAX_PERIOD: u32 = 2097;
const CCX_MAX_PERIOD_UNIT: u32 = 32;
const MS_TO_4US_RATIO: u32 = 250;
const IFS_MNTR_MS: u16 = 1900;
/// DIG: `IGI_RSSI_MIN`, `ABS_IGI_MIN`, `IGI_OFFSET_MAX`, `IGI_OFFSET_MUL`,
/// `igi_max_performance_mode`.
const IGI_RSSI_MIN: u8 = 10;
const ABS_IGI_MIN: u8 = 0xC;
const IGI_OFFSET_MAX: u8 = 25;
const IGI_OFFSET_MUL: u8 = 2;
const IGI_MAX_PERF: u8 = 0x5A;
/// CFO: `CFO_TRK_ENABLE_TH`, `CFO_TRK_STOP_TH(_1, _3)` (`_2` / `_4` give
/// the same steps as `_1` / `_3`),
/// `CFO_SW_COMP_FINE_TUNE`, `CFO_PERIOD_CNT`, `dcfo_comp_sft`.
const CFO_TRK_ENABLE_TH: i32 = 2 << 2;
const CFO_TRK_STOP_TH: i32 = 2 << 2;
const CFO_TRK_STOP_TH_1: i32 = 3 << 2;
const CFO_TRK_STOP_TH_3: i32 = 20 << 2;
const CFO_SW_COMP_FINE_TUNE: i32 = 2 << 2;
const CFO_PERIOD_CNT: u8 = 15;
const DCFO_COMP_SFT: u32 = 10;
/// EDCCA: `EDCCA_MAX`, `EDCCA_TH_L2H_LB`, `RSSI_UNIT_CONVER`,
/// `EDCCA_UNIT_CONVER`, `EDCCA_TH_REF`.
const EDCCA_MAX: u8 = 249;
const EDCCA_TH_L2H_LB: u8 = 66;

/// What the tracking needs from the rest of the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackInput {
    /// Associated (`total_sta_assoc > 0`).
    pub linked: bool,
    /// `ch_info.rssi_min`: average RSSI of the AP in rtw89 units (½ dB,
    /// 0 = −110 dBm), `u8::MAX` without a station.
    pub rssi_min: u8,
    /// Current channel is 40 MHz.
    pub bw40: bool,
    /// `is_tssi_mode` per path.
    pub tssi: [bool; 2],
}

impl Dm {
    /// `rtw89_phy_cfo_parse`: one PPDU status CFO value of the AP.
    pub fn cfo_parse(&mut self, cfo_val: i16) {
        self.cfo.tail += i32::from(cfo_val);
        self.cfo.cnt += 1;
        self.cfo.packet_count += 1;
    }

    /// `rtw89_phy_ccx_get_report`.
    fn ccx_report(&self, report: u32, score: u32) -> u16 {
        let period = u32::from(self.ccx_period);
        let numer = report * score + (period >> 1);
        let r = numer.checked_div(period).unwrap_or(0);
        #[allow(clippy::cast_possible_truncation, reason = "< score ≤ 1000")]
        {
            r.min(score - 1) as u16
        }
    }

    /// `rtw89_phy_dig_igi_offset_by_env` and `rtw89_phy_cal_igi_fa_rssi`.
    fn cal_igi_fa_rssi(&mut self) {
        let d = &mut self.dig;
        let fa = self.cck_fa_permil + self.ofdm_fa_permil;
        #[allow(clippy::cast_possible_truncation, reason = "level 0..4")]
        let lv = d.fa_th.iter().position(|&t| fa < t).unwrap_or(4) as u8;
        let mut ofst = d.fa_rssi_ofst;
        if lv == 0 && ofst < 2 {
            ofst = 0;
        } else {
            ofst += lv * IGI_OFFSET_MUL;
        }
        d.fa_rssi_ofst = ofst.min(IGI_OFFSET_MAX);
        d.noisy_lv = lv;
        let igi_min = d.igi_rssi.saturating_sub(IGI_RSSI_MIN);
        d.dyn_igi_max = (igi_min + IGI_OFFSET_MAX).min(IGI_MAX_PERF);
        d.dyn_igi_min = igi_min.max(ABS_IGI_MIN);
        if d.dyn_igi_max >= d.dyn_igi_min {
            d.igi_fa_rssi = d
                .igi_fa_rssi
                .wrapping_add(d.fa_rssi_ofst)
                .clamp(d.dyn_igi_min, d.dyn_igi_max);
        } else {
            d.igi_fa_rssi = d.dyn_igi_max;
        }
    }
}

/// `__rtw89_phy_env_monitor_track` (IFS-CLM only, as rtw89): result of the
/// last period, racing released, period set (1900 ms), counters restarted.
async fn env_monitor_track<I: RegIo>(io: &mut I, dm: &mut Dm) -> Result<(), DmError<I::Error>> {
    // rtw89_phy_ifs_clm_get_result: only the false alarm counters feed DIG
    if phy::read32_mask(io, R_IFSCNT, B_IFSCNT_DONE_MSK).await? != 0 {
        let cck = phy::read32_mask(io, R_IFS_CLM_FA, B_IFS_CLM_CCK_FA_MSK).await?;
        let ofdm = phy::read32_mask(io, R_IFS_CLM_FA, B_IFS_CLM_OFDM_FA_MSK).await?;
        dm.cck_fa_permil = dm.ccx_report(cck, 1000);
        dm.ofdm_fa_permil = dm.ccx_report(ofdm, 1000);
    }
    // rtw89_phy_ifs_clm_set (racing level 1 granted after the release)
    let mut ops = [Op::Delay(0); 6];
    if dm.ifs_mntr_ms != IFS_MNTR_MS {
        let ms = u32::from(IFS_MNTR_MS).min(CCX_MAX_PERIOD);
        let q = CCX_MAX_PERIOD_UNIT * ms / CCX_MAX_PERIOD;
        let unit = match q {
            0..4 => 0,
            4..8 => 1,
            8..16 => 2,
            _ => 3,
        };
        let period = (ms * MS_TO_4US_RATIO) >> unit;
        ops[0] = Op::Bb(R_IFS_COUNTER, B_IFS_CLM_PERIOD_MSK, period);
        ops[1] = Op::Bb(R_IFS_COUNTER, B_IFS_CLM_COUNTER_UNIT_MSK, unit);
        dm.ifs_mntr_ms = IFS_MNTR_MS;
        #[allow(clippy::cast_possible_truncation, reason = "≤ 65535 / unit ≤ 3")]
        {
            dm.ccx_period = period as u16;
            dm.ccx_unit = unit as u8;
        }
    }
    // rtw89_phy_ccx_trigger
    ops[2] = Op::Bb(R_IFS_COUNTER, B_IFS_COUNTER_CLR_MSK, 0);
    ops[3] = Op::Bb(R_CCX, B_MEASUREMENT_TRIG_MSK, 0);
    ops[4] = Op::Bb(R_IFS_COUNTER, B_IFS_COUNTER_CLR_MSK, 1);
    ops[5] = Op::Bb(R_CCX, B_MEASUREMENT_TRIG_MSK, 1);
    run(io, &ops).await?;
    Ok(())
}

/// `__rtw89_phy_dig` (8852B: no IGI, no MCC).
async fn dig_track<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    inp: &TrackInput,
) -> Result<(), DmError<I::Error>> {
    let d = &mut dm.dig;
    if d.bypass_dig {
        d.bypass_dig = false;
        return Ok(());
    }
    d.igi_rssi = if inp.linked {
        inp.rssi_min >> 1
    } else {
        RSSI_NOLINK
    };
    if d.pause_dig {
        return Ok(());
    }
    if d.is_linked_pre != inp.linked {
        d.update_para(inp.linked);
        d.igi_fa_rssi = d.igi_rssi;
    }
    d.is_linked_pre = inp.linked;
    dm.cal_igi_fa_rssi();
    let d = &mut dm.dig;
    let (rssi, en) = (d.igi_fa_rssi, d.dyn_pd_th_en);
    let mut ops = [Op::Delay(0); 8];
    ops[..4].copy_from_slice(&d.dyn_pd_th(rssi, en, inp.bw40, dm.cckpd));
    ops[4..].copy_from_slice(&sdagc(en && d.igi_fa_rssi > d.dyn_pd_th_max));
    run(io, &ops).await?;
    Ok(())
}

/// `_dpk_track` (2.4 GHz): DPD power scaling for the thermal drift since
/// the calibration of the current table.
async fn dpk_track<I: RegIo>(
    io: &mut I,
    dm: &Dm,
    dpk: &crate::dpk::Dpk,
    tssi: [bool; 2],
) -> Result<(), DmError<I::Error>> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "s8 / u16 arithmetic of rtw89"
    )]
    for (p, &tssi_on) in tssi.iter().enumerate() {
        let kidx = dpk.cur_idx[p];
        let bp = &dpk.bp[p][kidx];
        let base = (p as u32) << 13;
        let cur_ther = dm.thermal[p].read() as u8;
        let mut delta: i8 = 0;
        if bp.ch != 0 && cur_ther != 0 {
            delta = (i32::from(bp.ther_dpk) - i32::from(cur_ther)) as i8;
        }
        // 2 GHz: ×3/2
        delta = (i32::from(delta) * 3 / 2) as i8;
        let txagc_rf = phy::read32_mask(io, R_TXAGC_BB + base, 0x3F).await?;
        let pwsf = if tssi_on {
            let txagc_bb = phy::read32_mask(io, R_TXAGC_BB + base, 0x00FF_0000).await? as i8;
            let tp = phy::read32_mask(io, R_TXAGC_TP + base, B_TXAGC_TP).await? as i8;
            let mut ofst = phy::read32_mask(io, R_TXAGC_BB + base, 0xFF00_0000).await? as i8;
            let com = R_DPD_COM + ((p as u32) << 8);
            if phy::read32_mask(io, com, B_DPD_COM_OF).await? == 1 {
                ofst = 0;
            }
            let ini_diff = if txagc_rf != 0 && cur_ther != 0 {
                ofst.wrapping_add(delta)
            } else {
                0
            };
            let dpd_off = phy::read32_mask(io, R_P0_TXDPD + base, B_P0_TXDPD).await? == 0;
            let mut v = i32::from(bp.pwsf) + i32::from(ini_diff);
            if dpd_off {
                v += i32::from(tp) - i32::from(txagc_bb);
            }
            v as u16
        } else {
            (i32::from(bp.pwsf) + i32::from(delta)) as u16 & 0x1FF
        };
        let dis = phy::read32_mask(io, R_DPK_TRK, B_DPK_TRK_DIS).await?;
        if dis == 0 && txagc_rf != 0 {
            let a = R_DPD_BND + ((p as u32) << 8) + ((kidx as u32) << 2);
            run(
                io,
                &[
                    Op::Bb(a, B_DPD_BND_0, u32::from(pwsf)),
                    Op::Bb(a, B_DPD_BND_1, u32::from(pwsf)),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

/// `rtw89_phy_cfo_reset`: one step back towards the eFuse cap.
async fn cfo_reset<I: RegIo>(io: &mut I, cfo: &mut Cfo) -> Result<(), DmError<I::Error>> {
    cfo.def_x_cap = cfo.crystal_cap_default & 0x7F;
    cfo.is_adjust = false;
    if cfo.crystal_cap == cfo.def_x_cap {
        return Ok(());
    }
    let cap = if cfo.crystal_cap > cfo.def_x_cap {
        cfo.crystal_cap - 1
    } else {
        cfo.crystal_cap + 1
    };
    set_crystal_cap(io, cfo, cap, false).await
}

/// `rtw89_phy_cfo_dm` for one associated AP (`rtw89_phy_cfo_track` in the
/// normal state).
async fn cfo_dm<I: RegIo>(io: &mut I, dm: &mut Dm, linked: bool) -> Result<(), DmError<I::Error>> {
    let cfo = &mut dm.cfo;
    let pre_cap = cfo.crystal_cap;
    cfo.dcfo_avg = 0;
    if !linked {
        return cfo_reset(io, cfo).await;
    }
    if cfo.packet_count == 0 {
        return Ok(());
    }
    // rtw89_phy_average_cfo_calc
    let div = |a: i32| if cfo.cnt == 0 { 0 } else { a / cfo.cnt };
    let new_cfo = div(cfo.tail);
    cfo.dcfo_avg = div(cfo.tail << DCFO_COMP_SFT);
    if cfo.divergence_lock_en {
        cfo.lock_cnt += 1;
        if cfo.lock_cnt > CFO_PERIOD_CNT {
            cfo.divergence_lock_en = false;
            cfo.lock_cnt = 0;
            return Ok(());
        }
        return cfo_reset(io, cfo).await;
    }
    if cfo.crystal_cap >= cfo.x_cap_ub || cfo.crystal_cap <= cfo.x_cap_lb {
        cfo.divergence_lock_en = true;
        return cfo_reset(io, cfo).await;
    }
    // rtw89_phy_cfo_crystal_cap_adjust
    let abs = new_cfo.abs();
    if new_cfo != 0 {
        if !cfo.is_adjust && abs > CFO_TRK_ENABLE_TH {
            cfo.is_adjust = true;
        } else if cfo.is_adjust && abs <= CFO_TRK_STOP_TH {
            cfo.is_adjust = false;
        }
        let step = if abs > CFO_TRK_STOP_TH_3 {
            3
        } else {
            i32::from(abs > CFO_TRK_STOP_TH_1)
        };
        if cfo.is_adjust && step != 0 {
            let cap = (i32::from(cfo.crystal_cap) + step * new_cfo.signum()).clamp(0, 127);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0..=127"
            )]
            set_crystal_cap(io, cfo, cap as u8, false).await?;
        }
    }
    if cfo.crystal_cap != pre_cap {
        if cfo.dcfo_avg > 0 {
            cfo.dcfo_avg -= CFO_SW_COMP_FINE_TUNE << DCFO_COMP_SFT;
        } else {
            cfo.dcfo_avg += CFO_SW_COMP_FINE_TUNE << DCFO_COMP_SFT;
        }
    }
    // rtw89_dcfo_comp
    let cur = cfo.dcfo_avg;
    if cur != 0 {
        #[allow(clippy::cast_possible_wrap, reason = "8-bit field")]
        let comp = phy::read32_mask(io, R_DCFO, B_DCFO).await? as i32;
        let v = cur / 625 + cur.signum() * comp;
        #[allow(clippy::cast_sign_loss, reason = "two's complement field")]
        run(io, &[Op::Bb(R_DCFO_COMP_S0, B_DCFO_COMP_S0_MSK, v as u32)]).await?;
    }
    // rtw89_phy_cfo_statistics_reset
    cfo.tail = 0;
    cfo.cnt = 0;
    cfo.packet_count = 0;
    Ok(())
}

/// `rtw89_phy_edcca_thre_calc`.
async fn edcca_track<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    inp: &TrackInput,
) -> Result<(), DmError<I::Error>> {
    let th = if inp.linked {
        // rssi_min − RSSI_UNIT_CONVER + EDCCA_UNIT_CONVER − EDCCA_TH_REF in u8
        (inp.rssi_min >> 1)
            .wrapping_sub(110)
            .wrapping_add(128)
            .wrapping_sub(3)
            .max(EDCCA_TH_L2H_LB)
    } else {
        EDCCA_MAX
    };
    if th == dm.edcca_th_old {
        return Ok(());
    }
    dm.edcca_th_old = th;
    let v = u32::from(th);
    run(
        io,
        &[
            Op::Bb(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK0, v),
            Op::Bb(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK1, v),
            Op::Bb(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK3, v),
        ],
    )
    .await?;
    Ok(())
}

/// The BB part of `rtw89_track_work`, every 2 s: `rtw89_phy_stat_track`
/// (thermal), environment monitor, DIG, `rtw8852b_rfk_track` (DPK), CFO,
/// EDCCA.
///
/// # Errors
/// I/O, [`DmError::Busy`].
pub async fn track<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    dpk: &crate::dpk::Dpk,
    inp: &TrackInput,
) -> Result<(), DmError<I::Error>> {
    dm.thermal_update(io, inp.tssi).await?;
    env_monitor_track(io, dm).await?;
    dig_track(io, dm, inp).await?;
    dpk_track(io, dm, dpk, inp.tssi).await?;
    cfo_dm(io, dm, inp.linked).await?;
    edcca_track(io, dm, inp).await
}

/// EDCCA level fields (`edcca_mask`, `edcca_p_mask`, `ppdu_mask`).
const EDCCA_FIELDS: [u32; 3] = [B_EDCCA_LVL_MSK0, B_EDCCA_LVL_MSK1, B_EDCCA_LVL_MSK3];

/// `rtw89_phy_config_edcca`: for a scan the levels are saved and set to
/// `EDCCA_MAX`; after it they come back.
///
/// # Errors
/// I/O.
pub async fn config_edcca<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    scan: bool,
) -> Result<(), DmError<I::Error>> {
    if scan {
        for (b, &m) in dm.edcca_bak.iter_mut().zip(&EDCCA_FIELDS) {
            *b = phy::read32_mask(io, R_SEG0R_EDCCA_LVL_V1, m).await?;
        }
    }
    let mut ops = [Op::Delay(0); 3];
    for ((o, &m), &b) in ops.iter_mut().zip(&EDCCA_FIELDS).zip(&dm.edcca_bak) {
        *o = Op::Bb(
            R_SEG0R_EDCCA_LVL_V1,
            m,
            if scan { u32::from(EDCCA_MAX) } else { b },
        );
    }
    run(io, &ops).await?;
    Ok(())
}

/// `rtw89_phy_dig_ctrl`: pause (`dig_suspend`, joining) or resume
/// (`dig_resume`) the dynamic PD threshold; `linked` = associated.
///
/// # Errors
/// I/O.
pub async fn dig_ctrl<I: RegIo>(
    io: &mut I,
    dm: &mut Dm,
    pause: bool,
    restore: bool,
    linked: bool,
) -> Result<(), DmError<I::Error>> {
    let d = &mut dm.dig;
    if d.pause_dig == pause {
        return Ok(());
    }
    let (pd, en) = if pause {
        (0, false)
    } else {
        (if restore { d.bak_dig } else { 0 }, linked)
    };
    d.pause_dig = pause;
    run(
        io,
        &[
            Op::Bb(R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK, pd),
            Op::Bb(
                R_SEG0R_PD_V1,
                B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1,
                u32::from(en),
            ),
        ],
    )
    .await?;
    Ok(())
}
