//! TX power control by TSSI on 2.4 GHz (rtw89 `rtw8852b_rfk.c`
//! `rtw8852b_tssi(phy, hwtx_en = true)`): per path RF / system / power
//! control lists, DCK, the thermal meter table (tracking deltas from the
//! firmware element `TXPWR_TRK`, else the driver tables), DAC gain, slope,
//! default alignment, then the alignment measured with PMAC test frames
//! (`_tssi_alimentk`, cached per channel); TSSI on and the DE values of the
//! eFuse.

use longfred_80211::files::FirmwareFiles;

use crate::bb::{self, EfuseGain, RxPath, Subband};
use crate::chip_tables::{
    RTW8852BX_PMAC_HT20_MCS7_TBL, TSSI_CW_DEFAULT_MASK, TSSI_CW_RPT_ADDR, TSSI_DE_CCK_LONG,
    TSSI_DE_CCK_SHORT, TSSI_DE_MCS_5M, TSSI_DE_MCS_10M, TSSI_DE_MCS_20M, TSSI_DE_MCS_40M,
    TSSI_DE_MCS_80M, TSSI_DE_MCS_80M_80M, TSSI_TRIGGER,
};
use crate::dmac::enc;
use crate::efuse::{Efuse, log};
use crate::elements::Elements;
use crate::h2creg::RegMsg;
use crate::hci::RegIo;
use crate::phy_init::{self as phy, RfBusy, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::rfk::{self, RfkError};
use crate::tables::{Tables, TablesError};

/// `_TSSI_DE_MASK`.
const DE_MASK: u32 = 0x003F_F000;
/// `DELTA_SWINGIDX_SIZE`.
const SWING: usize = 30;
/// `_tssi_alimentk`: power steps (2 GHz, 1/4 dBm), frames, period.
const ALIM_POWER: [i32; 4] = [48, 20, 4, 4];
const ALIM_CNT: u32 = 100;
const ALIM_PERIOD: u32 = 5000;
/// `bb_reg` of `_tssi_alimentk`.
const ALIM_BB_REGS: [u32; 8] = [
    0x5820, 0x7820, 0x4978, 0x58E4, 0x78E4, 0x49C0, 0x0D18, 0x0D80,
];
/// `_tssi_cw_default_addr` of path A (path B: + 0x2000).
const CW_DEFAULT_ADDR: [u32; 4] = [0x5634, 0x5630, 0x5630, 0x5630];
/// `RTW89_FW_TXPWR_TRK_TYPE_2GB_N` … `2GA_P`.
const TRK_2GB_N: u32 = 8;
const TRK_2GB_P: u32 = 9;
const TRK_2GA_N: u32 = 10;
const TRK_2GA_P: u32 = 11;

/// `struct rtw89_tssi_info` (2.4 GHz part).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tssi {
    pub thermal: [u8; 2],
    /// CCK DE per channel group (6).
    pub cck: [[i8; 6]; 2],
    /// MCS DE: 5 × 2 GHz, 14 × 5 GHz.
    pub mcs: [[i8; 19]; 2],
    /// Trim per trim group (8), from phycap.
    pub trim: [[i8; 8]; 2],
    pub alignment_done: [bool; 2],
    pub alignment_value: [[u32; 4]; 2],
    /// `alignment_backup_by_ch` for channels 1–14.
    pub backup_by_ch: [[Option<[u32; 4]>; 14]; 2],
    /// `rtwdev->is_tssi_mode`.
    pub mode: [bool; 2],
}

#[allow(clippy::cast_possible_wrap, reason = "s8 in the eFuse")]
const fn s8(v: u8) -> i8 {
    v as i8
}

impl Tssi {
    /// `rtw8852bx_efuse_parsing_tssi` + `rtw8852bx_phycap_parsing_tssi`.
    #[must_use]
    pub fn from_efuse(e: &Efuse) -> Self {
        let mut t = Self {
            thermal: [e.cal_byte(log::PATH_A_THERM), e.cal_byte(log::PATH_B_THERM)],
            ..Self::default()
        };
        for (p, base) in [log::PATH_A_TSSI, log::PATH_B_TSSI].into_iter().enumerate() {
            for i in 0..6 {
                t.cck[p][i] = s8(e.cal_byte(base + i));
            }
            for i in 0..5 {
                t.mcs[p][i] = s8(e.cal_byte(base + 6 + i));
            }
            for i in 0..14 {
                t.mcs[p][5 + i] = s8(e.cal_byte(base + 18 + i));
            }
        }
        let mut pg = false;
        for (p, addr) in [0x5D6u32, 0x5AB].into_iter().enumerate() {
            for j in 0..8u32 {
                let v = e.phycap_byte(addr - j);
                t.trim[p][j as usize] = s8(v);
                pg |= v != 0xFF;
            }
        }
        if !pg {
            t.trim = [[0; 8]; 2];
        }
        t
    }
}

/// TSSI failure.
pub type TssiError<E, T> = RfkError<E, T>;
type R<T, I, F> = Result<T, TssiError<<I as RegIo>::Error, <F as FirmwareFiles>::Error>>;

async fn bb_w<I: RegIo, F: FirmwareFiles>(io: &mut I, addr: u32, mask: u32, v: u32) -> R<(), I, F> {
    phy::write32_mask(io, addr, mask, v)
        .await
        .map_err(RfkError::Io)
}

async fn bb_r<I: RegIo, F: FirmwareFiles>(io: &mut I, addr: u32, mask: u32) -> R<u32, I, F> {
    phy::read32_mask(io, addr, mask).await.map_err(RfkError::Io)
}

async fn rf_w<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
    v: u32,
) -> R<(), I, F> {
    write_rf(io, path, addr, mask, v)
        .await
        .map_err(RfkError::Io)?
        .map_err(|RfBusy| RfkError::Rf)
}

#[allow(clippy::cast_sign_loss, reason = "two's complement register fields")]
const fn u(v: i32) -> u32 {
    v as u32
}

/// `_tssi_disable`.
async fn disable<I: RegIo, F: FirmwareFiles>(io: &mut I, st: &mut Tssi) -> R<(), I, F> {
    bb_w::<I, F>(io, R_P0_TSSI_AVG, B_P0_TSSI_EN, 0).await?;
    bb_w::<I, F>(io, R_P0_TSSI_TRK, B_P0_TSSI_RFC, 1).await?;
    bb_w::<I, F>(io, R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_CLR, 1).await?;
    bb_w::<I, F>(io, R_P1_TSSI_AVG, B_P1_TSSI_EN, 0).await?;
    bb_w::<I, F>(io, R_P1_TSSI_TRK, B_P1_TSSI_RFC, 1).await?;
    bb_w::<I, F>(io, R_P1_TSSI_MV_AVG, B_P1_TSSI_MV_CLR, 1).await?;
    st.mode = [false; 2];
    Ok(())
}

/// `_tssi_enable`.
async fn enable<I: RegIo, F: FirmwareFiles>(io: &mut I, st: &mut Tssi) -> R<(), I, F> {
    for p in 0..2u8 {
        let (tssic, bypass, mv, mv_m, mv_clr, avg, en, trk, rfc, oft, oft_en) = if p == 0 {
            (
                R_P0_TSSIC,
                B_P0_TSSIC_BYPASS,
                R_P0_TSSI_MV_AVG,
                B_P0_TSSI_MV_MIX,
                B_P0_TSSI_MV_CLR,
                R_P0_TSSI_AVG,
                B_P0_TSSI_EN,
                R_P0_TSSI_TRK,
                B_P0_TSSI_RFC,
                B_P0_TSSI_OFT,
                B_P0_TSSI_OFT_EN,
            )
        } else {
            (
                R_P1_TSSIC,
                B_P1_TSSIC_BYPASS,
                R_P1_TSSI_MV_AVG,
                B_P1_RFCTM_DEL,
                B_P1_TSSI_MV_CLR,
                R_P1_TSSI_AVG,
                B_P1_TSSI_EN,
                R_P1_TSSI_TRK,
                B_P1_TSSI_RFC,
                B_P1_TSSI_OFT,
                B_P1_TSSI_OFT_EN,
            )
        };
        bb_w::<I, F>(io, tssic, bypass, 0).await?;
        bb_w::<I, F>(io, mv, mv_m, 0x010).await?;
        bb_w::<I, F>(io, mv, mv_clr, 0).await?;
        bb_w::<I, F>(io, avg, en, 0).await?;
        bb_w::<I, F>(io, avg, en, 1).await?;
        rf_w::<I, F>(io, p, RR_TXGA_V1, RR_TXGA_V1_TRK_EN, 1).await?;
        bb_w::<I, F>(io, trk, rfc, 0x3).await?;
        bb_w::<I, F>(io, trk, oft, 0xC0).await?;
        bb_w::<I, F>(io, trk, oft_en, 0).await?;
        bb_w::<I, F>(io, trk, oft_en, 1).await?;
        st.mode[usize::from(p)] = true;
    }
    Ok(())
}

/// A 30-byte tracking delta: firmware element first, else the driver table.
async fn delta<F: FirmwareFiles>(
    files: &mut F,
    aid: u16,
    ty: u32,
    name: &'static str,
) -> Result<[i8; SWING], TablesError<F::Error>> {
    let mut b = [0u8; SWING];
    let from_elm = match Elements::open(files, aid).await? {
        Some(mut e) => e.txpwr_trk(ty, 0).await?,
        None => None,
    };
    let t = match from_elm {
        Some(t) => t,
        None => Tables::open(files).await?.find(name).await?,
    };
    t.read(files, 0, &mut b).await?;
    Ok(b.map(s8))
}

/// `_tssi_set_tmeter_tbl` (2 GHz).
async fn tmeter<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    aid: u16,
    path: u8,
    st: &Tssi,
) -> R<(), I, F> {
    let a = path == 0;
    let (tm, dis, trk, val, rfctm, rfc_val, base, rdy) = if a {
        (
            R_P0_TMETER,
            B_P0_TMETER_DIS,
            B_P0_TMETER_TRK,
            B_P0_TMETER,
            R_P0_RFCTM,
            B_P0_RFCTM_VAL,
            R_P0_TSSI_BASE,
            R_P0_RFCTM_RDY,
        )
    } else {
        (
            R_P1_TMETER,
            B_P1_TMETER_DIS,
            B_P1_TMETER_TRK,
            B_P1_TMETER,
            R_P1_RFCTM,
            B_P1_RFCTM_VAL,
            R_TSSI_THOF,
            R_P1_RFCTM_RDY,
        )
    };
    let thermal = st.thermal[usize::from(path)];
    bb_w::<I, F>(io, tm, dis, 0).await?;
    bb_w::<I, F>(io, tm, trk, 1).await?;
    if thermal == 0xFF {
        bb_w::<I, F>(io, tm, val, 32).await?;
        bb_w::<I, F>(io, rfctm, rfc_val, 32).await?;
        for i in (0..64).step_by(4) {
            phy::write32(io, base + i, 0).await.map_err(RfkError::Io)?;
        }
    } else {
        bb_w::<I, F>(io, tm, val, u32::from(thermal)).await?;
        bb_w::<I, F>(io, rfctm, rfc_val, u32::from(thermal)).await?;
        let (up, down) = if a {
            (
                delta(files, aid, TRK_2GA_P, "_txpwr_track_delta_swingidx_2ga_p").await?,
                delta(files, aid, TRK_2GA_N, "_txpwr_track_delta_swingidx_2ga_n").await?,
            )
        } else {
            (
                delta(files, aid, TRK_2GB_P, "_txpwr_track_delta_swingidx_2gb_p").await?,
                delta(files, aid, TRK_2GB_N, "_txpwr_track_delta_swingidx_2gb_n").await?,
            )
        };
        let ofst = thermal_offsets(&up, &down);
        for (i, w) in ofst.chunks(4).enumerate() {
            let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]].map(i8::cast_unsigned));
            #[allow(clippy::cast_possible_truncation, reason = "< 64")]
            phy::write32(io, base + 4 * i as u32, v)
                .await
                .map_err(RfkError::Io)?;
        }
    }
    bb_w::<I, F>(io, rfctm, rdy, 1).await?;
    bb_w::<I, F>(io, rfctm, rdy, 0).await
}

/// The 64 thermal offsets of `_tssi_set_tmeter_tbl`: entries 0–31 the
/// negated "down" deltas, 63 down to 32 the "up" deltas from index 1.
fn thermal_offsets(up: &[i8; SWING], down: &[i8; SWING]) -> [i8; 64] {
    let mut o = [0i8; 64];
    for (i, slot) in o.iter_mut().take(32).enumerate() {
        *slot = down[i.min(SWING - 1)].wrapping_neg();
    }
    for (i, j) in (1..).zip((32..64).rev()) {
        o[j] = up[usize::min(i, SWING - 1)];
    }
    o
}

/// `_tssi_set_efuse_to_de` (2 GHz: one trim group per half of the band).
async fn efuse_to_de<I: RegIo, F: FirmwareFiles>(io: &mut I, ch: u8, st: &Tssi) -> R<(), I, F> {
    let cck_group = match ch {
        1..=2 => 0,
        3..=5 => 1,
        6..=8 => 2,
        9..=11 => 3,
        12..=13 => 4,
        _ => 5,
    };
    let ofdm_group = match ch {
        1..=2 => 0,
        3..=5 => 1,
        6..=8 => 2,
        9..=11 => 3,
        _ => 4,
    };
    let trim_group = usize::from(ch > 8);
    for p in 0..2 {
        let trim = i32::from(st.trim[p][trim_group]);
        let v = u(i32::from(st.cck[p][cck_group]) + trim);
        bb_w::<I, F>(io, TSSI_DE_CCK_LONG[p], DE_MASK, v).await?;
        bb_w::<I, F>(io, TSSI_DE_CCK_SHORT[p], DE_MASK, v).await?;
        let v = u(i32::from(st.mcs[p][ofdm_group]) + trim);
        for regs in [
            TSSI_DE_MCS_20M,
            TSSI_DE_MCS_40M,
            TSSI_DE_MCS_80M,
            TSSI_DE_MCS_80M_80M,
            TSSI_DE_MCS_5M,
            TSSI_DE_MCS_10M,
        ] {
            bb_w::<I, F>(io, regs[p], DE_MASK, v).await?;
        }
    }
    Ok(())
}

/// TX path of `rtw8852bx_bb_cfg_tx_path` (`None`: `RF_PATH_ABCD`, only
/// the PMAC mode).
async fn cfg_tx_path<I: RegIo, F: FirmwareFiles>(io: &mut I, path: Option<u8>) -> R<(), I, F> {
    bb_w::<I, F>(io, R_MAC_SEL, B_MAC_SEL_MOD, 7).await?;
    if let Some(p) = path {
        bb_w::<I, F>(io, R_TXPATH_SEL, B_TXPATH_SEL_MSK, u32::from(p) + 1).await?;
        bb_w::<I, F>(io, R_TXNSS_MAP, B_TXNSS_MAP_MSK, 0).await?;
    }
    Ok(())
}

/// `_tssi_hw_tx`: PMAC HT20 MCS7 frames on `path` (`None` = keep paths).
async fn hw_tx<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    g: &EfuseGain,
    path: Option<u8>,
    pwr: i32,
    on: bool,
) -> R<(), I, F> {
    if on {
        for &(a, m, d) in &RTW8852BX_PMAC_HT20_MCS7_TBL {
            bb_w::<I, F>(io, a, m, d).await?;
        }
        cfg_tx_path::<I, F>(io, path).await?;
        let rx = match path {
            Some(0) => RxPath::A,
            Some(_) => RxPath::B,
            None => RxPath::Keep,
        };
        bb::ctrl_rx_path(io, g, Subband::Ch2G, rx)
            .await
            .map_err(RfkError::Io)?;
        // __rtw8852bx_bb_set_power
        bb_w::<I, F>(io, R_MAC_SEL, B_MAC_SEL_PWR_EN, 1).await?;
        bb_w::<I, F>(io, R_TXPWR, B_TXPWR_MSK, u(pwr)).await?;
        // rtw8852bx_bb_set_pmac_tx(enable)
        bb_w::<I, F>(io, R_PMAC_GNT, B_PMAC_GNT_TXEN, 1).await?;
        bb_w::<I, F>(io, R_PMAC_GNT, B_PMAC_GNT_RXEN, 1).await?;
        bb_w::<I, F>(io, R_PMAC_RX_CFG1, B_PMAC_OPT1_MSK, 0x3F).await?;
        bb_w::<I, F>(io, R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0).await?;
        bb_w::<I, F>(io, R_PD_CTRL, B_PD_HIT_DIS, 1).await?;
        phy::write32_set(io, R_RXCCA, B_RXCCA_DIS)
            .await
            .map_err(RfkError::Io)?;
        bb_w::<I, F>(io, R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1).await?;
        // rtw8852bx_start_pmac_tx(PKTS_TX)
        bb_w::<I, F>(io, R_PMAC_TX_PRD, B_PMAC_PTX_EN, 1).await?;
        bb_w::<I, F>(io, R_PMAC_TX_PRD, B_PMAC_TX_PRD_MSK, ALIM_PERIOD).await?;
        bb_w::<I, F>(io, R_PMAC_TX_CNT, B_PMAC_TX_CNT_MSK, ALIM_CNT).await?;
        bb_w::<I, F>(io, R_PMAC_TX_CTRL, B_PMAC_TXEN_DIS, 1).await?;
        bb_w::<I, F>(io, R_PMAC_TX_CTRL, B_PMAC_TXEN_DIS, 0).await
    } else {
        bb_w::<I, F>(io, R_PMAC_TX_PRD, B_PMAC_PTX_EN, 0).await?;
        bb_w::<I, F>(io, R_PD_CTRL, B_PD_HIT_DIS, 0).await?;
        io.write32_clr(R_RXCCA + phy::CR_BASE, B_RXCCA_DIS)
            .await
            .map_err(RfkError::Io)
    }
}

/// `_tssi_get_cw_report`: the TSSI code words at two powers.
async fn cw_report<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    g: &EfuseGain,
    path: u8,
) -> R<Option<[u32; 2]>, I, F> {
    let p = usize::from(path);
    let mut rpt = [0u32; 2];
    for (j, r) in rpt.iter_mut().enumerate() {
        bb_w::<I, F>(io, TSSI_TRIGGER[p], B_P0_TSSI_EN, 0).await?;
        bb_w::<I, F>(io, TSSI_TRIGGER[p], B_P0_TSSI_EN, 1).await?;
        let tx_path = if j == 0 { Some(path) } else { None };
        hw_tx::<I, F>(io, g, tx_path, ALIM_POWER[j], true).await?;
        let mut ready = false;
        for _ in 0..100 {
            if bb_r::<I, F>(io, TSSI_CW_RPT_ADDR[p], B_TSSI_CWRPT_RDY).await? != 0 {
                ready = true;
                break;
            }
            io.delay_us(30).await;
        }
        if !ready {
            hw_tx::<I, F>(io, g, Some(path), ALIM_POWER[j], false).await?;
            return Ok(None);
        }
        *r = bb_r::<I, F>(io, TSSI_CW_RPT_ADDR[p], B_TSSI_CWRPT).await?;
        hw_tx::<I, F>(io, g, Some(path), ALIM_POWER[j], false).await?;
    }
    Ok(Some(rpt))
}

/// `sign_extend32(v, 8)`.
#[allow(clippy::cast_possible_wrap, reason = "9-bit two's complement")]
const fn sign9(v: u32) -> i32 {
    ((v & 0x1FF) << 23) as i32 >> 23
}

/// The four alignment registers of a path.
const fn alim_regs(path: u8) -> [u32; 4] {
    let o = (path as u32) << 13;
    [
        R_P0_TSSI_ALIM1 + o,
        R_P0_TSSI_ALIM3 + o,
        R_P0_TSSI_ALIM2 + o,
        R_P0_TSSI_ALIM4 + o,
    ]
}

/// Default code word `k` of `path` (`_tssi_cw_default_addr` / `_mask`).
async fn cw_default<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8, k: usize) -> R<i32, I, F> {
    let a = CW_DEFAULT_ADDR[k] + (u32::from(path) << 13);
    bb_r::<I, F>(io, a, TSSI_CW_DEFAULT_MASK[k])
        .await
        .map(sign9)
}

/// `_tssi_alimentk` (2 GHz).
async fn alimentk<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    g: &EfuseGain,
    path: u8,
    ch: u8,
    st: &mut Tssi,
) -> R<(), I, F> {
    let p = usize::from(path);
    let ci = usize::from(ch - 1);
    if let Some(vals) = st.backup_by_ch[p][ci] {
        for (r, v) in alim_regs(path).into_iter().zip(vals) {
            phy::write32(io, r, v).await.map_err(RfkError::Io)?;
        }
        return Ok(());
    }
    // rtw8852bx_bb_backup_tssi
    let tx_path = bb_r::<I, F>(io, R_TXPATH_SEL, B_TXPATH_SEL_MSK).await?;
    let rx_path = bb_r::<I, F>(io, R_CHBW_MOD_V1, B_ANT_RX_SEG0).await?;
    let mut modes = [0u32; 4];
    for (m, r) in modes.iter_mut().zip([
        R_P0_RFMODE,
        R_P0_RFMODE_FTM_RX,
        R_P1_RFMODE,
        R_P1_RFMODE_FTM_RX,
    ]) {
        *m = bb_r::<I, F>(io, r, u32::MAX).await?;
    }
    let tx_pwr = bb_r::<I, F>(io, R_TXPWR, B_TXPWR_MSK).await?;
    let mut bak = [0u32; ALIM_BB_REGS.len()];
    for (b, &r) in bak.iter_mut().zip(&ALIM_BB_REGS) {
        *b = bb_r::<I, F>(io, r, u32::MAX).await?;
    }
    bb_w::<I, F>(io, R_P0_TSSI_AVG, B_P0_TSSI_AVG, 0x8).await?;
    bb_w::<I, F>(io, R_P1_TSSI_AVG, B_P1_TSSI_AVG, 0x8).await?;
    bb_w::<I, F>(io, R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_AVG, 0x2).await?;
    bb_w::<I, F>(io, R_P1_TSSI_MV_AVG, B_P1_TSSI_MV_AVG, 0x2).await?;
    if let Some(rpt) = cw_report::<I, F>(io, g, path).await? {
        let d1 = cw_default::<I, F>(io, path, 1).await?;
        #[allow(clippy::cast_possible_wrap, reason = "9-bit code words")]
        let off1 = rpt[0] as i32 - (ALIM_POWER[0] - ALIM_POWER[1]) * 2 - rpt[1] as i32 + d1;
        let diff = off1 - d1;
        let off2 = cw_default::<I, F>(io, path, 2).await? + diff;
        let off3 = cw_default::<I, F>(io, path, 3).await? + diff;
        let v = enc(u(off1), B_P1_TSSI_ALIM11)
            | enc(u(off2), B_P1_TSSI_ALIM12)
            | enc(u(off3), B_P1_TSSI_ALIM13);
        let (r1, m1, r2, m2) = if path == 0 {
            (
                R_P0_TSSI_ALIM1,
                B_P0_TSSI_ALIM1,
                R_P0_TSSI_ALIM2,
                B_P0_TSSI_ALIM2,
            )
        } else {
            (
                R_P1_TSSI_ALIM1,
                B_P1_TSSI_ALIM1,
                R_P1_TSSI_ALIM2,
                B_P1_TSSI_ALIM2,
            )
        };
        bb_w::<I, F>(io, r1, m1, v).await?;
        bb_w::<I, F>(io, r2, m2, v).await?;
        let mut vals = [0u32; 4];
        for (x, r) in vals.iter_mut().zip(alim_regs(path)) {
            *x = bb_r::<I, F>(io, r, u32::MAX).await?;
        }
        st.alignment_done[p] = true;
        st.alignment_value[p] = vals;
        st.backup_by_ch[p][ci] = Some(vals);
    }
    for (&r, &v) in ALIM_BB_REGS.iter().zip(&bak) {
        phy::write32(io, r, v).await.map_err(RfkError::Io)?;
    }
    // rtw8852bx_bb_restore_tssi
    bb_w::<I, F>(io, R_TXPATH_SEL, B_TXPATH_SEL_MSK, tx_path).await?;
    bb_w::<I, F>(
        io,
        R_TXNSS_MAP,
        B_TXNSS_MAP_MSK,
        if tx_path == 3 { 4 } else { 0 },
    )
    .await?;
    bb_w::<I, F>(io, R_CHBW_MOD_V1, B_ANT_RX_SEG0, rx_path).await?;
    bb_w::<I, F>(io, R_MAC_SEL, B_MAC_SEL_PWR_EN, 1).await?;
    for (m, r) in modes.into_iter().zip([
        R_P0_RFMODE,
        R_P0_RFMODE_FTM_RX,
        R_P1_RFMODE,
        R_P1_RFMODE_FTM_RX,
    ]) {
        phy::write32(io, r, m).await.map_err(RfkError::Io)?;
    }
    bb_w::<I, F>(io, R_TXPWR, B_TXPWR_MSK, tx_pwr).await?;
    // rtw8852bx_bb_tx_mode_switch(0)
    for (r, m) in [
        (R_PMAC_GNT, B_PMAC_GNT_TXEN),
        (R_PMAC_GNT, B_PMAC_GNT_RXEN),
        (R_PMAC_RX_CFG1, B_PMAC_OPT1_MSK),
        (R_PMAC_RXMOD, B_PMAC_RXMOD_MSK),
        (R_MAC_SEL, B_MAC_SEL_DPD_EN),
        (R_MAC_SEL, B_MAC_SEL_MOD),
        (R_MAC_SEL, B_MAC_SEL_PWR_EN),
    ] {
        bb_w::<I, F>(io, r, m, 0).await?;
    }
    Ok(())
}

/// `rtw8852b_tssi(phy 0, hwtx_en = true)` on a 2.4 GHz channel.
///
/// # Errors
/// [`TssiError`].
pub async fn tssi<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    reg: &mut RegMsg,
    aid: u16,
    ch: u8,
    g: &EfuseGain,
    st: &mut Tssi,
) -> R<(), I, F> {
    disable::<I, F>(io, st).await?;
    for path in 0..2u8 {
        let a = path == 0;
        // _tssi_rf_setting
        rf_w::<I, F>(io, path, RR_TXPOW, RR_TXPOW_TXG, 1).await?;
        // _tssi_set_sys
        rfk::apply::<I, F>(io, files, "rtw8852b_tssi_sys_defs").await?;
        let lists: [&'static str; 7] = if a {
            [
                "rtw8852b_tssi_sys_a_defs_2g",
                "rtw8852b_tssi_init_txpwr_defs_a",
                "rtw8852b_tssi_init_txpwr_he_tb_defs_a",
                "rtw8852b_tssi_dck_defs_a",
                "rtw8852b_tssi_dac_gain_defs_a",
                "rtw8852b_tssi_slope_a_defs_2g",
                "rtw8852b_tssi_align_a_2g_all_defs",
            ]
        } else {
            [
                "rtw8852b_tssi_sys_b_defs_2g",
                "rtw8852b_tssi_init_txpwr_defs_b",
                "rtw8852b_tssi_init_txpwr_he_tb_defs_b",
                "rtw8852b_tssi_dck_defs_b",
                "rtw8852b_tssi_dac_gain_defs_b",
                "rtw8852b_tssi_slope_b_defs_2g",
                "rtw8852b_tssi_align_b_2g_all_defs",
            ]
        };
        for name in &lists[..4] {
            rfk::apply::<I, F>(io, files, name).await?;
        }
        tmeter::<I, F>(io, files, aid, path, st).await?;
        for name in &lists[4..] {
            rfk::apply::<I, F>(io, files, name).await?;
        }
        let slope = if a {
            "rtw8852b_tssi_slope_defs_a"
        } else {
            "rtw8852b_tssi_slope_defs_b"
        };
        rfk::apply::<I, F>(io, files, slope).await?;
        // alignment with PMAC frames, scheduler TX off
        #[allow(clippy::cast_possible_truncation, reason = "16-bit field")]
        let all = B_AX_CTN_TXEN_ALL_MASK as u16;
        let tx_en = io.read16(R_AX_CTN_TXEN).await.map_err(RfkError::Io)?;
        reg.sch_tx_en(io, 0, all).await.map_err(RfkError::RegMsg)?;
        rfk::wait_rx_mode::<I, F>(io).await?;
        alimentk::<I, F>(io, g, path, ch, st).await?;
        reg.sch_tx_en(io, tx_en, all)
            .await
            .map_err(RfkError::RegMsg)?;
    }
    enable::<I, F>(io, st).await?;
    efuse_to_de::<I, F>(io, ch, st).await
}

/// `rtw8852b_tssi_scan` on a 2.4 GHz channel (band change, scanning): the
/// system lists and thermal table, the stored alignment (or the default
/// one), TSSI on, DE from the eFuse — no test frames.
///
/// # Errors
/// [`TssiError`].
pub async fn tssi_scan<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    aid: u16,
    ch: u8,
    st: &mut Tssi,
) -> R<(), I, F> {
    disable::<I, F>(io, st).await?;
    for path in 0..2u8 {
        let a = path == 0;
        rf_w::<I, F>(io, path, RR_TXPOW, RR_TXPOW_TXG, 1).await?;
        rfk::apply::<I, F>(io, files, "rtw8852b_tssi_sys_defs").await?;
        let sys = if a {
            "rtw8852b_tssi_sys_a_defs_2g"
        } else {
            "rtw8852b_tssi_sys_b_defs_2g"
        };
        rfk::apply::<I, F>(io, files, sys).await?;
        tmeter::<I, F>(io, files, aid, path, st).await?;
        let p = usize::from(path);
        if st.alignment_done[p] {
            // _tssi_alimentk_done
            for (r, v) in alim_regs(path).into_iter().zip(st.alignment_value[p]) {
                phy::write32(io, r, v).await.map_err(RfkError::Io)?;
            }
        } else {
            let all = if a {
                "rtw8852b_tssi_align_a_2g_all_defs"
            } else {
                "rtw8852b_tssi_align_b_2g_all_defs"
            };
            rfk::apply::<I, F>(io, files, all).await?;
        }
    }
    enable::<I, F>(io, st).await?;
    efuse_to_de::<I, F>(io, ch, st).await
}

/// End of a scan (`rtw8852b_tssi_default_txagc(enable = false)`): the
/// tracking offsets back to 0xC0 and re-armed, the stored alignment of
/// both paths written again (`_tssi_alimentk_done`). The start of a scan is
/// [`tssi`] when TSSI is off (`chip::scan_start`).
///
/// # Errors
/// I/O.
pub async fn scan_end<I: RegIo>(io: &mut I, st: &Tssi) -> Result<(), I::Error> {
    let mut ops = [crate::ops::Op::Delay(0); 14];
    ops[..6].copy_from_slice(&[
        crate::ops::Op::Bb(R_P0_TSSI_TRK, B_P0_TSSI_OFT, 0xC0),
        crate::ops::Op::Bb(R_P1_TSSI_TRK, B_P1_TSSI_OFT, 0xC0),
        crate::ops::Op::Bb(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 0),
        crate::ops::Op::Bb(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 1),
        crate::ops::Op::Bb(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 0),
        crate::ops::Op::Bb(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 1),
    ]);
    let mut n = 6;
    for path in 0..2u8 {
        let p = usize::from(path);
        if st.alignment_done[p] {
            for (r, v) in alim_regs(path).into_iter().zip(st.alignment_value[p]) {
                ops[n] = crate::ops::Op::Bb(r, u32::MAX, v);
                n += 1;
            }
        }
    }
    crate::bb::run_io(io, &ops[..n]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_offset_table() {
        let up: [i8; SWING] = core::array::from_fn(|i| i as i8);
        let down: [i8; SWING] = core::array::from_fn(|i| (i as i8) * 2);
        let o = thermal_offsets(&up, &down);
        assert_eq!(&o[..3], &[0, -2, -4]);
        assert_eq!(o[29], -58);
        assert_eq!(o[31], -58, "last down value repeated");
        assert_eq!(o[63], 1, "up from index 1");
        assert_eq!(o[35], 29);
        assert_eq!(o[32], 29, "last up value repeated");
        assert_eq!((sign9(0x1FF), sign9(0x0FF)), (-1, 255));
    }
}
