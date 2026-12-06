//! DMAC set-up before the firmware download (rtw89 `mac.c`
//! `rtw89_mac_partial_init` up to `rtw89_fw_download`): HCI DMA on,
//! `rtw89_mac_dmac_pre_init` (HCI / DMAC functions, DLE in the firmware
//! download quota mode, HCI flow control for the H2C channel only), then
//! `rtw89_usb_ops_mac_pre_init`. The AX MAC has no `fwdl_preconfig`.
//!
//! DLE tables of the 8852B (`rtw8852b_dle_mem_usb3`, used for USB 2 too;
//! values printed by a C probe from `rtw89_mac_size`): `RTW89_QTA_DLFW` =
//! `wde_size9` (64-byte pages, 0 linked, 1024 unlinked), `ple_size8`
//! (128-byte pages, 64 linked, 960 unlinked), `wde_qt4` (all 0), `ple_qt13`
//! (C2H 16, H2C 48); the WCPU minimum comes from the SCC table (`wde_qt30`:
//! 2). Flow control: `rtw8852b_hfc_preccfg_usb` (H2C pre-cost 32, full
//! condition 1).
//!
//! The normal quota mode (`RTW89_QTA_SCC`: `wde_size30`, `ple_size31`,
//! `wde_qt30`, `ple_qt27` / `ple_qt28`, copied from `rtw89_mac_size` in
//! `mac.c`) and the full flow control (`rtw8852b_hfc_*_usb`) are used by
//! [`crate::mac_init`].

use crate::hci::{RegIo, Timeout, shift_of};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// DMAC failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmacError<E> {
    Io(E),
    /// MAC / DMAC function not enabled (`rtw89_mac_check_mac_en`).
    MacOff,
    /// WDE / PLE did not report ready.
    DleNotReady(&'static str),
    /// HCI flow control pages do not add up (`hfc_pub_info_chk`).
    Hfc,
}

impl<E> From<E> for DmacError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// `struct rtw89_dle_size`.
#[derive(Clone, Copy)]
struct DleSize {
    page: u32,
    linked: u32,
    unlinked: u32,
}

/// `struct rtw89_dle_mem` of one quota mode (`rtw8852b_dle_mem_usb3`, used
/// for USB 2 too; values from `rtw89_mac_size`).
pub struct DleMem {
    wde: DleSize,
    ple: DleSize,
    /// hif, wcpu, `pkt_in`, `cpu_io`.
    wde_min: [u32; 4],
    wde_max: [u32; 4],
    /// `cma0_tx`, `cma1_tx`, c2h, h2c, wcpu, `mpdu_proc`, `cma0_dma`,
    /// `cma1_dma`, `bb_rpt`, `wd_rel`, `cpu_io`.
    ple_min: [u32; 11],
    ple_max: [u32; 11],
}

impl DleMem {
    /// `dle_info.c0_rx_qta` (`ple_min_qt->cma0_dma`).
    #[must_use]
    pub const fn c0_rx_qta(&self) -> u32 {
        self.ple_min[6]
    }

    /// `dle_info.ple_pg_size`.
    #[must_use]
    pub const fn ple_page(&self) -> u32 {
        self.ple.page
    }
}

/// `RTW89_QTA_DLFW`: `wde_size9`, `ple_size8`, `wde_qt4`, `ple_qt13`; the WCPU
/// minimum comes from the SCC table (`ext_wde_min_qt_wcpu`).
pub const QTA_DLFW: DleMem = DleMem {
    wde: DleSize {
        page: 64,
        linked: 0,
        unlinked: 1024,
    },
    ple: DleSize {
        page: 128,
        linked: 64,
        unlinked: 960,
    },
    wde_min: [0, QTA_SCC.wde_min[1], 0, 0],
    wde_max: [0, 0, 0, 0],
    ple_min: [0, 0, 16, 48, 0, 0, 0, 0, 0, 0, 0],
    ple_max: [0, 0, 16, 48, 0, 0, 0, 0, 0, 0, 0],
};

/// `RTW89_QTA_SCC` (normal operation): `wde_size30` {64, 220, 36},
/// `ple_size31` {128, 1392, 16}, `wde_qt30` {210, 2, 0, 8} (min = max),
/// `ple_qt27` / `ple_qt28` (min / max).
pub const QTA_SCC: DleMem = DleMem {
    wde: DleSize {
        page: 64,
        linked: 220,
        unlinked: 36,
    },
    ple: DleSize {
        page: 128,
        linked: 1392,
        unlinked: 16,
    },
    wde_min: [210, 2, 0, 8],
    wde_max: [210, 2, 0, 8],
    ple_min: [1040, 0, 16, 48, 13, 13, 178, 0, 32, 14, 8],
    ple_max: [1040, 0, 32, 48, 43, 13, 208, 0, 62, 14, 24],
};

const WDE_QT_REGS: [u32; 4] = [
    R_AX_WDE_QTA0_CFG,
    R_AX_WDE_QTA1_CFG,
    R_AX_WDE_QTA3_CFG,
    R_AX_WDE_QTA4_CFG,
];
const PLE_QT_REGS: [u32; 11] = [
    R_AX_PLE_QTA0_CFG,
    R_AX_PLE_QTA1_CFG,
    R_AX_PLE_QTA2_CFG,
    R_AX_PLE_QTA3_CFG,
    R_AX_PLE_QTA4_CFG,
    R_AX_PLE_QTA5_CFG,
    R_AX_PLE_QTA6_CFG,
    R_AX_PLE_QTA7_CFG,
    R_AX_PLE_QTA8_CFG,
    R_AX_PLE_QTA9_CFG,
    R_AX_PLE_QTA10_CFG,
];

/// `rtw8852b_hfc_preccfg_usb`.
struct HfcPrec {
    ch011: u32,
    h2c: u32,
    wp_ch07: u32,
    wp_ch811: u32,
    /// Full conditions: CH 0–11, H2C, WP CH 0–7, WP CH 8–11.
    full_cond: [u32; 4],
}

const HFC_PREC: HfcPrec = HfcPrec {
    ch011: 9,
    h2c: 32,
    wp_ch07: 64,
    wp_ch811: 24,
    full_cond: [1, 1, 1, 1],
};
/// `rtw8852b_hfc_chcfg_usb`: (min, max) of ACH0–3, B0MGQ, B0HIQ (group 0);
/// the other channels are in `dma_ch_mask`.
const HFC_CH: [(u32, (u32, u32)); 6] = [
    (0, (18, 210)),
    (1, (18, 210)),
    (2, (18, 210)),
    (3, (18, 210)),
    (8, (18, 210)),
    (9, (18, 210)),
];
/// `rtw8852b_hfc_pubcfg_usb`: group 0, group 1, public max, WP threshold.
const HFC_PUB: [u32; 4] = [210, 0, 210, 0];
/// `RTW89_HCIFC_STF`.
const HCIFC_STF: u32 = 1;

/// `u32_replace_bits`.
pub(crate) const fn replace(v: u32, mask: u32, field: u32) -> u32 {
    (v & !mask) | ((field << shift_of(mask)) & mask)
}

/// `u32_encode_bits`.
pub(crate) const fn enc(field: u32, mask: u32) -> u32 {
    replace(0, mask, field)
}

/// `rtw89_mac_check_mac_en_ax(DMAC)`.
pub(crate) async fn check_mac_en<I: RegIo>(io: &mut I) -> Result<(), DmacError<I::Error>> {
    let v = io.read32(R_AX_DMAC_FUNC_EN).await?;
    let need = B_AX_MAC_FUNC_EN | B_AX_DMAC_FUNC_EN;
    if v == 0xEAEA_EAEA || v == crate::hci::R32_DEAD || v & need != need {
        return Err(DmacError::MacOff);
    }
    Ok(())
}

/// `rtw89_mac_dle_init(mode)`.
///
/// # Errors
/// [`DmacError`].
pub async fn dle_init<I: RegIo>(io: &mut I, cfg: &DleMem) -> Result<(), DmacError<I::Error>> {
    check_mac_en(io).await?;
    io.write32_clr(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN)
        .await?;
    io.write32_set(R_AX_DMAC_CLK_EN, B_AX_DLE_WDE_CLK_EN | B_AX_DLE_PLE_CLK_EN)
        .await?;
    // dle_mix_cfg_ax (both tables: 64-byte WDE, 128-byte PLE pages)
    debug_assert!(cfg.wde.page == 64 && cfg.ple.page == 128);
    let mut v = io.read32(R_AX_WDE_PKTBUF_CFG).await?;
    v = replace(v, B_AX_WDE_PAGE_SEL_MASK, S_AX_WDE_PAGE_SEL_64);
    v = replace(v, B_AX_WDE_START_BOUND_MASK, 0);
    v = replace(v, B_AX_WDE_FREE_PAGE_NUM_MASK, cfg.wde.linked);
    io.write32(R_AX_WDE_PKTBUF_CFG, v).await?;
    let bound = (cfg.wde.linked + cfg.wde.unlinked) * cfg.wde.page / DLE_BOUND_UNIT;
    let mut v = io.read32(R_AX_PLE_PKTBUF_CFG).await?;
    v = replace(v, B_AX_PLE_PAGE_SEL_MASK, S_AX_PLE_PAGE_SEL_128);
    v = replace(v, B_AX_PLE_START_BOUND_MASK, bound);
    v = replace(v, B_AX_PLE_FREE_PAGE_NUM_MASK, cfg.ple.linked);
    io.write32(R_AX_PLE_PKTBUF_CFG, v).await?;
    let _ = cfg.ple.unlinked;
    // dle_quota_cfg: wde_quota_cfg_ax, ple_quota_cfg_ax
    for ((reg, min), max) in WDE_QT_REGS.iter().zip(cfg.wde_min).zip(cfg.wde_max) {
        let q = enc(min, B_AX_WDE_MIN_SIZE_MASK) | enc(max, B_AX_WDE_MAX_SIZE_MASK);
        io.write32(*reg, q).await?;
    }
    for ((reg, min), max) in PLE_QT_REGS.iter().zip(cfg.ple_min).zip(cfg.ple_max) {
        let q = enc(min, B_AX_PLE_MIN_SIZE_MASK) | enc(max, B_AX_PLE_MAX_SIZE_MASK);
        io.write32(*reg, q).await?;
    }
    io.write32_set(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN)
        .await?;
    // chk_dle_rdy_ax
    for (reg, mask, what) in [
        (R_AX_WDE_INI_STATUS, WDE_MGN_INI_RDY, "WDE"),
        (R_AX_PLE_INI_STATUS, PLE_MGN_INI_RDY, "PLE"),
    ] {
        io.poll32(reg, 1, 2000, |v| v & mask == mask)
            .await?
            .map_err(|Timeout| DmacError::DleNotReady(what))?;
    }
    Ok(())
}

/// `hfc_func_en_ax`.
async fn hfc_func_en<I: RegIo>(io: &mut I, en: bool, h2c_en: bool) -> Result<(), I::Error> {
    let mut v = io.read32(R_AX_HCI_FC_CTRL).await?;
    v = if en {
        v | B_AX_HCI_FC_EN
    } else {
        v & !B_AX_HCI_FC_EN
    };
    v = if h2c_en {
        v | B_AX_HCI_FC_CH12_EN
    } else {
        v & !B_AX_HCI_FC_CH12_EN
    };
    io.write32(R_AX_HCI_FC_CTRL, v).await
}

/// `rtw89_mac_hfc_init(reset, en = false, h2c_en = true)`.
async fn hfc_init_h2c<I: RegIo>(io: &mut I) -> Result<(), DmacError<I::Error>> {
    check_mac_en(io).await?;
    hfc_func_en(io, false, false).await?;
    // hfc_h2c_cfg_ax
    io.write32(
        R_AX_CH_PAGE_CTRL,
        enc(HFC_PREC.h2c, B_AX_PREC_PAGE_CH12_MASK),
    )
    .await?;
    io.write32_mask(
        R_AX_HCI_FC_CTRL,
        B_AX_HCI_FC_CH12_FULL_COND_MASK,
        HFC_PREC.full_cond[1],
    )
    .await?;
    hfc_func_en(io, false, true).await?;
    Ok(())
}

/// `rtw89_mac_hfc_init(reset, en = true, h2c_en = true)` for the SCC mode:
/// channel and public page limits, mixed settings, then the page counts
/// are checked (`hfc_upd_mix_info`).
///
/// # Errors
/// [`DmacError`]; [`DmacError::Hfc`] when the used and free pages do not
/// add up to the public maximum.
pub async fn hfc_init<I: RegIo>(io: &mut I) -> Result<(), DmacError<I::Error>> {
    check_mac_en(io).await?;
    hfc_func_en(io, false, false).await?;
    for (ch, (min, max)) in HFC_CH {
        // hfc_ch_cfg_chk
        debug_assert!(min >= HFC_PREC.ch011 && max <= HFC_PUB[2]);
        let v = enc(min, B_AX_MIN_PG_MASK) | enc(max, B_AX_MAX_PG_MASK);
        io.write32(R_AX_ACH0_PAGE_CTRL + ch * 4, v).await?;
    }
    // hfc_pub_ctrl
    debug_assert_eq!(HFC_PUB[0] + HFC_PUB[1], HFC_PUB[2]);
    io.write32(
        R_AX_PUB_PAGE_CTRL1,
        enc(HFC_PUB[0], B_AX_PUBPG_G0_MASK) | enc(HFC_PUB[1], B_AX_PUBPG_G1_MASK),
    )
    .await?;
    io.write32(R_AX_WP_PAGE_CTRL2, enc(HFC_PUB[3], B_AX_WP_THRD_MASK))
        .await?;
    // hfc_mix_cfg_ax
    io.write32(
        R_AX_CH_PAGE_CTRL,
        enc(HFC_PREC.ch011, B_AX_PREC_PAGE_CH011_MASK)
            | enc(HFC_PREC.h2c, B_AX_PREC_PAGE_CH12_MASK),
    )
    .await?;
    io.write32(R_AX_PUB_PAGE_CTRL2, enc(HFC_PUB[2], B_AX_PUBPG_ALL_MASK))
        .await?;
    io.write32(
        R_AX_WP_PAGE_CTRL1,
        enc(HFC_PREC.wp_ch07, B_AX_PREC_PAGE_WP_CH07_MASK)
            | enc(HFC_PREC.wp_ch811, B_AX_PREC_PAGE_WP_CH811_MASK),
    )
    .await?;
    let mut v = io.read32(R_AX_HCI_FC_CTRL).await?;
    v = replace(v, B_AX_HCI_FC_MODE_MASK, HCIFC_STF);
    for (mask, c) in [
        B_AX_HCI_FC_WD_FULL_COND_MASK,
        B_AX_HCI_FC_CH12_FULL_COND_MASK,
        B_AX_HCI_FC_WP_CH07_FULL_COND_MASK,
        B_AX_HCI_FC_WP_CH811_FULL_COND_MASK,
    ]
    .into_iter()
    .zip(HFC_PREC.full_cond)
    {
        v = replace(v, mask, c);
    }
    io.write32(R_AX_HCI_FC_CTRL, v).await?;
    hfc_func_en(io, true, true).await?;
    io.delay_us(10).await;
    // hfc_upd_mix_info → hfc_pub_info_chk
    let info1 = io.read32(R_AX_PUB_PAGE_INFO1).await?;
    let used = ((info1 & B_AX_G0_USE_PG_MASK) >> shift_of(B_AX_G0_USE_PG_MASK))
        + ((info1 & B_AX_G1_USE_PG_MASK) >> shift_of(B_AX_G1_USE_PG_MASK));
    let aval = io
        .read32_mask(R_AX_PUB_PAGE_INFO2, B_AX_PUB_AVAL_PG_MASK)
        .await?;
    if used + aval != HFC_PUB[2] {
        return Err(DmacError::Hfc);
    }
    Ok(())
}

/// Everything `rtw89_mac_partial_init` does before `rtw89_fw_download`
/// (USB, no BB pre-init).
///
/// # Errors
/// [`DmacError`].
pub async fn pre_init_for_fwdl<I: RegIo>(io: &mut I) -> Result<(), DmacError<I::Error>> {
    // rtw89_mac_ctrl_hci_dma_trx(true)
    io.write32_set(R_AX_HCI_FUNC_EN, B_AX_HCI_TXDMA_EN | B_AX_HCI_RXDMA_EN)
        .await?;
    // rtw89_mac_hci_func_en_ax, rtw89_mac_dmac_func_pre_en_ax
    io.write32(
        R_AX_DMAC_FUNC_EN,
        B_AX_MAC_FUNC_EN | B_AX_DMAC_FUNC_EN | B_AX_DISPATCHER_EN | B_AX_PKT_BUF_EN,
    )
    .await?;
    io.write32(R_AX_DMAC_CLK_EN, B_AX_DISPATCHER_CLK_EN).await?;
    dle_init(io, &QTA_DLFW).await?;
    hfc_init_h2c(io).await?;
    // rtw89_usb_ops_mac_pre_init
    io.write32_set(R_AX_USB_HOST_REQUEST_2, B_AX_R_USBIO_MODE)
        .await?;
    io.write32_clr(R_AX_USB_WLAN0_1, B_AX_USBRX_RST | B_AX_USBTX_RST)
        .await?;
    let mut v = io.read32(R_AX_HCI_FUNC_EN).await?;
    v &= !(B_AX_HCI_RXDMA_EN | B_AX_HCI_TXDMA_EN);
    io.write32(R_AX_HCI_FUNC_EN, v).await?;
    v |= B_AX_HCI_RXDMA_EN | B_AX_HCI_TXDMA_EN;
    io.write32(R_AX_HCI_FUNC_EN, v).await?;
    Ok(())
}
