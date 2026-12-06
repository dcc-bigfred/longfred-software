//! Channel change of the 8852B on 2.4 GHz, 20 / 40 MHz (rtw89
//! `rtw8852b_set_channel` between the two halves of
//! `rtw8852b_set_channel_help`): MAC (RF mode, sub-carrier, CCK check),
//! BB (CCK SCO thresholds, band select, TX FIR, gain errors / offsets, RPL
//! compensation, bandwidth, ADC, channel index, 5 MHz mask, BB reset) and
//! RF (`rtw8852b_ctrl_bw_ch`: RF 0x18 for both paths and both copies, the
//! synthesizer lock check, RX baseband filter). 5 GHz is not done here
//! (plan v1b §2).

use crate::bb::{self, BbGain, EfuseGain, Subband};
use crate::chip_tables::{RTW8852BX_SCO_BARKER_THRESHOLD, RTW8852BX_SCO_CCK_THRESHOLD};
use crate::dmac::enc;
use crate::h2creg::{RegMsg, RegMsgError};
use crate::hci::RegIo;
use crate::ops::Op;
use crate::phy_init::{self as phy, RFREG_MASK, RfBusy, read_rf, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::txpwr::{self, TxPower};

/// Channel width (`enum rtw89_bandwidth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bw {
    B20 = 0,
    B40 = 1,
}

/// A 2.4 GHz channel (`struct rtw89_chan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chan {
    /// Primary 20 MHz channel, 1–14.
    pub primary: u8,
    /// Centre channel (primary ± 2 for 40 MHz).
    pub central: u8,
    pub bw: Bw,
}

impl Chan {
    /// 20 MHz on `ch`.
    #[must_use]
    pub const fn ht20(ch: u8) -> Self {
        Self {
            primary: ch,
            central: ch,
            bw: Bw::B20,
        }
    }

    /// `pri_ch_idx` (`RTW89_SC_20_UPPER` = 1 / `LOWER` = 2 for 40 MHz).
    #[must_use]
    pub const fn pri_ch_idx(&self) -> u32 {
        match self.bw {
            Bw::B20 => 0,
            Bw::B40 => {
                if self.primary > self.central {
                    1
                } else {
                    2
                }
            }
        }
    }
}

/// Channel change failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChanError<E> {
    Io(E),
    RegMsg(RegMsgError<E>),
    Rf,
    /// Not a 2.4 GHz channel.
    Unsupported,
}

impl<E> From<E> for ChanError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

async fn rf_w<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
    v: u32,
) -> Result<(), ChanError<I::Error>> {
    write_rf(io, path, addr, mask, v)
        .await?
        .map_err(|RfBusy| ChanError::Rf)
}

async fn rf_r<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
) -> Result<u32, ChanError<I::Error>> {
    read_rf(io, path, addr, mask)
        .await?
        .map_err(|RfBusy| ChanError::Rf)
}

/// `rtw8852b_tssi_cont_en` for both paths.
async fn tssi_adc<I: RegIo>(io: &mut I, en: bool) -> Result<(), I::Error> {
    let v = u32::from(!en);
    let list = [
        Op::Bb(R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON, v),
        Op::Bb(R_P0_TSSI_TRK, B_P0_TSSI_TRK_EN, v),
        Op::Bb(R_P1_TXPW_RSTB, B_P0_TXPW_RSTB_MANON, v),
        Op::Bb(R_P1_TSSI_TRK, B_P0_TSSI_TRK_EN, v),
    ];
    bb::run_io(io, &list).await
}

/// `rtw8852b_bb_reset_en` (2.4 GHz).
async fn bb_reset_en<I: RegIo>(io: &mut I, en: bool) -> Result<(), I::Error> {
    const ON: &[Op] = &[
        Op::Bb(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0),
        Op::Bb(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0),
        Op::Bb(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1),
        Op::Bb(R_RXCCA, B_RXCCA_DIS, 0),
        Op::Bb(R_PD_CTRL, B_PD_HIT_DIS, 0),
    ];
    const OFF: &[Op] = &[
        Op::Bb(R_RXCCA, B_RXCCA_DIS, 1),
        Op::Bb(R_PD_CTRL, B_PD_HIT_DIS, 1),
        Op::Bb(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 7),
        Op::Bb(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 7),
        Op::Delay(1),
        Op::Bb(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0),
    ];
    bb::run_io(io, if en { ON } else { OFF }).await
}

/// `rtw89_mac_cfg_ppdu_status_ax(0, en)`.
pub(crate) async fn ppdu_status<I: RegIo>(io: &mut I, en: bool) -> Result<(), I::Error> {
    if !en {
        return io.write32_clr(R_AX_PPDU_STAT, B_AX_PPDU_STAT_RPT_EN).await;
    }
    io.write32(
        R_AX_PPDU_STAT,
        B_AX_PPDU_STAT_RPT_EN
            | B_AX_APP_MAC_INFO_RPT
            | B_AX_APP_PLCP_HDR_RPT
            | B_AX_PPDU_STAT_RPT_CRC32,
    )
    .await?;
    // RTW89_PRPT_DEST_HOST
    io.write32_mask(R_AX_HW_RPT_FWD, B_AX_FWD_PPDU_STAT_MASK, 1)
        .await
}

/// `__rtw8852bx_set_channel_mac`.
async fn set_channel_mac<I: RegIo>(io: &mut I, c: &Chan) -> Result<(), I::Error> {
    #[allow(clippy::cast_possible_truncation, reason = "8-bit registers")]
    let b8 = |v: u32| v as u8;
    let old = io.read8(R_AX_WMAC_RFMOD).await?;
    let m = b8(B_AX_WMAC_RFMOD_MASK);
    match c.bw {
        Bw::B40 => {
            io.write8(R_AX_WMAC_RFMOD, (old & !m) | (1 & m)).await?;
            // rtw89_phy_get_txsc(20 MHz) for a 40 MHz channel
            io.write32(R_AX_TX_SUB_CARRIER_VALUE, c.pri_ch_idx())
                .await?;
        }
        Bw::B20 => {
            io.write8(R_AX_WMAC_RFMOD, old & !m).await?;
            io.write32(R_AX_TX_SUB_CARRIER_VALUE, 0).await?;
        }
    }
    io.write8_set(R_AX_TXRATE_CHK, b8(B_AX_BAND_MODE)).await?;
    io.write8_clr(
        R_AX_TXRATE_CHK,
        b8(B_AX_CHECK_CCK_EN | B_AX_RTS_LIMIT_IN_OFDM6),
    )
    .await
}

/// `rtw8852bx_sco_mapping` (2.4 GHz part).
const fn sco_mapping(central: u8) -> u32 {
    match central {
        1 => 109,
        2..=6 => 108,
        7..=10 => 107,
        _ => 106,
    }
}

/// TX FIR of `rtw8852bx_ctrl_ch`: channel 14 and the others.
const TXFIR: [(u32, u32, u32, u32); 8] = [
    (R_TXFIR0, B_TXFIR_C01, 0x3B_13FF, 0x3D_23FF),
    (R_TXFIR2, B_TXFIR_C23, 0x1C_42DE, 0x29_B354),
    (R_TXFIR4, B_TXFIR_C45, 0xFD_B0AD, 0x0F_C1C8),
    (R_TXFIR6, B_TXFIR_C67, 0xF6_0F6E, 0xFD_B053),
    (R_TXFIR8, B_TXFIR_C89, 0xFD_8F92, 0xF8_6F9A),
    (R_TXFIRA, B_TXFIR_CAB, 0x02_D011, 0xFA_EF92),
    (R_TXFIRC, B_TXFIR_CCD, 0x01_C02C, 0xFE_5FCC),
    (R_TXFIRE, B_TXFIR_CEF, 0xFF_F00A, 0xFF_DFF5),
];

/// `rtw8852bx_set_rxsc_rpl_comp`.
async fn rxsc_rpl_comp<I: RegIo>(io: &mut I, g: &BbGain, band: usize) -> Result<(), I::Error> {
    #[allow(clippy::cast_sign_loss, reason = "two's complement field")]
    let avg = |a: i8, b: i8| ((i32::from(a) + i32::from(b)) >> 1) as u32;
    let r20 = g.rpl_ofst_20[band];
    let r40 = g.rpl_ofst_40[band];
    let r80 = g.rpl_ofst_80[band];
    let v = enc(avg(r20[0], r20[1]), B_P0_RPL1_20_MASK)
        | enc(avg(r40[0][0], r40[1][0]), B_P0_RPL1_40_MASK)
        | enc(avg(r40[0][1], r40[1][1]), B_P0_RPL1_41_MASK);
    let v = v >> B_P0_RPL1_SHIFT;
    phy::write32_mask(io, R_P0_RPL1, B_P0_RPL1_MASK, v).await?;
    phy::write32_mask(io, R_P1_RPL1, B_P0_RPL1_MASK, v).await?;
    let v = enc(avg(r40[0][2], r40[1][2]), B_P0_RTL2_42_MASK)
        | enc(avg(r80[0][0], r80[1][0]), B_P0_RTL2_80_MASK)
        | enc(avg(r80[0][1], r80[1][1]), B_P0_RTL2_81_MASK)
        | enc(avg(r80[0][10], r80[1][10]), B_P0_RTL2_8A_MASK);
    phy::write32(io, R_P0_RPL2, v).await?;
    phy::write32(io, R_P1_RPL2, v).await?;
    let v = enc(avg(r80[0][2], r80[1][2]), B_P0_RTL3_82_MASK)
        | enc(avg(r80[0][3], r80[1][3]), B_P0_RTL3_83_MASK)
        | enc(avg(r80[0][4], r80[1][4]), B_P0_RTL3_84_MASK)
        | enc(avg(r80[0][9], r80[1][9]), B_P0_RTL3_89_MASK);
    phy::write32(io, R_P0_RPL3, v).await?;
    phy::write32(io, R_P1_RPL3, v).await
}

/// `__rtw8852bx_set_channel_bb` (2.4 GHz).
async fn set_channel_bb<I: RegIo>(
    io: &mut I,
    c: &Chan,
    g: &BbGain,
    eg: &EfuseGain,
) -> Result<(), I::Error> {
    // rtw8852bx_ctrl_sco_cck, rtw8852bx_ctrl_ch (band, SCO, TX FIR)
    let idx = usize::from(c.primary - 1);
    let fir = |k: usize| {
        let (r, m, ch14, other) = TXFIR[k];
        Op::Bb(r, m, if c.central == 14 { ch14 } else { other })
    };
    let list = [
        Op::Bb(R_RXSCOBC, B_RXSCOBC_TH, RTW8852BX_SCO_BARKER_THRESHOLD[idx]),
        Op::Bb(R_RXSCOCCK, B_RXSCOCCK_TH, RTW8852BX_SCO_CCK_THRESHOLD[idx]),
        Op::Bb(R_PATH0_BAND_SEL_V1, B_PATH0_BAND_SEL_MSK_V1, 1),
        Op::Bb(R_PATH1_BAND_SEL_V1, B_PATH1_BAND_SEL_MSK_V1, 1),
        Op::Bb(R_FC0_BW_V1, B_FC0_BW_INV, sco_mapping(c.central)),
        fir(0),
        fir(1),
        fir(2),
        fir(3),
        fir(4),
        fir(5),
        fir(6),
        fir(7),
    ];
    bb::run_io(io, &list).await?;
    bb::set_gain_error(io, g, Subband::Ch2G, 0).await?;
    bb::set_gain_error(io, g, Subband::Ch2G, 1).await?;
    bb::set_gain_offset(io, eg, Subband::Ch2G, false).await?;
    rxsc_rpl_comp(io, g, Subband::Ch2G.gain_band()).await?;
    // rtw8852bx_ctrl_bw
    let rx_path_0 = phy::read32_mask(io, R_CHBW_MOD_V1, B_ANT_RX_SEG0).await?;
    let (fc0, prich) = match c.bw {
        Bw::B20 => (0, 0),
        Bw::B40 => (1, c.pri_ch_idx()),
    };
    let rx_one = match rx_path_0 {
        1 => Op::Bb(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x111),
        2 => Op::Bb(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x111),
        _ => Op::Delay(0),
    };
    let rxsc = if c.bw == Bw::B40 {
        Op::Bb(R_RXSC, B_RXSC_EN, u32::from(c.pri_ch_idx() == 1))
    } else {
        Op::Delay(0)
    };
    // rtw8852bx_5m_mask (40 MHz: mask the 5 MHz edge below / above)
    let low = u32::from(c.pri_ch_idx() == 2);
    let m5 = u32::from(c.bw == Bw::B40);
    // Threshold / side band fields are written only when the mask is on.
    let only40 = |op: Op| if m5 == 1 { op } else { Op::Delay(0) };
    let list = [
        Op::Bb(R_FC0_BW_V1, B_FC0_BW_SET, fc0),
        Op::Bb(R_CHBW_MOD_V1, B_CHBW_MOD_SBW, 0),
        Op::Bb(R_CHBW_MOD_V1, B_CHBW_MOD_PRICH, prich),
        Op::Bb(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x333),
        Op::Bb(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x333),
        rxsc,
        // rtw8852b_bw_setting (20 / 40: ADC 0, WBADC 2)
        Op::Bb(0xC0EC, 0x6000, 0),
        Op::Bb(0xC0E4, 0x30, 2),
        Op::Bb(0xC1EC, 0x6000, 0),
        Op::Bb(0xC1E4, 0x30, 2),
        rx_one,
        // rtw8852bx_ctrl_cck_en(true)
        Op::Bb(R_UPD_CLK_ADC, B_ENABLE_CCK, 1),
        Op::Bb(R_RXCCA, B_RXCCA_DIS, 0),
        // rtw89_encode_chan_idx (2 GHz: base 0, offset = channel)
        Op::Bb(R_MAC_PIN_SEL, B_CH_IDX_SEG0, u32::from(c.primary) & 0xF),
        only40(Op::Bb(R_PATH0_5MDET_V1, B_PATH0_5MDET_TH, 4)),
        Op::Bb(R_PATH0_5MDET_V1, B_PATH0_5MDET_EN, m5),
        only40(Op::Bb(R_PATH0_5MDET_V1, B_PATH0_5MDET_SB2, low ^ 1)),
        only40(Op::Bb(R_PATH0_5MDET_V1, B_PATH0_5MDET_SB0, low)),
        only40(Op::Bb(R_PATH1_5MDET_V1, B_PATH1_5MDET_TH, 4)),
        Op::Bb(R_PATH1_5MDET_V1, B_PATH1_5MDET_EN, m5),
        only40(Op::Bb(R_PATH1_5MDET_V1, B_PATH1_5MDET_SB2, low ^ 1)),
        only40(Op::Bb(R_PATH1_5MDET_V1, B_PATH1_5MDET_SB0, low)),
        Op::Bb(R_ASSIGN_SBD_OPT_V1, B_ASSIGN_SBD_OPT_EN_V1, m5),
    ];
    bb::run_io(io, &list).await?;
    // __rtw8852bx_bb_reset_all
    bb::bb_reset_all(io).await
}

/// `_set_s0_arfc18`: RF 0x18 of path A with the LCK wait; `true` on
/// timeout.
async fn set_s0_arfc18<I: RegIo>(io: &mut I, v: u32) -> Result<bool, ChanError<I::Error>> {
    let bak = rf_r(io, 0, RR_LDO, RFREG_MASK).await?;
    rf_w(io, 0, RR_LDO, RR_LDO_SEL, 1).await?;
    rf_w(io, 0, RR_CFGCH, RFREG_MASK, v).await?;
    let mut timeout = true;
    for _ in 0..=1000 {
        if rf_r(io, 0, RR_LPF, RR_LPF_BUSY).await? == 0 {
            timeout = false;
            break;
        }
        io.delay_us(1).await;
    }
    rf_w(io, 0, RR_LDO, RFREG_MASK, bak).await?;
    Ok(timeout)
}

async fn synth_locked<I: RegIo>(io: &mut I) -> Result<bool, ChanError<I::Error>> {
    Ok(rf_r(io, 0, RR_SYNFB, RR_SYNFB_LK).await? != 0)
}

/// `_lck_check`.
async fn lck_check<I: RegIo>(io: &mut I) -> Result<(), ChanError<I::Error>> {
    if !synth_locked(io).await? {
        rf_w(io, 0, RR_MMD, RR_MMD_RST_EN, 1).await?;
        rf_w(io, 0, RR_MMD, RR_MMD_RST_SYN, 0).await?;
        rf_w(io, 0, RR_MMD, RR_MMD_RST_SYN, 1).await?;
        rf_w(io, 0, RR_MMD, RR_MMD_RST_EN, 0).await?;
    }
    io.delay_us(10).await;
    if !synth_locked(io).await? {
        rf_w(io, 0, RR_LCK_TRG, RR_LCK_TRGSEL, 1).await?;
        let v = rf_r(io, 0, RR_CFGCH, RFREG_MASK).await?;
        set_s0_arfc18(io, v).await?;
        rf_w(io, 0, RR_LCK_TRG, RR_LCK_TRGSEL, 0).await?;
    }
    if !synth_locked(io).await? {
        for reg in [RR_POW, RR_SX] {
            let v = rf_r(io, 0, reg, RFREG_MASK).await?;
            rf_w(io, 0, reg, RFREG_MASK, v).await?;
        }
        rf_w(io, 0, RR_SYNLUT, RR_SYNLUT_MOD, 1).await?;
        rf_w(io, 0, RR_POW, RR_POW_SYN, 0).await?;
        rf_w(io, 0, RR_POW, RR_POW_SYN, 3).await?;
        rf_w(io, 0, RR_SYNLUT, RR_SYNLUT_MOD, 0).await?;
        rf_w(io, 0, RR_LCK_TRG, RR_LCK_TRGSEL, 1).await?;
        let v = rf_r(io, 0, RR_CFGCH, RFREG_MASK).await?;
        set_s0_arfc18(io, v).await?;
        rf_w(io, 0, RR_LCK_TRG, RR_LCK_TRGSEL, 0).await?;
    }
    Ok(())
}

const CFGCH_CLEAR: u32 = RR_CFGCH_POW_LCK | RR_CFGCH_TRX_AH | RR_CFGCH_BCN | RR_CFGCH_BW2;

/// `rtw8852b_ctrl_bw_ch` (2.4 GHz).
async fn set_channel_rf<I: RegIo>(io: &mut I, c: &Chan) -> Result<(), ChanError<I::Error>> {
    // _ctrl_ch: paths A, B with the DAV copy (0x18), then the DDV one.
    for (path, dav) in [(0u8, true), (1, true), (0, false), (1, false)] {
        let reg = if dav { RR_CFGCH } else { RR_CFGCH_V1 };
        let mut v = rf_r(io, path, reg, RFREG_MASK).await?;
        v &= !(RR_CFGCH_BAND1
            | RR_CFGCH_POW_LCK
            | RR_CFGCH_TRX_AH
            | RR_CFGCH_BCN
            | RR_CFGCH_BAND0
            | RR_CFGCH_CH);
        v |= enc(u32::from(c.central), RR_CFGCH_CH);
        v &= !CFGCH_CLEAR & RFREG_MASK;
        v |= RR_CFGCH_BW2;
        if path == 0 && dav {
            // _set_ch
            if !set_s0_arfc18(io, v).await? {
                lck_check(io).await?;
            }
        } else {
            rf_w(io, path, reg, RFREG_MASK, v).await?;
        }
        rf_w(io, path, RR_LCKST, RR_LCKST_BIN, 0).await?;
        rf_w(io, path, RR_LCKST, RR_LCKST_BIN, 1).await?;
    }
    // _ctrl_bw
    let bw_code = match c.bw {
        Bw::B20 => CFGCH_BW_20M,
        Bw::B40 => CFGCH_BW_40M,
    };
    for (path, dav) in [(0u8, true), (1, true), (0, false), (1, false)] {
        let reg = if dav { RR_CFGCH } else { RR_CFGCH_V1 };
        let mut v = rf_r(io, path, reg, RFREG_MASK).await?;
        v = (v & !RR_CFGCH_BW) | enc(bw_code, RR_CFGCH_BW);
        v &= !CFGCH_CLEAR & RFREG_MASK;
        v |= RR_CFGCH_BW2;
        rf_w(io, path, reg, RFREG_MASK, v).await?;
    }
    // _rxbb_bw (both paths)
    let lb = match c.bw {
        Bw::B20 => 0x1B,
        Bw::B40 => 0x13,
    };
    for path in 0..2u8 {
        rf_w(io, path, RR_LUTWE2, RR_LUTWE2_RTXBW, 1).await?;
        rf_w(io, path, RR_LUTWA, RR_LUTWA_M2, 0x12).await?;
        rf_w(io, path, RR_LUTWD0, RR_LUTWD0_LB, lb).await?;
        rf_w(io, path, RR_LUTWE2, RR_LUTWE2_RTXBW, 0).await?;
    }
    Ok(())
}

/// `rtw89_set_channel` for the 8852B: help (enter), MAC, BB, RF, TX
/// power ([`txpwr::set_txpwr`]), help (exit).
///
/// # Errors
/// [`ChanError`].
pub async fn set_channel<I: RegIo>(
    io: &mut I,
    reg: &mut RegMsg,
    c: &Chan,
    g: &BbGain,
    eg: &EfuseGain,
    txpwr: &TxPower,
) -> Result<(), ChanError<I::Error>> {
    if !(1..=14).contains(&c.primary) || !(1..=14).contains(&c.central) {
        return Err(ChanError::Unsupported);
    }
    // rtw8852b_set_channel_help(enter)
    #[allow(clippy::cast_possible_truncation, reason = "16-bit field")]
    let all = B_AX_CTN_TXEN_ALL_MASK as u16;
    let tx_en = io.read16(R_AX_CTN_TXEN).await?;
    reg.sch_tx_en(io, 0, all).await.map_err(ChanError::RegMsg)?;
    ppdu_status(io, false).await?;
    tssi_adc(io, false).await?;
    phy::write32_mask(io, R_ADC_FIFO, B_ADC_FIFO_RST, 0xF).await?;
    io.delay_us(40).await;
    bb_reset_en(io, false).await?;

    set_channel_mac(io, c).await?;
    set_channel_bb(io, c, g, eg).await?;
    set_channel_rf(io, c).await?;
    // chip->ops->set_txpwr
    txpwr::set_txpwr(io, c, txpwr).await?;

    // rtw8852b_set_channel_help(exit)
    ppdu_status(io, true).await?;
    phy::write32_mask(io, R_ADC_FIFO, B_ADC_FIFO_RST, 0).await?;
    tssi_adc(io, true).await?;
    bb_reset_en(io, true).await?;
    reg.sch_tx_en(io, tx_en, all)
        .await
        .map_err(ChanError::RegMsg)?;
    Ok(())
}
