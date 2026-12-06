//! Digital pre-distortion calibration of the 8852B on 2.4 GHz (rtw89
//! `rtw8852b_rfk.c` `rtw8852b_dpk`, first run: no reload, table index 0,
//! no external PA): per path KIP power / clock, TX AGC, RF set-up, RX DC,
//! KIP preset, RX AGC, the gain loop (`_dpk_agc`: sync, digital gain, RX
//! baseband, gain-loss index, TX AGC steps), thermal, MDPD learning,
//! results; BB / KIP / RF backed up around it and TSSI tracking held.

use longfred_80211::files::FirmwareFiles;

use crate::channel::{Bw, Chan};
use crate::chip_tables::{RTW8852B_BACKUP_BB_REGS, RTW8852B_BACKUP_RF_REGS};
use crate::h2creg::RegMsg;
use crate::hci::RegIo;
use crate::phy_init::{self as phy, RFREG_MASK, RfBusy, read_rf, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::rfk::{self, RfkError};

/// `RFREG_MASKRXBB` (`rtw8852b_rfk.c`).
const MASK_RXBB: u32 = 0x003E0;
/// `DPK_TXAGC_LOWER` / `_UPPER` / `_INVAL`.
const TXAGC_LOWER: u8 = 0x2E;
const TXAGC_UPPER: u8 = 0x3F;
const TXAGC_INVAL: u8 = 0xFF;
/// `enum rtw8852b_dpk_id` used here.
const SYNC: u32 = 0x10;
const MDPK_IDL: u32 = 0x11;
const GAIN_LOSS: u32 = 0x13;
const DPK_RXAGC: u32 = 0x15;
const KIP_PRESET: u32 = 0x16;
const DPK_TXAGC: u32 = 0x19;
/// `kip_reg` of `_dpk_cal_select`.
const KIP_REGS: [u32; 3] = [0x813C, 0x8124, 0x8120];
/// `_dpk_sync_check` thresholds.
const SYNC_TH_DC: u32 = 200;
const SYNC_TH_CORR: u32 = 170;
/// `_dpk_dgain_mapping` bounds.
const DGAIN_BND: [u16; 15] = [
    0xBF1, 0xAA5, 0x97D, 0x875, 0x789, 0x6B7, 0x5FC, 0x556, 0x4C1, 0x43D, 0x3C7, 0x35E, 0x2AC,
    0x262, 0x220,
];
/// `pwsf` of `_dpk_fill_result`.
const PWSF: u32 = 0x78;

/// One calibrated channel of a path (`struct rtw89_dpk_bkup_para`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DpkBkup {
    pub ch: u8,
    pub bw: u8,
    pub path_ok: bool,
    pub txagc: u8,
    pub pwsf: u16,
    pub gs: u8,
    pub ther_dpk: u8,
}

/// `struct rtw89_dpk_info` (2.4 GHz, two tables per path).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dpk {
    /// `dpk_gs[0]` from [`crate::rfk::RfkState::dpk_gs`].
    pub gs: u8,
    pub cur_idx: [usize; 2],
    pub bp: [[DpkBkup; 2]; 2],
    pub corr: [(u32, u32); 2],
    pub dc: [(u32, u32); 2],
}

type R<T, I, F> = Result<T, RfkError<<I as RegIo>::Error, <F as FirmwareFiles>::Error>>;

async fn bb_w<I: RegIo, F: FirmwareFiles>(io: &mut I, a: u32, m: u32, v: u32) -> R<(), I, F> {
    phy::write32_mask(io, a, m, v).await.map_err(RfkError::Io)
}

async fn bb_r<I: RegIo, F: FirmwareFiles>(io: &mut I, a: u32, m: u32) -> R<u32, I, F> {
    phy::read32_mask(io, a, m).await.map_err(RfkError::Io)
}

async fn bb_clr<I: RegIo, F: FirmwareFiles>(io: &mut I, a: u32, m: u32) -> R<(), I, F> {
    io.write32_clr(a + phy::CR_BASE, m)
        .await
        .map_err(RfkError::Io)
}

async fn rf_w<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    p: u8,
    a: u32,
    m: u32,
    v: u32,
) -> R<(), I, F> {
    write_rf(io, p, a, m, v)
        .await
        .map_err(RfkError::Io)?
        .map_err(|RfBusy| RfkError::Rf)
}

async fn rf_r<I: RegIo, F: FirmwareFiles>(io: &mut I, p: u8, a: u32, m: u32) -> R<u32, I, F> {
    read_rf(io, p, a, m)
        .await
        .map_err(RfkError::Io)?
        .map_err(|RfBusy| RfkError::Rf)
}

/// `abs(sign_extend32(v, 11))`.
#[allow(clippy::cast_possible_wrap, reason = "12-bit two's complement")]
const fn abs12(v: u32) -> u32 {
    ((((v & 0xFFF) << 20) as i32) >> 20).unsigned_abs()
}

/// `_dpk_one_shot`.
async fn one_shot<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8, id: u32) -> R<(), I, F> {
    let cmd = (id << 8) | (0x19 + (u32::from(path) << 4));
    phy::write32(io, R_NCTL_CFG, cmd)
        .await
        .map_err(RfkError::Io)?;
    for _ in 0..=20_000 {
        if bb_r::<I, F>(io, 0xBFF8, 0xFF).await? == 0x55 {
            break;
        }
        io.delay_us(1).await;
    }
    io.delay_us(1).await;
    phy::write32(io, R_KIP_RPT1, 0x0003_0000)
        .await
        .map_err(RfkError::Io)?;
    for _ in 0..=2000 {
        if bb_r::<I, F>(io, 0x80FC, 0xFFFF).await? == 0x8000 {
            break;
        }
        io.delay_us(1).await;
    }
    bb_w::<I, F>(io, R_NCTL_N1, 0xFF, 0).await
}

/// `_dpk_order_convert`.
async fn order<I: RegIo, F: FirmwareFiles>(io: &mut I) -> R<u32, I, F> {
    Ok(0x3 >> bb_r::<I, F>(io, R_LDL_NORM, B_LDL_NORM_OP).await?)
}

/// `_dpk_onoff`.
async fn onoff<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    off: bool,
    st: &Dpk,
) -> R<(), I, F> {
    let p = usize::from(path);
    let k = st.cur_idx[p];
    let val = u32::from(!off && st.bp[p][k].path_ok);
    #[allow(clippy::cast_possible_truncation, reason = "index < 2")]
    let a = R_DPD_CH0A + (u32::from(path) << 8) + ((k as u32) << 2);
    let o = order::<I, F>(io).await?;
    bb_w::<I, F>(io, a, 0xFF00_0000, (o << 1) | val).await
}

/// `_dpk_kip_set_txagc`.
async fn set_txagc<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8, txagc: u8) -> R<(), I, F> {
    rf_w::<I, F>(io, path, RR_TXAGC, RFREG_MASK, u32::from(txagc)).await?;
    bb_w::<I, F>(io, R_P0_RFCTM, B_P0_RFCTM_EN, 1).await?;
    one_shot::<I, F>(io, path, DPK_TXAGC).await?;
    bb_w::<I, F>(io, R_P0_RFCTM, B_P0_RFCTM_EN, 0).await
}

/// `_dpk_set_offset`: TX AGC − offset within the DPK bounds.
async fn set_offset<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8, offset: i32) -> R<u8, I, F> {
    #[allow(clippy::cast_possible_wrap, reason = "6-bit value")]
    let cur = rf_r::<I, F>(io, path, RR_TXAGC, RFREG_MASK).await? as i32;
    let t = (cur - offset).clamp(i32::from(TXAGC_LOWER), i32::from(TXAGC_UPPER));
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0x2E..=0x3F"
    )]
    let t = t as u8;
    set_txagc::<I, F>(io, path, t).await?;
    Ok(t)
}

/// `_dpk_sync` with `_dpk_sync_check`: `true` = failed.
async fn sync<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8, st: &mut Dpk) -> R<bool, I, F> {
    one_shot::<I, F>(io, path, SYNC).await?;
    bb_clr::<I, F>(io, R_KIP_RPT1, B_KIP_RPT1_SEL).await?;
    let ci = bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_CORI).await?;
    let cv = bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_CORV).await?;
    bb_w::<I, F>(io, R_KIP_RPT1, B_KIP_RPT1_SEL, 0x9).await?;
    let di = abs12(bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_DCI).await?);
    let dq = abs12(bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_DCQ).await?);
    let p = usize::from(path);
    st.corr[p] = (ci, cv);
    st.dc[p] = (di, dq);
    Ok(di > SYNC_TH_DC || dq > SYNC_TH_DC || cv < SYNC_TH_CORR)
}

/// `_dpk_dgain_mapping`.
fn dgain_offset(dgain: u32) -> i32 {
    let below = DGAIN_BND.iter().filter(|&&b| dgain < u32::from(b)).count();
    // below = 0 or 1 → 6, then one less per bound.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "≤ 15"
    )]
    let b = below as i32;
    if b <= 1 { 6 } else { 7 - b }
}

/// `_dpk_pas_read(is_check = true)`.
async fn pas_check<I: RegIo, F: FirmwareFiles>(io: &mut I) -> R<bool, I, F> {
    bb_w::<I, F>(io, R_KIP_RPT1, 0x00FF_0000, 0x06).await?;
    bb_w::<I, F>(io, R_DPK_CFG2, B_DPK_CFG2_ST, 0).await?;
    bb_w::<I, F>(io, R_DPK_CFG3, 0x00FF_0000, 0x08).await?;
    let mut pw = [0u64; 2];
    for (x, sel) in pw.iter_mut().zip([0x00, 0x1F]) {
        bb_w::<I, F>(io, R_DPK_CFG3, 0xFF00_0000, sel).await?;
        let i = u64::from(abs12(bb_r::<I, F>(io, R_RPT_COM, 0xFFFF_0000).await?));
        let q = u64::from(abs12(bb_r::<I, F>(io, R_RPT_COM, 0xFFFF).await?));
        *x = i * i + q * q;
    }
    Ok(pw[0] >= pw[1] * 8 / 5)
}

/// `_dpk_table_select`.
async fn table_select<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    kidx: usize,
    gain: u32,
) -> R<(), I, F> {
    #[allow(clippy::cast_possible_truncation, reason = "index < 2")]
    let v = 0x80 + (kidx as u32) * 0x20 + gain * 0x10;
    bb_w::<I, F>(io, R_DPD_CH0 + (u32::from(path) << 8), 0xFF00_0000, v).await
}

/// `_dpk_agc` for 20 / 40 MHz; returns the TX AGC or [`TXAGC_INVAL`].
#[allow(clippy::too_many_lines, reason = "the state machine of _dpk_agc")]
async fn agc<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    kidx: usize,
    st: &mut Dpk,
) -> R<u8, I, F> {
    #[derive(Clone, Copy, PartialEq)]
    enum Step {
        SyncDgain,
        GainAdj,
        GainLossIdx,
        GlGt,
        GlLt,
        SetTxGain,
    }
    let p = u32::from(path);
    let mut step = Step::SyncDgain;
    let (mut txagc, mut gl_idx, mut dgain) = (0x38u8, 0u32, 0u32);
    let (mut agc_cnt, mut limited_rxbb, mut limit) = (0, false, 200);
    loop {
        let mut goout = false;
        match step {
            Step::SyncDgain => {
                if sync::<I, F>(io, path, st).await? {
                    txagc = TXAGC_INVAL;
                    goout = true;
                } else {
                    bb_w::<I, F>(io, R_KIP_RPT1, B_KIP_RPT1_SEL, 0).await?;
                    dgain = bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_DCI).await?;
                    step = if limited_rxbb {
                        Step::GainLossIdx
                    } else {
                        Step::GainAdj
                    };
                }
            }
            Step::GainAdj => {
                #[allow(clippy::cast_possible_wrap, reason = "5-bit field")]
                let cur = rf_r::<I, F>(io, path, RR_MOD, MASK_RXBB).await? as i32;
                let off = dgain_offset(dgain);
                let rxbb = cur + off;
                let rxbb = if rxbb > 0x1F {
                    limited_rxbb = true;
                    0x1F
                } else if rxbb < 0 {
                    limited_rxbb = true;
                    0
                } else {
                    rxbb
                };
                #[allow(clippy::cast_sign_loss, reason = "0..=0x1F")]
                rf_w::<I, F>(io, path, RR_MOD, MASK_RXBB, rxbb as u32).await?;
                if off != 0 || agc_cnt == 0 {
                    // 20 / 40 MHz: _dpk_bypass_rxcfir(true)
                    bb_w::<I, F>(io, R_RXIQC + (p << 8), B_RXIQC_BYPASS2, 1).await?;
                    bb_w::<I, F>(io, R_RXIQC + (p << 8), B_RXIQC_BYPASS, 1).await?;
                }
                step = if (342..=1922).contains(&dgain) {
                    Step::GainLossIdx
                } else {
                    Step::SyncDgain
                };
                agc_cnt += 1;
            }
            Step::GainLossIdx => {
                table_select::<I, F>(io, path, kidx, 1).await?;
                one_shot::<I, F>(io, path, GAIN_LOSS).await?;
                bb_w::<I, F>(io, R_KIP_RPT1, B_KIP_RPT1_SEL, 0x6).await?;
                bb_w::<I, F>(io, R_DPK_CFG2, B_DPK_CFG2_ST, 1).await?;
                gl_idx = bb_r::<I, F>(io, R_RPT_COM, B_PRT_COM_GL).await?;
                step = if (gl_idx == 0 && pas_check::<I, F>(io).await?) || gl_idx >= 7 {
                    Step::GlGt
                } else if gl_idx == 0 {
                    Step::GlLt
                } else {
                    Step::SetTxGain
                };
            }
            Step::GlGt => {
                if txagc == TXAGC_LOWER {
                    goout = true;
                } else {
                    txagc = set_offset::<I, F>(io, path, 3).await?;
                }
                step = Step::GainLossIdx;
                agc_cnt += 1;
            }
            Step::GlLt => {
                if txagc == TXAGC_UPPER {
                    goout = true;
                } else {
                    // offset 0xFE as s8 = −2
                    txagc = set_offset::<I, F>(io, path, -2).await?;
                }
                step = Step::GainLossIdx;
                agc_cnt += 1;
            }
            Step::SetTxGain => {
                #[allow(clippy::cast_possible_wrap, reason = "4-bit index")]
                {
                    txagc = set_offset::<I, F>(io, path, gl_idx as i32).await?;
                }
                goout = true;
                agc_cnt += 1;
            }
        }
        limit -= 1;
        if goout || agc_cnt >= 6 || limit < 0 {
            break;
        }
    }
    Ok(txagc)
}

/// `_dpk_main(gain 1)`: `true` = failed.
async fn main_path<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    st: &mut Dpk,
) -> R<bool, I, F> {
    let p = usize::from(path);
    let pp = u32::from(path);
    let kidx = st.cur_idx[p];
    // _rfk_rf_direct_cntrl / _rfk_drf_direct_cntrl (false)
    rf_w::<I, F>(io, path, RR_RSV1, RR_RSV1_RST, 0).await?;
    rf_w::<I, F>(io, path, RR_BBDC, RR_BBDC_SEL, 0).await?;
    // _dpk_kip_pwr_clk_on
    phy::write32(io, R_NCTL_RPT, 0x0000_0080)
        .await
        .map_err(RfkError::Io)?;
    phy::write32(io, R_KIP_SYSCFG, 0x807F_030A)
        .await
        .map_err(RfkError::Io)?;
    phy::write32(io, R_CFIR_SYS + (pp << 8), 0xCE00_0A08)
        .await
        .map_err(RfkError::Io)?;
    set_txagc::<I, F>(io, path, 0x38).await?;
    // _dpk_rf_setting (2 GHz)
    rf_w::<I, F>(io, path, RR_MOD, RFREG_MASK, 0x5_0220).await?;
    rf_w::<I, F>(io, path, RR_RXBB, RR_RXBB_FATT, 0xF2).await?;
    rf_w::<I, F>(io, path, RR_LUTDBG, RR_LUTDBG_TIA, 1).await?;
    rf_w::<I, F>(io, path, RR_TIA, RR_TIA_N6, 1).await?;
    rf_w::<I, F>(io, path, RR_RCKD, RR_RCKD_BW, 1).await?;
    rf_w::<I, F>(
        io,
        path,
        RR_BTC,
        RR_BTC_TXBB,
        u32::from(st.bp[p][kidx].bw) + 1,
    )
    .await?;
    rf_w::<I, F>(io, path, RR_BTC, RR_BTC_RXBB, 0).await?;
    // _dpk_rx_dck
    rf_w::<I, F>(io, path, RR_RXBB2, RR_EN_TIA_IDA, 0x3).await?;
    rf_w::<I, F>(io, path, RR_DCK1, RR_DCK1_CLR, 0).await?;
    rf_w::<I, F>(io, path, RR_DCK, RR_DCK_LV, 0).await?;
    rf_w::<I, F>(io, path, RR_DCK, RR_DCK_LV, 1).await?;
    io.delay_us(1000).await;
    // _dpk_kip_preset (_dpk_tpg_sel: 40 MHz → 2, 20 MHz → 1)
    let tpg = if st.bp[p][kidx].bw == 1 { 2 } else { 1 };
    bb_w::<I, F>(io, R_TPG_MOD, B_TPG_MOD_F, tpg).await?;
    one_shot::<I, F>(io, path, KIP_PRESET).await?;
    // _dpk_kip_set_rxagc
    let m = rf_r::<I, F>(io, path, RR_MOD, RFREG_MASK).await?;
    bb_w::<I, F>(io, R_KIP_MOD, B_KIP_MOD, m).await?;
    bb_w::<I, F>(io, R_P0_RFCTM, B_P0_RFCTM_EN, 1).await?;
    one_shot::<I, F>(io, path, DPK_RXAGC).await?;
    bb_w::<I, F>(io, R_P0_RFCTM, B_P0_RFCTM_EN, 0).await?;
    bb_w::<I, F>(io, R_KIP_RPT1, B_KIP_RPT1_SEL_V1, 0x8).await?;
    table_select::<I, F>(io, path, kidx, 1).await?;
    let txagc = agc::<I, F>(io, path, kidx, st).await?;
    let fail = txagc == TXAGC_INVAL;
    if !fail {
        // _dpk_get_thermal
        rf_w::<I, F>(io, path, RR_TM, RR_TM_TRI, 1).await?;
        rf_w::<I, F>(io, path, RR_TM, RR_TM_TRI, 0).await?;
        rf_w::<I, F>(io, path, RR_TM, RR_TM_TRI, 1).await?;
        io.delay_us(200).await;
        #[allow(clippy::cast_possible_truncation, reason = "6-bit thermal")]
        {
            st.bp[p][kidx].ther_dpk = rf_r::<I, F>(io, path, RR_TM, RR_TM_VAL).await? as u8;
        }
        // _dpk_idl_mpa: 2 GHz → MDPD order 0
        bb_w::<I, F>(io, R_LDL_NORM, B_LDL_NORM_OP, 0).await?;
        bb_w::<I, F>(io, R_LDL_NORM, B_LDL_NORM_PN, 0x3).await?;
        bb_w::<I, F>(io, R_MDPK_SYNC, B_MDPK_SYNC_MAN, 1).await?;
        one_shot::<I, F>(io, path, MDPK_IDL).await?;
        rf_w::<I, F>(io, path, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX).await?;
        fill_result::<I, F>(io, path, kidx, txagc, st).await?;
    }
    st.bp[p][kidx].path_ok = !fail;
    Ok(fail)
}

/// `_dpk_fill_result(gain 1)`.
async fn fill_result<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    kidx: usize,
    txagc: u8,
    st: &mut Dpk,
) -> R<(), I, F> {
    let p = usize::from(path);
    let pp = u32::from(path) << 8;
    #[allow(clippy::cast_possible_truncation, reason = "index < 2")]
    let k = kidx as u32;
    bb_w::<I, F>(io, R_COEF_SEL + pp, B_COEF_SEL_MDPD, k).await?;
    st.bp[p][kidx].txagc = txagc;
    bb_w::<I, F>(
        io,
        R_TXAGC_RFK + pp,
        0x3F << ((1 << 3) + (k << 4)),
        u32::from(txagc),
    )
    .await?;
    #[allow(clippy::cast_possible_truncation, reason = "0x78")]
    {
        st.bp[p][kidx].pwsf = PWSF as u16;
    }
    bb_w::<I, F>(io, R_DPD_BND + pp + (k << 2), 0x1FF << (1 << 4), PWSF).await?;
    bb_w::<I, F>(io, R_LOAD_COEF + pp, B_LOAD_COEF_MDPD, 1).await?;
    bb_w::<I, F>(io, R_LOAD_COEF + pp, B_LOAD_COEF_MDPD, 0).await?;
    st.bp[p][kidx].gs = st.gs;
    let ch0a = R_DPD_CH0A + pp + (k << 2);
    let v = if st.gs == 0x7F {
        0x007F_7F7F
    } else {
        0x005B_5B5B
    };
    phy::write32(io, ch0a, v).await.map_err(RfkError::Io)?;
    let o = order::<I, F>(io).await?;
    bb_w::<I, F>(io, ch0a, B_DPD_ORDER_V1, o).await?;
    phy::write32(io, R_DPD_V1 + pp, 0)
        .await
        .map_err(RfkError::Io)?;
    bb_w::<I, F>(io, R_MDPK_SYNC, B_MDPK_SYNC_SEL, 0).await
}

/// `rtw8852b_dpk(phy 0)`: scheduler TX off, wait for RX mode,
/// `_dpk_cal_select` on both paths, TX back.
///
/// # Errors
/// [`RfkError`].
#[allow(clippy::too_many_lines, reason = "the sequence of _dpk_cal_select")]
pub async fn dpk<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    reg: &mut RegMsg,
    c: &Chan,
    tssi_mode: [bool; 2],
    cv: u8,
    st: &mut Dpk,
) -> R<(), I, F> {
    #[allow(clippy::cast_possible_truncation, reason = "16-bit field")]
    let all = B_AX_CTN_TXEN_ALL_MASK as u16;
    let tx_en = io.read16(R_AX_CTN_TXEN).await.map_err(RfkError::Io)?;
    reg.sch_tx_en(io, 0, all).await.map_err(RfkError::RegMsg)?;
    rfk::wait_rx_mode::<I, F>(io).await?;
    st.cur_idx = [0, 0];
    let mut bb_bak = [0u32; RTW8852B_BACKUP_BB_REGS.len()];
    for (v, &r) in bb_bak.iter_mut().zip(&RTW8852B_BACKUP_BB_REGS) {
        *v = bb_r::<I, F>(io, r, u32::MAX).await?;
    }
    let mut kip_bak = [[0u32; 3]; 2];
    let mut rf_bak = [[0u32; RTW8852B_BACKUP_RF_REGS.len()]; 2];
    for path in 0..2u8 {
        let p = usize::from(path);
        for (v, &r) in kip_bak[p].iter_mut().zip(&KIP_REGS) {
            *v = bb_r::<I, F>(io, r + (u32::from(path) << 8), u32::MAX).await?;
        }
        for (v, &r) in rf_bak[p].iter_mut().zip(&RTW8852B_BACKUP_RF_REGS) {
            *v = rf_r::<I, F>(io, path, r, RFREG_MASK).await?;
        }
        // _dpk_information
        st.bp[p][0].ch = c.central;
        st.bp[p][0].bw = match c.bw {
            Bw::B20 => 0,
            Bw::B40 => 1,
        };
        if tssi_mode[p] {
            bb_w::<I, F>(
                io,
                R_P0_TSSI_TRK + (u32::from(path) << 13),
                B_P0_TSSI_TRK_EN,
                1,
            )
            .await?;
        }
    }
    rfk::apply::<I, F>(io, files, "rtw8852b_dpk_afe_defs").await?;
    for path in 0..2u8 {
        let fail = main_path::<I, F>(io, path, st).await?;
        onoff::<I, F>(io, path, fail, st).await?;
    }
    rfk::apply::<I, F>(io, files, "rtw8852b_dpk_afe_restore_defs").await?;
    for (&v, &r) in bb_bak.iter().zip(&RTW8852B_BACKUP_BB_REGS) {
        phy::write32(io, r, v).await.map_err(RfkError::Io)?;
    }
    for path in 0..2u8 {
        let p = usize::from(path);
        // _dpk_kip_restore
        rfk::apply::<I, F>(io, files, "rtw8852b_dpk_kip_defs").await?;
        if cv > 0 {
            bb_w::<I, F>(io, R_DPD_COM + (u32::from(path) << 8), B_DPD_COM_OF, 1).await?;
        }
        for (&v, &r) in kip_bak[p].iter().zip(&KIP_REGS) {
            phy::write32(io, r + (u32::from(path) << 8), v)
                .await
                .map_err(RfkError::Io)?;
        }
        for (&v, &r) in rf_bak[p].iter().zip(&RTW8852B_BACKUP_RF_REGS) {
            rf_w::<I, F>(io, path, r, RFREG_MASK, v).await?;
        }
        if tssi_mode[p] {
            bb_w::<I, F>(
                io,
                R_P0_TSSI_TRK + (u32::from(path) << 13),
                B_P0_TSSI_TRK_EN,
                0,
            )
            .await?;
        }
    }
    reg.sch_tx_en(io, tx_en, all)
        .await
        .map_err(RfkError::RegMsg)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dgain_mapping_follows_the_bounds() {
        assert_eq!(dgain_offset(0xFFF), 6);
        assert_eq!(dgain_offset(0xBF0), 6, "between bnd[0] and bnd[1]");
        assert_eq!(dgain_offset(0xAA4), 5);
        assert_eq!(dgain_offset(0x5FC), 1, "bnd[6] ≤ g < bnd[5]");
        assert_eq!(dgain_offset(0x556), 0, "bnd[7] ≤ g < bnd[6]");
        assert_eq!(dgain_offset(0x21F), -8, "below bnd[14]");
    }
}
