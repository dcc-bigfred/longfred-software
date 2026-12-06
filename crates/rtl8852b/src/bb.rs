//! Baseband set-up of the 8852B after the tables (rtw89 `rtw8852b.c` /
//! `rtw8852b_common.c`): BB reset, TX power unit and reference, `bb_sethw`,
//! power trims from the eFuse, RX / TX paths with the RX gain offsets, the
//! BB gain table (`rtw89_phy_config_bb_gain_ax`) and the LNA / TIA gain
//! errors written per subband.
//!
//! Register tables (gain registers, coexistence pre-AGC lists) are in
//! [`crate::chip_tables`], generated from the driver source.

use longfred_80211::files::FirmwareFiles;

use crate::chip_tables::{
    BB_GAIN_LNA, BB_GAIN_TIA, RTW8852BX_BTC_PREAGC_DIS_DEFS, RTW8852BX_BTC_PREAGC_EN_DEFS,
};
use crate::efuse::{Efuse, log};
use crate::fwdl::H2cOut;
use crate::hci::RegIo;
use crate::ops::{self, Op, OpError};
use crate::phy_init::{self as phy, PhyError, RfBusy, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::tables::Table;

/// `enum rtw89_subband` (2 GHz and the 5 GHz bands of the 8852B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Subband {
    Ch2G = 0,
    Ch5GBand1 = 1,
    Ch5GBand3 = 3,
    Ch5GBand4 = 4,
}

impl Subband {
    /// `rtw89_subband_to_bb_gain_band`.
    #[must_use]
    pub const fn gain_band(self) -> usize {
        match self {
            Self::Ch2G => 0,
            Self::Ch5GBand1 => 1,
            Self::Ch5GBand3 => 2,
            Self::Ch5GBand4 => 3,
        }
    }

    /// `rtw89_subband_to_gain_offset_band_of_ofdm`.
    #[must_use]
    pub const fn ofdm_offset_band(self) -> usize {
        match self {
            Self::Ch2G => 1,
            Self::Ch5GBand1 => 2,
            Self::Ch5GBand3 => 3,
            Self::Ch5GBand4 => 4,
        }
    }
}

/// `LNA_GAIN_NUM`, `TIA_GAIN_NUM`.
const LNA: usize = 7;
const TIA: usize = 2;
/// Gain bands kept (`RTW89_BB_GAIN_BAND_2G`, `5G_L/M/H`; no 6 GHz).
const BANDS: usize = 4;
/// `RTW89_BB_RXSC_NUM_40` / `_80` (the 8852B stops at 80 MHz).
const RXSC_40: usize = 9;
const RXSC_80: usize = 13;

/// `struct rtw89_phy_bb_gain_info` (AX) without 6 GHz and 160 MHz.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BbGain {
    pub lna_gain: [[[i8; LNA]; 2]; BANDS],
    pub tia_gain: [[[i8; TIA]; 2]; BANDS],
    pub lna_gain_bypass: [[[i8; LNA]; 2]; BANDS],
    pub lna_op1db: [[[i8; LNA]; 2]; BANDS],
    pub tia_lna_op1db: [[[i8; LNA + 1]; 2]; BANDS],
    pub rpl_ofst_20: [[i8; 2]; BANDS],
    pub rpl_ofst_40: [[[i8; RXSC_40]; 2]; BANDS],
    pub rpl_ofst_80: [[[i8; RXSC_80]; 2]; BANDS],
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "signed byte lanes of the data word"
)]
const fn lane(data: u32, i: usize) -> i8 {
    (data >> (8 * i)) as u8 as i8
}

impl BbGain {
    /// `rtw89_phy_config_bb_gain_ax` for one table line.
    pub fn line(&mut self, addr: u32, data: u32) {
        let [ty, path, band, cfg] = addr.to_le_bytes();
        let (path, band) = (usize::from(path), usize::from(band));
        if band >= BANDS || path >= 2 || (0xF9..=0xFE).contains(&addr) {
            return;
        }
        let set = |dst: &mut [i8], from: usize, n: usize| {
            for i in 0..n {
                if let Some(d) = dst.get_mut(from + i) {
                    *d = lane(data, i);
                }
            }
        };
        match (cfg, ty) {
            // rtw89_phy_cfg_bb_gain_error
            (0, 0) => set(&mut self.lna_gain[band][path], 0, 4),
            (0, 1) => set(&mut self.lna_gain[band][path], 4, 3),
            (0, 2) => set(&mut self.tia_gain[band][path], 0, 2),
            // rtw89_phy_cfg_bb_rpl_ofst: type = rxsc_start (3:0) | bw (7:4)
            (1, _) => self.rpl_line(band, path, ty & 0xF, ty >> 4, data),
            // rtw89_phy_cfg_bb_gain_bypass
            (2, 0) => set(&mut self.lna_gain_bypass[band][path], 0, 4),
            (2, 1) => set(&mut self.lna_gain_bypass[band][path], 4, 3),
            // rtw89_phy_cfg_bb_gain_op1db
            (3, 0) => set(&mut self.lna_op1db[band][path], 0, 4),
            (3, 1) => set(&mut self.lna_op1db[band][path], 4, 3),
            (3, 2) => set(&mut self.tia_lna_op1db[band][path], 0, 4),
            (3, 3) => set(&mut self.tia_lna_op1db[band][path], 4, 4),
            _ => {}
        }
    }

    fn rpl_line(&mut self, band: usize, path: usize, rxsc_start: u8, bw: u8, data: u32) {
        let put = |dst: &mut [i8], start: usize, n: usize| {
            for i in 0..n {
                if let Some(d) = dst.get_mut(start + i) {
                    *d = lane(data, i);
                }
            }
        };
        // RTW89_CHANNEL_WIDTH_20 / 40 / 80; RXSC start 0 (full), 1 (20), 9 (40)
        match (bw, rxsc_start) {
            (0, _) => self.rpl_ofst_20[band][path] = lane(data, 0),
            (1, 0) => self.rpl_ofst_40[band][path][0] = lane(data, 0),
            (1, 1) => put(&mut self.rpl_ofst_40[band][path], 1, 2),
            (2, 0) => self.rpl_ofst_80[band][path][0] = lane(data, 0),
            (2, 1) => put(&mut self.rpl_ofst_80[band][path], 1, 4),
            (2, 9) => put(&mut self.rpl_ofst_80[band][path], 9, 2),
            _ => {}
        }
    }
}

/// `rtw89_phy_init_reg(bb_gain_table, config_bb_gain)`: the table parsed
/// into [`BbGain`].
///
/// # Errors
/// [`PhyError`].
pub async fn load_bb_gain<F: FirmwareFiles, I: RegIo, O: H2cOut>(
    files: &mut F,
    table: Table,
    rfe: u8,
    cv: u8,
) -> Result<BbGain, PhyError<I::Error, F::Error, O::Error>> {
    let mut g = BbGain::default();
    phy::for_each_line::<I, F, O>(files, table, rfe, cv, |a, d| g.line(a, d)).await?;
    Ok(g)
}

/// `struct rtw89_phy_efuse_gain`: RX gain offsets of the eFuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EfuseGain {
    /// `[path][rtw89_gain_offset]`: 2G CCK, 2G OFDM, 5G low / mid / high.
    pub offset: [[i8; 5]; 2],
    pub offset_valid: bool,
    /// `[path][rtw89_subband]`.
    pub comp: [[i8; 5]; 2],
    pub comp_valid: bool,
    /// Read back by `bb_sethw` after the BB tables.
    pub offset_base: i32,
    pub rssi_base: i32,
}

/// Phycap addresses of the gain compensation (`comp_addrs`), per path and
/// subband (0 = none).
const COMP: [[u32; 5]; 2] = [
    [0x5BB, 0x5BA, 0, 0x5B9, 0x5B8],
    [0x590, 0x58F, 0, 0x58E, 0x58D],
];

/// `FIELD_GET_SIGNED` of a nibble.
const fn nibble(v: u8, high: bool) -> i8 {
    let n = if high { v >> 4 } else { v & 0xF };
    #[allow(clippy::cast_possible_wrap, reason = "4-bit two's complement")]
    let n = (n << 4) as i8 >> 4;
    n
}

impl EfuseGain {
    /// `rtw8852bx_efuse_parsing_gain_offset` and
    /// `rtw8852bx_phycap_parsing_gain_comp`.
    #[must_use]
    pub fn from_efuse(e: &Efuse) -> Self {
        let mut g = Self::default();
        let bytes = [
            log::RX_GAIN_2G_CCK,
            log::RX_GAIN_2G_OFDM,
            log::RX_GAIN_5G_LOW,
            log::RX_GAIN_5G_MID,
            log::RX_GAIN_5G_HIGH,
        ];
        for (i, at) in bytes.into_iter().enumerate() {
            let v = e.cal_byte(at);
            g.offset[0][i] = nibble(v, true);
            g.offset[1][i] = nibble(v, false);
            g.offset_valid |= v != 0xFF;
        }
        for (path, addrs) in COMP.iter().enumerate() {
            for (i, &a) in addrs.iter().enumerate() {
                if a == 0 {
                    continue;
                }
                let v = e.phycap_byte(a);
                g.comp[path][i] = nibble(v, false);
                g.comp_valid |= v != 0xFF;
            }
        }
        g
    }
}

/// `__rtw8852bx_bb_reset_all`.
const BB_RESET_ALL: &[Op] = &[
    Op::Bb(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0x7),
    Op::Bb(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0x7),
    Op::Delay(1),
    Op::Bb(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1),
    Op::Bb(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0),
    Op::Bb(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0),
    Op::Bb(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0),
    Op::Bb(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1),
];

/// Run a list whose only failure is I/O (no RF / SI operations).
pub(crate) async fn run_io<I: RegIo>(io: &mut I, list: &[Op]) -> Result<(), I::Error> {
    ops::run(io, list).await.map_err(|e| match e {
        OpError::Io(e) => e,
        OpError::Busy => unreachable!("no RF or SI operation in the list"),
    })
}

/// `__rtw8852bx_bb_reset_all`.
pub(crate) async fn bb_reset_all<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    run_io(io, BB_RESET_ALL).await
}

/// `rtw8852b_bb_reset` (end of `rtw89_phy_init_bb_reg`).
///
/// # Errors
/// I/O.
pub async fn bb_reset<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    const SET: &[Op] = &[
        Op::BbSet(R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON),
        Op::BbSet(R_P0_TSSI_TRK, B_P0_TSSI_TRK_EN),
        Op::BbSet(R_P1_TXPW_RSTB, B_P1_TXPW_RSTB_MANON),
        Op::BbSet(R_P1_TSSI_TRK, B_P1_TSSI_TRK_EN),
    ];
    const CLR: &[Op] = &[
        Op::BbClr(R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON),
        Op::BbClr(R_P0_TSSI_TRK, B_P0_TSSI_TRK_EN),
        Op::BbClr(R_P1_TXPW_RSTB, B_P1_TXPW_RSTB_MANON),
        Op::BbClr(R_P1_TSSI_TRK, B_P1_TSSI_TRK_EN),
    ];
    run_io(io, SET).await?;
    run_io(io, BB_RESET_ALL).await?;
    run_io(io, CLR).await
}

/// `__rtw8852bx_init_txpwr_unit` (MAC power registers, UL TB offset 0).
///
/// # Errors
/// I/O.
pub async fn init_txpwr_unit<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    #[allow(clippy::cast_sign_loss, reason = "two's complement field")]
    const LIST: &[Op] = &[
        Op::W32(R_AX_PWR_UL_CTRL2, 0x0776_3333),
        Op::W32(R_AX_PWR_COEXT_CTRL, 0x01EB_F000),
        Op::W32(R_AX_PWR_UL_CTRL0, 0x0002_F8FF),
        // __rtw8852bx_set_txpwr_ul_tb_offset(0): 1T 0, 2T max(0 - 3, -16)
        Op::Set32(R_AX_PWR_UL_TB_CTRL, B_AX_PWR_UL_TB_CTRL_EN),
        Op::M32(R_AX_PWR_UL_TB_1T, B_AX_PWR_UL_TB_1T_MASK, 0),
        Op::M32(R_AX_PWR_UL_TB_2T, B_AX_PWR_UL_TB_2T_MASK, -3i32 as u32),
    ];
    run_io(io, LIST).await
}

/// `__rtw8852bx_bb_sethw`: sounding without NDP off, MAC ID power limits
/// cleared, RPL bases read back into `gain`.
///
/// # Errors
/// I/O.
pub async fn bb_sethw<I: RegIo>(io: &mut I, gain: &mut EfuseGain) -> Result<(), I::Error> {
    io.write32_clr(R_P0_EN_SOUND_WO_NDP + phy::CR_BASE, B_P0_EN_SOUND_WO_NDP)
        .await?;
    io.write32_clr(R_P1_EN_SOUND_WO_NDP + phy::CR_BASE, B_P1_EN_SOUND_WO_NDP)
        .await?;
    let mut a = R_AX_PWR_MACID_LMT_TABLE0;
    while a <= R_AX_PWR_MACID_LMT_TABLE127 {
        io.write32(a, 0).await?;
        a += 4;
    }
    #[allow(clippy::cast_possible_wrap, reason = "8-bit field")]
    {
        gain.offset_base = phy::read32_mask(io, R_P0_RPL1, B_P0_RPL1_BIAS_MASK).await? as i32;
        gain.rssi_base = phy::read32_mask(io, R_P1_RPL1, B_P0_RPL1_BIAS_MASK).await? as i32;
    }
    Ok(())
}

/// `rtw8852bx_bb_cal_txpwr_ref`.
fn cal_txpwr_ref(reference: i16, ofst_decrease: u16) -> u32 {
    const TSSI_16DBM_CW: i32 = 0x12C;
    const BASE_CW_0DB: i32 = 0x27;
    let r = i32::from(reference);
    let pwr_s10_3 = (r << 1) + (BASE_CW_0DB << 3) - i32::from(ofst_decrease);
    #[allow(clippy::cast_sign_loss, reason = "bit fields of the 16-bit value")]
    let p = pwr_s10_3 as u32 & 0xFFFF;
    let bb_pwr_cw = p & 0x7;
    let rf_pwr_cw = ((p >> 3) & 0x3F).clamp(15, 63);
    let pwr_cw = (rf_pwr_cw << 3) | bb_pwr_cw;
    #[allow(clippy::cast_sign_loss, reason = "the C code casts to u32")]
    let tssi_ofst_cw = (TSSI_16DBM_CW + (r << 1) - (16 << 3) - i32::from(ofst_decrease)) as u32;
    #[allow(clippy::cast_sign_loss, reason = "the C code encodes the s16")]
    let r = r as u32;
    crate::dmac::enc(tssi_ofst_cw, B_DPD_TSSI_CW)
        | crate::dmac::enc(pwr_cw, B_DPD_PWR_CW)
        | crate::dmac::enc(r, B_DPD_REF)
}

/// `__rtw8852bx_set_txpwr_ctrl` = `rtw8852bx_set_txpwr_ref(phy 0, 0)`.
///
/// # Errors
/// I/O.
pub async fn set_txpwr_ctrl<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    let mask = B_DPD_TSSI_CW | B_DPD_PWR_CW | B_DPD_REF;
    let v = cal_txpwr_ref(0, 0);
    let list = [
        Op::Clr32(R_AX_PWR_RATE_CTRL, B_AX_PWR_REF),
        Op::Bb(0x5800 + 0x4, mask, v),
        Op::Bb(0x7800 + 0x4, mask, v),
        Op::Bb(0x5800 + 0x8, mask, v),
        Op::Bb(0x7800 + 0x8, mask, v),
    ];
    run_io(io, &list).await
}

/// `__rtw8852bx_power_trim`: thermal trim (0x5DF / 0x5DC) and PA bias
/// (0x5DE / 0x5DB) from phycap, when programmed.
///
/// # Errors
/// I/O; `Ok(Err(RfBusy))`.
pub async fn power_trim<I: RegIo>(io: &mut I, e: &Efuse) -> Result<Result<(), RfBusy>, I::Error> {
    let thm = [e.phycap_byte(0x5DF), e.phycap_byte(0x5DC)];
    if thm.iter().any(|v| *v != 0xFF) {
        for (path, raw) in (0u8..).zip(thm) {
            let v = ((raw & 0x1) << 3) | ((raw & 0x1F) >> 1);
            if let Err(b) = write_rf(io, path, RR_TM2, RR_TM2_OFF, u32::from(v)).await? {
                return Ok(Err(b));
            }
        }
    }
    let bias = [e.phycap_byte(0x5DE), e.phycap_byte(0x5DB)];
    if bias.iter().any(|v| *v != 0xFF) {
        for (path, raw) in (0u8..).zip(bias) {
            for (mask, v) in [(RR_BIASA_TXG, raw & 0xF), (RR_BIASA_TXA, raw >> 4)] {
                if let Err(b) = write_rf(io, path, RR_BIASA, mask, u32::from(v)).await? {
                    return Ok(Err(b));
                }
            }
        }
    }
    Ok(Ok(()))
}

#[allow(clippy::cast_sign_loss, reason = "two's complement register fields")]
const fn u(v: i32) -> u32 {
    v as u32
}

/// `rtw8852bx_set_gain_offset` (phy 0).
pub(crate) async fn set_gain_offset<I: RegIo>(
    io: &mut I,
    g: &EfuseGain,
    subband: Subband,
    rx_b_only: bool,
) -> Result<(), I::Error> {
    let sb = subband as usize;
    if g.comp_valid {
        for (path, reg) in [R_P0_AGC_RSVD, R_P1_AGC_RSVD].into_iter().enumerate() {
            let t = (i32::from(g.comp[path][sb]) << 2).clamp(-128, 127);
            phy::write32_mask(io, reg, 0xFF, u(t)).await?;
        }
    }
    if !g.offset_valid {
        return Ok(());
    }
    let band = subband.ofdm_offset_band();
    let off_a = -i32::from(g.offset[0][band]);
    let off_b = -i32::from(g.offset[1][band]);
    for (reg, off) in [
        (R_PATH0_G_TIA1_LNA6_OP1DB_V1, off_a),
        (R_PATH1_G_TIA1_LNA6_OP1DB_V1, off_b),
    ] {
        let t = (-((off << 2) + (g.offset_base >> 2))).clamp(-128, 127);
        phy::write32_mask(io, reg, B_PATH0_R_G_OFST_MASK, u(t)).await?;
    }
    let p = usize::from(rx_b_only);
    let ofdm = -i32::from(g.offset[p][band]);
    let cck = -i32::from(g.offset[p][0]);
    let t = ((ofdm << 4) + g.offset_base).clamp(-128, 127);
    phy::write32_mask(io, R_P0_RPL1, B_P0_RPL1_BIAS_MASK, u(t)).await?;
    let t = ((ofdm << 4) + g.rssi_base).clamp(-128, 127);
    phy::write32_mask(io, R_P1_RPL1, B_P0_RPL1_BIAS_MASK, u(t)).await?;
    if subband == Subband::Ch2G {
        let t = ((cck << 3) + (g.offset_base >> 1)).clamp(-64, 63);
        phy::write32_mask(io, R_RX_RPL_OFST, B_RX_RPL_OFST_CCK_MASK, u(t)).await?;
    }
    Ok(())
}

/// `__rtw8852bx_ctrl_btg_bt_rx`.
async fn ctrl_btg_bt_rx<I: RegIo>(io: &mut I, en: bool) -> Result<(), I::Error> {
    const ON: &[Op] = &[
        Op::Bb(R_PATH0_BT_SHARE_V1, B_PATH0_BT_SHARE_V1, 1),
        Op::Bb(R_PATH0_BTG_PATH_V1, B_PATH0_BTG_PATH_V1, 0),
        Op::Bb(R_PATH1_G_LNA6_OP1DB_V1, B_PATH1_G_LNA6_OP1DB_V1, 0x20),
        Op::Bb(
            R_PATH1_G_TIA0_LNA6_OP1DB_V1,
            B_PATH1_G_TIA0_LNA6_OP1DB_V1,
            0x30,
        ),
        Op::Bb(R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1, 1),
        Op::Bb(R_PATH1_BTG_PATH_V1, B_PATH1_BTG_PATH_V1, 1),
        Op::Bb(R_PMAC_GNT, B_PMAC_GNT_P1, 0),
        Op::Bb(R_CHBW_MOD_V1, B_BT_SHARE, 1),
        Op::Bb(R_FC0_BW_V1, B_ANT_RX_BT_SEG0, 2),
        Op::Bb(R_BT_DYN_DC_EST_EN_V1, B_BT_DYN_DC_EST_EN_MSK, 1),
        Op::Bb(R_GNT_BT_WGT_EN, B_GNT_BT_WGT_EN, 1),
    ];
    const OFF: &[Op] = &[
        Op::Bb(R_PATH0_BT_SHARE_V1, B_PATH0_BT_SHARE_V1, 0),
        Op::Bb(R_PATH0_BTG_PATH_V1, B_PATH0_BTG_PATH_V1, 0),
        Op::Bb(R_PATH1_G_LNA6_OP1DB_V1, B_PATH1_G_LNA6_OP1DB_V1, 0x1A),
        Op::Bb(
            R_PATH1_G_TIA0_LNA6_OP1DB_V1,
            B_PATH1_G_TIA0_LNA6_OP1DB_V1,
            0x2A,
        ),
        Op::Bb(R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1, 0),
        Op::Bb(R_PATH1_BTG_PATH_V1, B_PATH1_BTG_PATH_V1, 0),
        Op::Bb(R_PMAC_GNT, B_PMAC_GNT_P1, 0xC),
        Op::Bb(R_CHBW_MOD_V1, B_BT_SHARE, 0),
        Op::Bb(R_FC0_BW_V1, B_ANT_RX_BT_SEG0, 0),
        Op::Bb(R_BT_DYN_DC_EST_EN_V1, B_BT_DYN_DC_EST_EN_MSK, 1),
        Op::Bb(R_GNT_BT_WGT_EN, B_GNT_BT_WGT_EN, 0),
    ];
    run_io(io, if en { ON } else { OFF }).await
}

/// `__rtw8852bx_ctrl_nbtg_bt_tx`: the pre-AGC list for BT TX on / off.
///
/// # Errors
/// I/O.
pub async fn ctrl_nbtg_bt_tx<I: RegIo>(io: &mut I, en: bool) -> Result<(), I::Error> {
    let t: &[(u32, u32, u32)] = if en {
        &RTW8852BX_BTC_PREAGC_EN_DEFS
    } else {
        &RTW8852BX_BTC_PREAGC_DIS_DEFS
    };
    for &(a, m, d) in t {
        phy::write32_mask(io, a, m, d).await?;
    }
    Ok(())
}

/// `enum rtw89_rf_path_bit` for [`ctrl_rx_path`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPath {
    A,
    B,
    AB,
    /// `RF_ABCD`: the path registers are left as they are.
    Keep,
}

/// `__rtw8852bx_bb_ctrl_rx_path` (no `antenna_rx` set).
///
/// # Errors
/// I/O.
pub async fn ctrl_rx_path<I: RegIo>(
    io: &mut I,
    g: &EfuseGain,
    subband: Subband,
    rx: RxPath,
) -> Result<(), I::Error> {
    let (seg, two) = match rx {
        RxPath::A => (Some(1), 0),
        RxPath::B => (Some(2), 0),
        RxPath::AB => (Some(3), 1),
        RxPath::Keep => (None, 0),
    };
    if let Some(seg) = seg {
        let list = [
            Op::Bb(R_CHBW_MOD_V1, B_ANT_RX_SEG0, seg),
            Op::Bb(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG0, seg),
            Op::Bb(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG1, seg),
            Op::Bb(R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT, two),
            Op::Bb(R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT, two),
            Op::Bb(R_RXHE, B_RXHE_USER_MAX, 4),
            Op::Bb(R_RXHE, B_RXHE_MAX_NSS, two),
            Op::Bb(R_RXHE, B_RXHETB_MAX_NSS, two),
        ];
        run_io(io, &list).await?;
    }
    set_gain_offset(io, g, subband, false).await?;
    let btg = subband == Subband::Ch2G && matches!(rx, RxPath::B | RxPath::AB);
    ctrl_btg_bt_rx(io, btg).await?;
    let (reg, rst) = if rx == RxPath::A {
        (R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON | B_P0_TXPW_RSTB_TSSI)
    } else {
        (R_P1_TXPW_RSTB, B_P1_TXPW_RSTB_MANON | B_P1_TXPW_RSTB_TSSI)
    };
    run_io(io, &[Op::Bb(reg, rst, 1), Op::Bb(reg, rst, 3)]).await
}

/// `__rtw8852bx_bb_cfg_txrx_path` with both antennas (`antenna_rx` unset,
/// 2 RX streams): RX path AB, gain offsets, BT RX sharing on 2 GHz, TX
/// power reset, RF modes.
///
/// # Errors
/// I/O.
pub async fn cfg_txrx_path<I: RegIo>(
    io: &mut I,
    g: &EfuseGain,
    subband: Subband,
) -> Result<(), I::Error> {
    // rtw8852bx_bb_ctrl_rf_mode_rx_path(RF_AB), rx_nss 2
    const MODES: &[Op] = &[
        Op::Bb(R_P0_RFMODE, B_P0_RFMODE_ORI_TXRX_FTM_TX, 0x123_3312),
        Op::Bb(R_P0_RFMODE_FTM_RX, B_P0_RFMODE_FTM_RX, 0x333),
        Op::Bb(R_P1_RFMODE, B_P1_RFMODE_ORI_TXRX_FTM_TX, 0x123_3312),
        Op::Bb(R_P1_RFMODE_FTM_RX, B_P1_RFMODE_FTM_RX, 0x333),
        Op::Bb(R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT, 1),
        Op::Bb(R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT, 1),
        Op::Bb(R_RXHE, B_RXHE_MAX_NSS, 1),
        Op::Bb(R_RXHE, B_RXHETB_MAX_NSS, 1),
        Op::Bb(R_MAC_SEL, B_MAC_SEL_MOD, 0),
    ];
    ctrl_rx_path(io, g, subband, RxPath::AB).await?;
    run_io(io, MODES).await
}

/// `rtw8852bx_set_gain_error` for one path.
///
/// # Errors
/// I/O.
pub async fn set_gain_error<I: RegIo>(
    io: &mut I,
    g: &BbGain,
    subband: Subband,
    path: usize,
) -> Result<(), I::Error> {
    let band = subband.gain_band();
    let pick = |r: &crate::chip_tables::BbGainRegs| {
        if subband == Subband::Ch2G {
            r.g[path]
        } else {
            r.a[path]
        }
    };
    for (r, v) in BB_GAIN_LNA.iter().zip(g.lna_gain[band][path]) {
        phy::write32_mask(io, pick(r), r.mask, u(i32::from(v))).await?;
    }
    for (r, v) in BB_GAIN_TIA.iter().zip(g.tia_gain[band][path]) {
        phy::write32_mask(io, pick(r), r.mask, u(i32::from(v))).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_table_lines() {
        let mut g = BbGain::default();
        // cfg 0 type 0 path 1 band 0: LNA 0..3 of path B, 2 GHz.
        g.line(0x0000_0100, 0x04FE_0201);
        assert_eq!(&g.lna_gain[0][1][..4], &[1, 2, -2, 4]);
        // cfg 1, bw 40 (1 << 4), rxsc start 1, band 3, path 0.
        g.line(0x0103_0011, 0x0000_7F80);
        assert_eq!(&g.rpl_ofst_40[3][0][1..3], &[-128, 127]);
        // 6 GHz bands are ignored.
        g.line(0x0005_0000, 0x0101_0101);
        assert_eq!(g, {
            let mut h = BbGain::default();
            h.lna_gain[0][1][..4].copy_from_slice(&[1, 2, -2, 4]);
            h.rpl_ofst_40[3][0][1] = -128;
            h.rpl_ofst_40[3][0][2] = 127;
            h
        });
    }

    #[test]
    fn nibbles_and_txpwr_ref() {
        assert_eq!((nibble(0xF1, true), nibble(0xF1, false)), (-1, 1));
        assert_eq!(nibble(0x80, true), -8);
        // ref 0, no decrease: pwr_s10_3 = 0x138 → bb 0, rf 0x27; TSSI
        // offset 0x12C - 0x80 = 0xAC.
        let v = cal_txpwr_ref(0, 0);
        assert_eq!(v & B_DPD_REF, 0);
        assert_eq!((v & B_DPD_PWR_CW) >> 9, 0x27 << 3);
        assert_eq!((v & B_DPD_TSSI_CW) >> 18, 0xAC);
    }
}
