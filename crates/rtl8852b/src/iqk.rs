//! IQ calibration of the 8852B on 2.4 GHz (rtw89 `rtw8852b_rfk.c`
//! `rtw8852b_iqk`, wide-band, one channel table): per path LO leakage
//! (`_iqk_lok`, up to three bias tries), TX IQK in four gain groups, RX
//! IQK in four groups, then the results restored into the KIP; BB / RF
//! registers backed up around it. Run after each channel change
//! (`rtw8852b_rfk_channel`).

use crate::channel::{Bw, Chan};
use crate::chip_tables::{
    G_GAIN_BB, G_IDXATTC1, G_IDXATTC2, G_IDXRXGAIN, G_ITQT, G_POWER_RANGE, G_TRACK_RANGE,
    RTW8852B_BACKUP_BB_REGS, RTW8852B_BACKUP_RF_REGS, RTW8852B_RESTORE_NONDBCC_PATH01,
    RTW8852B_SET_NONDBCC_PATH01,
};
use crate::h2creg::{RegMsg, RegMsgError};
use crate::hci::RegIo;
use crate::phy_init::{self as phy, RFREG_MASK, RfBusy, read_rf, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `RTW8852B_IQK_VER`.
const IQK_VER: u32 = 0x2A;
/// `RTW8852B_RXK_GROUP_NR`.
const GROUPS: usize = 4;
/// `enum rtw8852b_iqk_type`.
const ID_FLOK_COARSE: u8 = 0x1;
const ID_FLOK_FINE: u8 = 0x2;
const ID_TXK: u8 = 0x3;
const ID_RXK: u8 = 0x5;
const ID_FLOK_VBUFFER: u8 = 0x8;

/// IQK failure (I/O, RF serial interface, register messages).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IqkError<E> {
    Io(E),
    Rf,
    RegMsg(RegMsgError<E>),
}

impl<E> From<E> for IqkError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// Parts of `struct rtw89_iqk_info` this driver keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Iqk {
    pub times: u32,
    pub fail_cnt: u32,
    pub lok_cor_fail: [bool; 2],
    pub lok_fin_fail: [bool; 2],
    pub tx_fail: [bool; 2],
    pub rx_fail: [bool; 2],
    pub nb_txcfir: [u32; 2],
    pub nb_rxcfir: [u32; 2],
    /// `bp_iqkenable`, `bp_txkresult`, `bp_rxkresult`.
    pub bp: [[u32; 3]; 2],
}

async fn rf_w<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
    v: u32,
) -> Result<(), IqkError<I::Error>> {
    write_rf(io, path, addr, mask, v)
        .await?
        .map_err(|RfBusy| IqkError::Rf)
}

async fn rf_r<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
) -> Result<u32, IqkError<I::Error>> {
    read_rf(io, path, addr, mask)
        .await?
        .map_err(|RfBusy| IqkError::Rf)
}

async fn bb_w<I: RegIo>(io: &mut I, addr: u32, mask: u32, v: u32) -> Result<(), I::Error> {
    phy::write32_mask(io, addr, mask, v).await
}

async fn bb_r<I: RegIo>(io: &mut I, addr: u32, mask: u32) -> Result<u32, I::Error> {
    phy::read32_mask(io, addr, mask).await
}

/// `_iqk_check_cal`: `true` = failed.
async fn check_cal<I: RegIo>(io: &mut I) -> Result<bool, I::Error> {
    let mut ok = false;
    for _ in 0..=8200 {
        if bb_r(io, 0xBFF8, 0xFF).await? == 0x55 {
            ok = true;
            break;
        }
        io.delay_us(1).await;
    }
    io.delay_us(200).await;
    let fail = if ok {
        bb_r(io, R_NCTL_RPT, B_NCTL_RPT_FLG).await? != 0
    } else {
        true
    };
    bb_w(io, R_NCTL_N1, 0xFF, 0).await?;
    Ok(fail)
}

/// `_iqk_one_shot`.
async fn one_shot<I: RegIo>(io: &mut I, path: u8, bw: u32, ktype: u8) -> Result<bool, I::Error> {
    let p = u32::from(path);
    let (rfctm, cmd) = match ktype {
        ID_FLOK_COARSE => (Some(1), 0x108 | (1 << (4 + p))),
        ID_FLOK_FINE => (Some(1), 0x208 | (1 << (4 + p))),
        ID_FLOK_VBUFFER => (Some(1), 0x308 | (1 << (4 + p))),
        ID_TXK => (Some(0), 0x008 | (1 << (p + 4)) | (((0x8 + bw) & 0xF) << 8)),
        ID_RXK => (Some(1), 0x008 | (1 << (p + 4)) | (((0xB + bw) & 0xF) << 8)),
        _ => return Ok(false),
    };
    if let Some(v) = rfctm {
        bb_w(io, R_P0_RFCTM, B_P0_RFCTM_EN, v).await?;
    }
    phy::write32(io, R_NCTL_CFG, cmd + 1).await?;
    io.delay_us(1).await;
    let fail = check_cal(io).await?;
    bb_w(io, R_P0_RFCTM, B_P0_RFCTM_EN, 0).await?;
    Ok(fail)
}

/// `_lok_res_table` (2 GHz).
async fn lok_res_table<I: RegIo>(
    io: &mut I,
    path: u8,
    ibias: u32,
) -> Result<(), IqkError<I::Error>> {
    rf_w(io, path, RR_LUTWE, RFREG_MASK, 0x2).await?;
    rf_w(io, path, RR_LUTWA, RFREG_MASK, 0x0).await?;
    rf_w(io, path, RR_LUTWD0, RFREG_MASK, ibias).await?;
    rf_w(io, path, RR_LUTWE, RFREG_MASK, 0x0).await?;
    rf_w(io, path, RR_TXVBUF, RR_TXVBUF_DACEN, 0x1).await
}

/// `_iqk_txk_setting` (2 GHz).
async fn txk_setting<I: RegIo>(io: &mut I, path: u8) -> Result<(), IqkError<I::Error>> {
    for (a, m, v) in [
        (RR_XALNA2, RR_XALNA2_SW2, 0x00),
        (RR_TXG1, RR_TXG1_ATT2, 0x0),
        (RR_TXG1, RR_TXG1_ATT1, 0x0),
        (RR_TXG2, RR_TXG2_ATT0, 0x1),
        (RR_TXGA, RR_TXGA_LOK_EXT, 0x0),
        (RR_LUTWE, RR_LUTWE_LOK, 0x1),
        (RR_LUTWA, RR_LUTWA_M1, 0x00),
        (RR_MOD, RR_MOD_IQK, 0x403E),
    ] {
        rf_w(io, path, a, m, v).await?;
    }
    io.delay_us(1).await;
    Ok(())
}

/// `_iqk_lok` (2 GHz); returns `_lok_finetune_check` (true = failed).
async fn lok<I: RegIo>(
    io: &mut I,
    path: u8,
    bw: u32,
    st: &mut Iqk,
) -> Result<bool, IqkError<I::Error>> {
    let p = usize::from(path);
    let iqp = R_KIP_IQP + (u32::from(path) << 8);
    bb_w(io, R_IQK_DIF4, B_IQK_DIF4_TXT, 0x021).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_GR0, 0x0).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_GR1, 0x6).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_TG, 0x0).await?;
    phy::write32(io, iqp, 0x9).await?;
    st.lok_cor_fail[p] = one_shot(io, path, bw, ID_FLOK_COARSE).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_TG, 0x12).await?;
    phy::write32(io, iqp, 0x24).await?;
    one_shot(io, path, bw, ID_FLOK_VBUFFER).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_TG, 0x0).await?;
    phy::write32(io, iqp, 0x9).await?;
    bb_w(io, R_IQK_DIF4, B_IQK_DIF4_TXT, 0x021).await?;
    st.lok_fin_fail[p] = one_shot(io, path, bw, ID_FLOK_FINE).await?;
    rf_w(io, path, RR_TXIG, RR_TXIG_TG, 0x12).await?;
    phy::write32(io, iqp, 0x24).await?;
    one_shot(io, path, bw, ID_FLOK_VBUFFER).await?;
    // _lok_finetune_check
    let t = rf_r(io, path, RR_TXMO, RFREG_MASK).await?;
    let (ci, cq) = (field(t, RR_TXMO_COI), field(t, RR_TXMO_COQ));
    let fail1 = !(2..=0x1D).contains(&ci) || !(2..=0x1D).contains(&cq);
    let t = rf_r(io, path, RR_LOKVB, RFREG_MASK).await?;
    let (vi, vq) = (field(t, RR_LOKVB_COI), field(t, RR_LOKVB_COQ));
    let fail2 = !(2..=0x3D).contains(&vi) || !(2..=0x3D).contains(&vq);
    Ok(fail1 | fail2)
}

const fn field(v: u32, mask: u32) -> u32 {
    (v & mask) >> crate::hci::shift_of(mask)
}

/// `_txk_group_sel` (2 GHz): `true` = failed.
async fn txk_groups<I: RegIo>(
    io: &mut I,
    path: u8,
    bw: u32,
    st: &mut Iqk,
) -> Result<bool, IqkError<I::Error>> {
    let p = u32::from(path);
    let lut = R_CFIR_LUT + (p << 8);
    let mut kfail = false;
    for gp in 0..GROUPS {
        rf_w(io, path, RR_TXIG, RR_TXIG_GR0, G_POWER_RANGE[gp]).await?;
        rf_w(io, path, RR_TXIG, RR_TXIG_GR1, G_TRACK_RANGE[gp]).await?;
        rf_w(io, path, RR_TXIG, RR_TXIG_TG, G_GAIN_BB[gp]).await?;
        phy::write32(io, R_KIP_IQP + (p << 8), G_ITQT[gp]).await?;
        bb_w(io, lut, B_CFIR_LUT_SEL, 1).await?;
        bb_w(io, lut, B_CFIR_LUT_SET, 1).await?;
        bb_w(io, lut, B_CFIR_LUT_G2, 0).await?;
        #[allow(clippy::cast_possible_truncation, reason = "group < 4")]
        bb_w(io, lut, B_CFIR_LUT_GP, gp as u32).await?;
        bb_w(io, R_NCTL_N1, B_NCTL_N1_CIP, 0).await?;
        let fail = one_shot(io, path, bw, ID_TXK).await?;
        #[allow(clippy::cast_possible_truncation, reason = "group < 4")]
        bb_w(io, R_IQKINF, 1 << (8 + gp as u32 + p * 4), u32::from(fail)).await?;
        kfail |= fail;
    }
    let res = R_IQK_RES + (p << 8);
    let pi = usize::from(path);
    if kfail {
        st.nb_txcfir[pi] = 0x4000_0002;
        bb_w(io, res, B_IQK_RES_TXCFIR, 0).await?;
    } else {
        st.nb_txcfir[pi] = 0x4000_0000;
        bb_w(io, res, B_IQK_RES_TXCFIR, 0x5).await?;
    }
    Ok(kfail)
}

/// `_iqk_rxclk_setting` (20 / 40 MHz).
async fn rxclk_setting<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    bb_w(io, R_P0_NRBW, B_P0_NRBW_DBG, 1).await?;
    bb_w(io, R_P1_DBGMOD, B_P1_DBGMOD_ON, 1).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR_PW15, B_ANAPAR_PW15, 0x0F).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR_PW15, B_ANAPAR_PW15, 0x03).await?;
    bb_w(io, R_ANAPAR, B_ANAPAR_15, 0xA001).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR, B_ANAPAR_15, 0xA041).await?;
    for (r, m, v) in [
        (R_P0_RXCK, B_P0_RXCK_VAL, 1),
        (R_P0_RXCK, B_P0_RXCK_ON, 1),
        (R_P1_RXCK, B_P1_RXCK_VAL, 1),
        (R_P1_RXCK, B_P1_RXCK_ON, 1),
        (R_UPD_CLK_ADC, B_UPD_CLK_ADC_ON, 1),
        (R_UPD_CLK_ADC, B_UPD_CLK_ADC_VAL, 0),
    ] {
        bb_w(io, r, m, v).await?;
    }
    Ok(())
}

/// `_iqk_rxk_setting` + `_rxk_group_sel` (2 GHz): `true` = failed.
async fn rxk_groups<I: RegIo>(
    io: &mut I,
    path: u8,
    bw: u32,
    st: &mut Iqk,
) -> Result<bool, IqkError<I::Error>> {
    rf_w(io, path, RR_MOD, RR_MOD_MASK, 0xC).await?;
    rf_w(io, path, RR_RXK, RR_RXK_SEL2G, 1).await?;
    let t = rf_r(io, path, RR_CFGCH, RFREG_MASK).await?;
    rf_w(io, path, RR_RSV4, RFREG_MASK, t).await?;
    let p = u32::from(path);
    let lut = R_CFIR_LUT + (p << 8);
    let mut kfail = false;
    for gp in 0..GROUPS {
        rf_w(io, path, RR_MOD, RR_MOD_RGM, G_IDXRXGAIN[gp]).await?;
        rf_w(io, path, RR_RXBB, RR_RXBB_C2G, G_IDXATTC2[gp]).await?;
        rf_w(io, path, RR_RXBB, RR_RXBB_C1G, G_IDXATTC1[gp]).await?;
        bb_w(io, lut, B_CFIR_LUT_SEL, 1).await?;
        bb_w(io, lut, B_CFIR_LUT_SET, 0).await?;
        #[allow(clippy::cast_possible_truncation, reason = "group < 4")]
        bb_w(io, lut, B_CFIR_LUT_GP_V1, gp as u32).await?;
        let fail = one_shot(io, path, bw, ID_RXK).await?;
        #[allow(clippy::cast_possible_truncation, reason = "group < 4")]
        bb_w(io, R_IQKINF, 1 << (16 + gp as u32 + p * 4), u32::from(fail)).await?;
        kfail |= fail;
    }
    rf_w(io, path, RR_RXK, RR_RXK_SEL5G, 0).await?;
    let res = R_IQK_RES + (p << 8);
    let pi = usize::from(path);
    if kfail {
        st.nb_rxcfir[pi] = 0x4000_0002;
        bb_w(io, res, B_IQK_RES_RXCFIR, 0).await?;
    } else {
        st.nb_rxcfir[pi] = 0x4000_0000;
        bb_w(io, res, B_IQK_RES_RXCFIR, 0x5).await?;
    }
    Ok(kfail)
}

/// `_iqk_by_path` with `_iqk_info_iqk`.
async fn by_path<I: RegIo>(
    io: &mut I,
    path: u8,
    bw: u32,
    st: &mut Iqk,
) -> Result<(), IqkError<I::Error>> {
    // _iqk_txclk_setting
    bb_w(io, R_P0_NRBW, B_P0_NRBW_DBG, 1).await?;
    bb_w(io, R_P1_DBGMOD, B_P1_DBGMOD_ON, 1).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR_PW15, B_ANAPAR_PW15, 0x1F).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR_PW15, B_ANAPAR_PW15, 0x13).await?;
    bb_w(io, R_ANAPAR, B_ANAPAR_15, 0x0001).await?;
    io.delay_us(1).await;
    bb_w(io, R_ANAPAR, B_ANAPAR_15, 0x0041).await?;
    // LOK, three bias values at most
    for ibias in 1..=3 {
        lok_res_table(io, path, ibias).await?;
        txk_setting(io, path).await?;
        if !lok(io, path, bw, st).await? {
            break;
        }
    }
    let p = usize::from(path);
    st.tx_fail[p] = txk_groups(io, path, bw, st).await?;
    rxclk_setting(io).await?;
    st.rx_fail[p] = rxk_groups(io, path, bw, st).await?;
    // _iqk_info_iqk
    let sh = u32::from(path) * 4;
    for (m, f) in [
        (B_IQKINF_FCOR, st.lok_cor_fail[p]),
        (B_IQKINF_FFIN, st.lok_fin_fail[p]),
        (B_IQKINF_FTX, st.tx_fail[p]),
        (B_IQKINF_F_RX, st.rx_fail[p]),
    ] {
        bb_w(io, R_IQKINF, m << sh, u32::from(f)).await?;
    }
    let off = u32::from(path) << 8;
    st.bp[p] = [
        phy::read32_mask(io, R_IQK_RES + off, u32::MAX).await?,
        phy::read32_mask(io, R_TXIQC + off, u32::MAX).await?,
        phy::read32_mask(io, R_RXIQC + off, u32::MAX).await?,
    ];
    bb_w(io, R_IQKINF2, B_IQKINF2_KCNT, st.times).await?;
    if bb_r(io, R_IQKINF, B_IQKINF_FAIL << sh).await? != 0 {
        st.fail_cnt += 1;
    }
    bb_w(io, R_IQKINF2, B_IQKINF2_FCNT << sh, st.fail_cnt).await?;
    Ok(())
}

/// `_iqk_restore`.
async fn restore<I: RegIo>(io: &mut I, path: u8, st: &Iqk) -> Result<(), IqkError<I::Error>> {
    let p = usize::from(path);
    let off = u32::from(path) << 8;
    phy::write32(io, R_TXIQC + off, st.nb_txcfir[p]).await?;
    phy::write32(io, R_RXIQC + off, st.nb_rxcfir[p]).await?;
    phy::write32(io, R_NCTL_CFG, 0x0000_0E19 + (u32::from(path) << 4)).await?;
    check_cal(io).await?;
    bb_w(io, R_NCTL_N1, B_NCTL_N1_CIP, 0).await?;
    phy::write32(io, R_NCTL_RPT, 0).await?;
    phy::write32(io, R_KIP_SYSCFG, 0x8000_0000).await?;
    bb_w(io, R_CFIR_SYS, B_IQK_RES_K, 0).await?;
    bb_w(io, R_IQRSN, B_IQRSN_K1, 0).await?;
    bb_w(io, R_IQRSN, B_IQRSN_K2, 0).await?;
    rf_w(io, path, RR_LUTWE, RR_LUTWE_LOK, 0).await?;
    rf_w(io, path, RR_LUTWE, RR_LUTWE_LOK, 0).await?;
    rf_w(io, path, RR_MOD, RR_MOD_MASK, 0x3).await?;
    rf_w(io, path, RR_RSV1, RR_RSV1_RST, 1).await?;
    rf_w(io, path, RR_BBDC, RR_BBDC_SEL, 1).await
}

/// `_doiqk` for one path.
async fn do_iqk<I: RegIo>(
    io: &mut I,
    path: u8,
    c: &Chan,
    st: &mut Iqk,
) -> Result<(), IqkError<I::Error>> {
    st.times += 1;
    let bw = match c.bw {
        Bw::B20 => 0,
        Bw::B40 => 1,
    };
    let sh = u32::from(path) * 16;
    // _iqk_get_ch_info
    bb_w(io, R_IQKINF, B_IQKINF_VER, IQK_VER).await?;
    bb_w(io, R_IQKCH, B_IQKCH_BAND << sh, 0).await?;
    bb_w(io, R_IQKCH, B_IQKCH_BW << sh, bw).await?;
    bb_w(io, R_IQKCH, B_IQKCH_CH << sh, u32::from(c.central)).await?;
    // backups
    let mut bb_bak = [0u32; RTW8852B_BACKUP_BB_REGS.len()];
    for (v, &r) in bb_bak.iter_mut().zip(&RTW8852B_BACKUP_BB_REGS) {
        *v = phy::read32_mask(io, r, u32::MAX).await?;
    }
    let mut rf_bak = [0u32; RTW8852B_BACKUP_RF_REGS.len()];
    for (v, &r) in rf_bak.iter_mut().zip(&RTW8852B_BACKUP_RF_REGS) {
        *v = rf_r(io, path, r, RFREG_MASK).await?;
    }
    // _iqk_macbb_setting (paths A + B)
    for &(a, m, d) in &RTW8852B_SET_NONDBCC_PATH01 {
        bb_w(io, a, m, d).await?;
    }
    // _iqk_preset (table index 0)
    let off = u32::from(path) << 8;
    bb_w(io, R_COEF_SEL + off, B_COEF_SEL_IQC, 0).await?;
    bb_w(io, R_CFIR_LUT + off, B_CFIR_LUT_G3, 0).await?;
    rf_w(io, path, RR_RSV1, RR_RSV1_RST, 0).await?;
    rf_w(io, path, RR_BBDC, RR_BBDC_SEL, 0).await?;
    phy::write32(io, R_NCTL_RPT, 0x0000_0080).await?;
    phy::write32(io, R_KIP_SYSCFG, 0x81FF_010A).await?;
    by_path(io, path, bw, st).await?;
    restore(io, path, st).await?;
    // _iqk_afebb_restore
    for &(a, m, d) in &RTW8852B_RESTORE_NONDBCC_PATH01 {
        bb_w(io, a, m, d).await?;
    }
    for (&v, &r) in bb_bak.iter().zip(&RTW8852B_BACKUP_BB_REGS) {
        phy::write32(io, r, v).await?;
    }
    for (&v, &r) in rf_bak.iter().zip(&RTW8852B_BACKUP_RF_REGS) {
        rf_w(io, path, r, RFREG_MASK, v).await?;
    }
    Ok(())
}

/// `rtw8852b_iqk(phy 0)`: scheduler TX off, wait for RX mode, IQK on paths
/// A and B, TX back.
///
/// # Errors
/// [`IqkError`].
pub async fn iqk<I: RegIo>(
    io: &mut I,
    reg: &mut RegMsg,
    c: &Chan,
    st: &mut Iqk,
) -> Result<(), IqkError<I::Error>> {
    #[allow(clippy::cast_possible_truncation, reason = "16-bit field")]
    let all = B_AX_CTN_TXEN_ALL_MASK as u16;
    let tx_en = io.read16(R_AX_CTN_TXEN).await?;
    reg.sch_tx_en(io, 0, all).await.map_err(IqkError::RegMsg)?;
    for p in 0..2 {
        for _ in 0..=2500 {
            if rf_r(io, p, RR_MOD, RR_MOD_MASK).await? != 2 {
                break;
            }
            io.delay_us(2).await;
        }
    }
    // _iqk_init
    phy::write32(io, R_IQKINF, 0).await?;
    for path in 0..2 {
        do_iqk(io, path, c, st).await?;
    }
    reg.sch_tx_en(io, tx_en, all)
        .await
        .map_err(IqkError::RegMsg)?;
    Ok(())
}
