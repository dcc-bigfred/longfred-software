//! MAC initialisation of the 8852B over USB (rtw89 `mac.c`
//! `rtw89_mac_init` after the firmware download: `rtw8852bx_mac_enable_bb_rf`,
//! `sys_init_ax`, `trx_init_ax` — DMAC with the normal quotas and the full
//! HCI flow control, station scheduler, MPDU processor, security engine;
//! CMAC scheduler, address CAM, RX filters, CCA / NAV, spatial reuse, TMAC,
//! response protocol, RMAC, PTCL, CMAC DMA; error IMRs, release reports —
//! then `rtw89_usb_ops_mac_post_init` and `rtw89_fw_h2c_set_ofld_cfg`).
//!
//! The per-module interrupt masks (`enable_imr_ax`: WDRLS, WSEC, MPDU, …)
//! are not written: the host has no interrupt line over USB and only the
//! firmware's error recovery reads them [DO WERYFIKACJI na sprzęcie]. The
//! "io pack" of rtw89 (batched writes) is a PCIe/SDIO detail.

use crate::dmac::{self, DmacError, QTA_SCC, enc, replace};
use crate::fwdl::H2cOut;
use crate::h2c::{H2c, H2cError};
use crate::hci::{RegIo, Timeout};
use crate::ops::{self, Op, OpError};
use crate::power::{PowerError, read_xtal_si};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// MAC initialisation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacError<E, O> {
    Io(E),
    Power(PowerError<E>),
    Dmac(DmacError<E>),
    H2c(H2cError<O>),
    /// CMAC function not enabled (`rtw89_mac_check_mac_en_ax(CMAC)`).
    CmacOff,
    /// A ready / done bit did not come.
    Timeout(&'static str),
}

impl<E, O> From<E> for MacError<E, O> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

impl<E, O> From<DmacError<E>> for MacError<E, O> {
    fn from(e: DmacError<E>) -> Self {
        Self::Dmac(e)
    }
}

/// `TRXCFG_WAIT_CNT` (µs).
const TRXCFG_WAIT_CNT: u32 = 2000;
/// `RTW89_RPR_MODE_STF` (USB: release reports store-and-forward).
const RPR_MODE_STF: u32 = 1;
/// `rmac_init_ax` limits.
const RX_MAX_LEN_UNIT: u32 = 512;
const PLD_RLS_MAX_PG: u32 = 127;
const RX_SPEC_MAX_LEN: u32 = 11454 + RX_MAX_LEN_UNIT;
const TRXCFG_RMAC_CCA_TO: u32 = 32;
const TRXCFG_RMAC_DATA_TO: u32 = 15;
/// `rtw8852b_rrsr_cfgs`: reference rate 0, RSC 2.
const RRSR_REF_RATE: u32 = 0;
const RRSR_RSC: u32 = 2;
/// USB endpoints given `NUMP` (`rtw89_usb_ops_mac_post_init`: 5–12 but 8).
const USB_EPS: [u8; 7] = [5, 6, 7, 9, 10, 11, 12];

#[allow(clippy::cast_possible_truncation, reason = "8-bit register fields")]
const fn b8(v: u32) -> u8 {
    v as u8
}

#[allow(clippy::cast_possible_truncation, reason = "16-bit register fields")]
const fn b16(v: u32) -> u16 {
    v as u16
}

/// `rtw89_mac_check_mac_en_ax(0, CMAC)`.
async fn check_cmac_en<I: RegIo, O>(io: &mut I) -> Result<(), MacError<I::Error, O>> {
    let v = io.read32(R_AX_CMAC_FUNC_EN).await?;
    if v == 0xEAEA_EAEA || v == crate::hci::R32_DEAD || v & B_AX_CMAC_EN == 0 {
        return Err(MacError::CmacOff);
    }
    Ok(())
}

/// `__rtw8852bx_mac_enable_bb_rf` (8852B).
const ENABLE_BB_RF: &[Op] = &[
    Op::Set8(R_AX_SYS_FUNC_EN, b8(B_AX_FEN_BBRSTB | B_AX_FEN_BB_GLB_RSTN)),
    Op::M32(R_AX_SPS_DIG_ON_CTRL0, B_AX_REG_ZCDC_H_MASK, 1),
    Op::Set32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG),
    Op::Clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG),
    Op::Set32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG),
    Op::Si(b8(XTAL_SI_WL_RFC_S0), 0xC7, 0xFF),
    Op::Si(b8(XTAL_SI_WL_RFC_S1), 0xC7, 0xFF),
    Op::W8(R_AX_PHYREG_SET, b8(PHYREG_SET_XYN_CYCLE)),
];

fn op_power<E>(e: OpError<E>) -> PowerError<E> {
    match e {
        OpError::Io(e) => PowerError::Io(e),
        OpError::Busy => PowerError::Timeout("crystal SI"),
    }
}

/// `__rtw8852bx_mac_enable_bb_rf`.
///
/// # Errors
/// I/O, crystal SI timeout.
pub async fn enable_bb_rf<I: RegIo>(io: &mut I) -> Result<(), PowerError<I::Error>> {
    ops::run(io, ENABLE_BB_RF).await.map_err(op_power)
}

/// `__rtw8852bx_mac_disable_bb_rf`.
///
/// # Errors
/// I/O, crystal SI timeout.
pub async fn disable_bb_rf<I: RegIo>(io: &mut I) -> Result<(), PowerError<I::Error>> {
    ops::run(
        io,
        &[
            Op::Clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG),
            Op::Clr8(R_AX_SYS_FUNC_EN, b8(B_AX_FEN_BBRSTB | B_AX_FEN_BB_GLB_RSTN)),
        ],
    )
    .await
    .map_err(op_power)?;
    for (reg, en) in [
        (XTAL_SI_WL_RFC_S0, XTAL_SI_RF00S_EN),
        (XTAL_SI_WL_RFC_S1, XTAL_SI_RF10S_EN),
    ] {
        let v = read_xtal_si(io, b8(reg)).await?;
        ops::run(io, &[Op::Si(b8(reg), v & !b8(en), 0xFF)])
            .await
            .map_err(op_power)?;
    }
    Ok(())
}

/// `__rtw89_mac_update_rts_threshold` with no threshold set (time 88 µs,
/// length 4080 bytes, in the register units).
///
/// # Errors
/// I/O.
pub async fn rts_threshold<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    // MAC_AX_TIME_TH_DEF >> 5, MAC_AX_LEN_TH_DEF >> 4 (both ≤ 255)
    let old = u32::from(io.read16(R_AX_AGG_LEN_HT_0).await?);
    let v = replace(
        replace(old, B_AX_RTS_TXTIME_TH_MASK, 88 >> 5),
        B_AX_RTS_LEN_TH_MASK,
        4080 >> 4,
    );
    io.write16(R_AX_AGG_LEN_HT_0, b16(v)).await
}

/// `sys_init_ax`: `dmac_func_en_ax`, `cmac_func_en_ax(0)`, `chip_func_en_ax`.
const SYS_INIT: &[Op] = &[
    Op::W32(
        R_AX_DMAC_FUNC_EN,
        B_AX_MAC_FUNC_EN
            | B_AX_DMAC_FUNC_EN
            | B_AX_MAC_SEC_EN
            | B_AX_DISPATCHER_EN
            | B_AX_DLE_CPUIO_EN
            | B_AX_PKT_IN_EN
            | B_AX_DMAC_TBL_EN
            | B_AX_PKT_BUF_EN
            | B_AX_STA_SCH_EN
            | B_AX_TXPKT_CTRL_EN
            | B_AX_WD_RLS_EN
            | B_AX_MPDU_PROC_EN
            | B_AX_DMAC_CRPRT,
    ),
    Op::W32(
        R_AX_DMAC_CLK_EN,
        B_AX_MAC_SEC_CLK_EN
            | B_AX_DISPATCHER_CLK_EN
            | B_AX_DLE_CPUIO_CLK_EN
            | B_AX_PKT_IN_CLK_EN
            | B_AX_STA_SCH_CLK_EN
            | B_AX_TXPKT_CTRL_CLK_EN
            | B_AX_WD_RLS_CLK_EN
            | B_AX_BBRPT_CLK_EN,
    ),
    Op::Set32(
        R_AX_CK_EN,
        B_AX_CMAC_CKEN
            | B_AX_PHYINTF_CKEN
            | B_AX_CMAC_DMA_CKEN
            | B_AX_PTCLTOP_CKEN
            | B_AX_SCHEDULER_CKEN
            | B_AX_TMAC_CKEN
            | B_AX_RMAC_CKEN,
    ),
    Op::Set32(
        R_AX_CMAC_FUNC_EN,
        B_AX_CMAC_EN
            | B_AX_CMAC_TXEN
            | B_AX_CMAC_RXEN
            | B_AX_PHYINTF_EN
            | B_AX_CMAC_DMA_EN
            | B_AX_PTCLTOP_EN
            | B_AX_SCHEDULER_EN
            | B_AX_TMAC_EN
            | B_AX_RMAC_EN
            | B_AX_CMAC_CRPRT,
    ),
    Op::Set32(R_AX_SPS_DIG_ON_CTRL0, B_AX_OCP_L1_MASK),
];

/// `mpdu_proc_init_ax`, `sec_eng_init_ax` (after the scheduler).
const DMAC_TAIL: &[Op] = &[
    Op::Set32(R_AX_SS_CTRL, B_AX_SS_WARM_INIT_FLG),
    Op::Clr32(R_AX_SS_CTRL, B_AX_SS_NONEMPTY_SS2FINFO_EN),
    Op::W32(R_AX_ACTION_FWD0, TRXCFG_MPDU_PROC_ACT_FRWD),
    Op::W32(R_AX_TF_FWD, TRXCFG_MPDU_PROC_TF_FRWD),
    Op::Set32(R_AX_MPDU_PROC, B_AX_APPEND_FCS | B_AX_A_ICV_ERR),
    Op::W32(R_AX_CUT_AMSDU_CTRL, TRXCFG_MPDU_PROC_CUT_CTRL),
    Op::Rmw(
        R_AX_SEC_ENG_CTRL,
        B_AX_TX_PARTIAL_MODE,
        B_AX_CLK_EN_CGCMP
            | B_AX_CLK_EN_WAPI
            | B_AX_CLK_EN_WEP_TKIP
            | B_AX_SEC_TX_ENC
            | B_AX_SEC_RX_DEC
            | B_AX_MC_DEC
            | B_AX_BC_DEC,
    ),
    Op::Set32(R_AX_SEC_MPDU_PROC, B_AX_APPEND_ICV | B_AX_APPEND_MIC),
];

/// `dmac_init_ax` (the 8852B has no preload and no SS2F patch).
async fn dmac_init<I: RegIo, O>(io: &mut I) -> Result<(), MacError<I::Error, O>> {
    dmac::dle_init(io, &QTA_SCC).await?;
    dmac::hfc_init(io).await?;
    // sta_sch_init_ax
    dmac::check_mac_en(io).await?;
    io.write8_set(R_AX_SS_CTRL, b8(B_AX_SS_EN)).await?;
    io.poll32(R_AX_SS_CTRL, 1, TRXCFG_WAIT_CNT, |v| {
        v & B_AX_SS_INIT_DONE_1 != 0
    })
    .await?
    .map_err(|Timeout| MacError::Timeout("STA scheduler"))?;
    run::<I, O>(io, DMAC_TAIL).await
}

/// `cmac_init_ax(0)`, first half: scheduler, then (after the address CAM
/// reset) RX filters, CCA with `_patch_dis_resp_chk`, NAV, spatial reuse,
/// TMAC.
const CMAC_SCHED: &[Op] = &[
    Op::M32(
        R_AX_PREBKF_CFG_1,
        B_AX_SIFS_MACTXEN_T1_MASK,
        SIFS_MACTXEN_T1,
    ),
    Op::Set32(R_AX_SCH_EXT_CTRL, B_AX_PORT_RST_TSF_ADV),
    Op::Clr32(R_AX_CCA_CFG_0, B_AX_BTCCA_EN),
    Op::M32(R_AX_PREBKF_CFG_0, B_AX_PREBKF_TIME_MASK, SCH_PREBKF_24US),
];

const CMAC_A: &[Op] = &[
    // rx_fltr_init_ax
    Op::W32(R_AX_MGNT_FLTR, RX_FLTR_FRAME_TO_HOST),
    Op::W32(R_AX_CTRL_FLTR, RX_FLTR_FRAME_TO_HOST),
    Op::W32(R_AX_DATA_FLTR, RX_FLTR_FRAME_TO_HOST),
    Op::W32(R_AX_RX_FLTR_OPT, DEFAULT_AX_RX_FLTR),
    Op::W16(
        R_AX_PLCP_HDR_FLTR,
        b16(B_AX_CCK_CRC_CHK
            | B_AX_CCK_SIG_CHK
            | B_AX_LSIG_PARITY_CHK_EN
            | B_AX_SIGA_CRC_CHK
            | B_AX_VHT_SU_SIGB_CRC_CHK
            | B_AX_VHT_MU_SIGB_CRC_CHK
            | B_AX_HE_SIGB_CRC_CHK),
    ),
    // cca_ctrl_init_ax
    Op::Rmw(
        R_AX_CCA_CONTROL,
        B_AX_TB_CHK_TX_NAV
            | B_AX_TB_CHK_CCA_S80
            | B_AX_TB_CHK_CCA_S40
            | B_AX_TB_CHK_CCA_S20
            | B_AX_SIFS_CHK_CCA_S80
            | B_AX_SIFS_CHK_CCA_S40
            | B_AX_SIFS_CHK_CCA_S20
            | B_AX_CTN_CHK_TXNAV
            | B_AX_SIFS_CHK_EDCCA,
        B_AX_TB_CHK_BASIC_NAV
            | B_AX_TB_CHK_BTCCA
            | B_AX_TB_CHK_EDCCA
            | B_AX_TB_CHK_CCA_P20
            | B_AX_SIFS_CHK_BTCCA
            | B_AX_SIFS_CHK_CCA_P20
            | B_AX_CTN_CHK_INTRA_NAV
            | B_AX_CTN_CHK_BASIC_NAV
            | B_AX_CTN_CHK_BTCCA
            | B_AX_CTN_CHK_EDCCA
            | B_AX_CTN_CHK_CCA_S80
            | B_AX_CTN_CHK_CCA_S40
            | B_AX_CTN_CHK_CCA_S20
            | B_AX_CTN_CHK_CCA_P20,
    ),
    // _patch_dis_resp_chk (8852B: response checks of NAV / CCA off)
    Op::Clr32(
        R_AX_RSP_CHK_SIG,
        B_AX_RSP_CHK_TXNAV | B_AX_RSP_CHK_INTRA_NAV | B_AX_RSP_CHK_BASIC_NAV,
    ),
    Op::Clr32(
        R_AX_TRXPTCL_RESP_0,
        B_AX_RSP_CHK_SEC_CCA_80
            | B_AX_RSP_CHK_SEC_CCA_40
            | B_AX_RSP_CHK_SEC_CCA_20
            | B_AX_RSP_CHK_BTCCA
            | B_AX_RSP_CHK_EDCCA
            | B_AX_RSP_CHK_CCA,
    ),
    // nav_ctrl_init_ax
    Op::Set32(
        R_AX_WMAC_NAV_CTL,
        B_AX_WMAC_PLCP_UP_NAV_EN | B_AX_WMAC_TF_UP_NAV_EN | B_AX_WMAC_NAV_UPPER_EN,
    ),
    Op::M32(R_AX_WMAC_NAV_CTL, B_AX_WMAC_NAV_UPPER_MASK, NAV_25MS),
    // spatial_reuse_init_ax
    Op::Clr8(R_AX_RX_SR_CTRL, b8(B_AX_SR_EN)),
    Op::Set8(R_AX_BSSID_SRC_CTRL, b8(B_AX_PLCP_SRC_EN)),
    // tmac_init_ax
    Op::Clr32(R_AX_MAC_LOOPBACK, B_AX_MACLBK_EN),
    Op::M32(R_AX_TCR0, B_AX_TCR_UDF_THSD_MASK, TCR_UDF_THSD),
    Op::M32(
        R_AX_TXD_FIFO_CTRL,
        B_AX_TXDFIFO_HIGH_MCS_THRE_MASK,
        TXDFIFO_HIGH_MCS_THRE,
    ),
    Op::M32(
        R_AX_TXD_FIFO_CTRL,
        B_AX_TXDFIFO_LOW_MCS_THRE_MASK,
        TXDFIFO_LOW_MCS_THRE,
    ),
    // trxptcl_init_ax
    Op::M32(
        R_AX_TRXPTCL_RESP_0,
        B_AX_WMAC_SPEC_SIFS_CCK_MASK,
        WMAC_SPEC_SIFS_CCK,
    ),
    Op::M32(
        R_AX_TRXPTCL_RESP_0,
        B_AX_WMAC_SPEC_SIFS_OFDM_MASK,
        WMAC_SPEC_SIFS_OFDM_52B,
    ),
    Op::Set32(R_AX_RXTRIG_TEST_USER_2, B_AX_RXTRIG_FCSCHK_EN),
    Op::M32(
        R_AX_TRXPTCL_RRSR_CTL_0,
        B_AX_WMAC_RESP_REF_RATE_SEL,
        RRSR_REF_RATE,
    ),
    Op::M32(R_AX_TRXPTCL_RRSR_CTL_0, B_AX_WMAC_RESP_RSC_MASK, RRSR_RSC),
    // rmac_init_ax: rst_bacam
    Op::M32(
        R_AX_RESPBA_CAM_CTRL,
        B_AX_BACAM_RST_MASK,
        S_AX_BACAM_RST_ALL,
    ),
];

/// `rmac_init_ax` after the BA CAM reset, `cmac_com_init_ax`,
/// `ptcl_init_ax` (USB), `cmac_dma_init_ax`, `err_imr_ctrl_ax(true)`,
/// `set_host_rpr_ax` (USB).
const CMAC_B: &[Op] = &[
    Op::Set8(R_AX_RESPBA_CAM_CTRL, b8(B_AX_SSN_SEL)),
    Op::M32(
        R_AX_DLK_PROTECT_CTL,
        B_AX_RX_DLK_DATA_TIME_MASK,
        TRXCFG_RMAC_DATA_TO,
    ),
    Op::M32(
        R_AX_DLK_PROTECT_CTL,
        B_AX_RX_DLK_CCA_TIME_MASK,
        TRXCFG_RMAC_CCA_TO,
    ),
    Op::M8(R_AX_RCR, b8(B_AX_CH_EN_MASK), 1),
    Op::M32(R_AX_RX_FLTR_OPT, B_AX_RX_MPDU_MAX_LEN_MASK, RX_MAX_LEN),
    Op::Clr8(R_AX_PLCP_HDR_FLTR, b8(B_AX_VHT_SU_SIGB_CRC_CHK)),
    Op::Clr32(
        R_AX_TX_SUB_CARRIER_VALUE,
        B_AX_TXSC_20M_MASK | B_AX_TXSC_40M_MASK | B_AX_TXSC_80M_MASK,
    ),
    Op::M32(R_AX_PTCL_RRSR1, B_AX_RRSR_RATE_EN_MASK, RRSR_OFDM_CCK_EN),
    Op::Set8(
        R_AX_PTCL_COMMON_SETTING_0,
        b8(B_AX_CMAC_TX_MODE_0 | B_AX_CMAC_TX_MODE_1),
    ),
    Op::Clr8(
        R_AX_PTCL_COMMON_SETTING_0,
        b8(B_AX_PTCL_TRIGGER_SS_EN_0 | B_AX_PTCL_TRIGGER_SS_EN_1 | B_AX_PTCL_TRIGGER_SS_EN_UL),
    ),
    Op::M8(
        R_AX_PTCLRPT_FULL_HDL,
        b8(B_AX_SPE_RPT_PATH_MASK),
        b8(FWD_TO_WLCPU),
    ),
    Op::M32(R_AX_AGG_LEN_VHT_0, B_AX_AMPDU_MAX_LEN_VHT_MASK, 0x3FF80),
    Op::Clr8(R_AX_RXDMA_CTRL_0, b8(RX_FULL_MODE)),
    Op::W32(R_AX_DMAC_ERR_IMR, DMAC_ERR_IMR_EN),
    Op::W32(R_AX_CMAC_ERR_IMR, CMAC0_ERR_IMR_EN),
    Op::M32(R_AX_WDRLS_CFG, B_AX_WDRLS_MODE_MASK, RPR_MODE_STF),
    Op::Clr32(R_AX_RLSRPT0_CFG0, B_AX_RLSRPT0_FLTR_MAP_MASK),
    Op::M32(R_AX_RLSRPT0_CFG1, B_AX_RLSRPT0_AGGNUM_MASK, 30),
    Op::M32(R_AX_RLSRPT0_CFG1, B_AX_RLSRPT0_TO_MASK, 255),
];

/// RX MPDU limit of `rmac_init_ax`: min(`cma0_dma`, 127) pages × 128 bytes,
/// at most `RX_SPEC_MAX_LEN`, in 512-byte units.
const RX_MAX_LEN: u32 = {
    let q = if QTA_SCC.c0_rx_qta() < PLD_RLS_MAX_PG {
        QTA_SCC.c0_rx_qta()
    } else {
        PLD_RLS_MAX_PG
    };
    let len = q * QTA_SCC.ple_page();
    (if len < RX_SPEC_MAX_LEN {
        len
    } else {
        RX_SPEC_MAX_LEN
    }) / RX_MAX_LEN_UNIT
};

async fn run<I: RegIo, O>(io: &mut I, list: &[Op]) -> Result<(), MacError<I::Error, O>> {
    ops::run(io, list).await.map_err(|e| match e {
        OpError::Io(e) => MacError::Io(e),
        OpError::Busy => MacError::Timeout("serial interface"),
    })
}

/// `trx_init_ax` (SCC, no DBCC).
async fn trx_init<I: RegIo, O>(io: &mut I) -> Result<(), MacError<I::Error, O>> {
    dmac_init(io).await?;
    check_cmac_en(io).await?;
    run::<I, O>(io, CMAC_SCHED).await?;
    // addr_cam_init_ax
    let v = io.read32(R_AX_ADDR_CAM_CTRL).await?;
    io.write32(
        R_AX_ADDR_CAM_CTRL,
        v | enc(0x7F, B_AX_ADDR_CAM_RANGE_MASK) | B_AX_ADDR_CAM_CLR | B_AX_ADDR_CAM_EN,
    )
    .await?;
    io.poll32(R_AX_ADDR_CAM_CTRL, 1, TRXCFG_WAIT_CNT, |v| {
        v & B_AX_ADDR_CAM_CLR == 0
    })
    .await?
    .map_err(|Timeout| MacError::Timeout("address CAM reset"))?;
    run::<I, O>(io, CMAC_A).await?;
    // rst_bacam: a failure only warns in rtw89
    let _ = io
        .poll32(R_AX_RESPBA_CAM_CTRL, 1, 1000, |v| {
            v & B_AX_BACAM_RST_MASK == 0
        })
        .await?;
    run::<I, O>(io, CMAC_B).await
}

/// `rtw89_usb_ops_mac_post_init` for a USB 2 high-speed link, with the RX
/// aggregation of `rtw89_usb_rx_agg_cfg_v1` (32 µs, any count) limited to
/// `rx_buf_4k` × 4 KiB — rtw89 uses 5 (20 KiB); the board passes what its
/// bulk-IN buffer holds.
///
/// # Errors
/// I/O.
pub async fn usb_post_init<I: RegIo>(io: &mut I, rx_buf_4k: u8) -> Result<(), I::Error> {
    io.write32_clr(R_AX_USB3_MAC_NPI_CONFIG_INTF_0, B_AX_SSPHY_LFPS_FILTER)
        .await?;
    io.write8(R_AX_RXDMA_SETTING, b8(USB2_BULKSIZE)).await?;
    for ep in USB_EPS {
        let old = io.read8(R_AX_USB_ENDPOINT_0).await?;
        let m = b8(B_AX_EP_IDX);
        io.write8(R_AX_USB_ENDPOINT_0, (old & !m) | (ep & m))
            .await?;
        io.write8(R_AX_USB_ENDPOINT_2 + 1, b8(NUMP)).await?;
    }
    let agg = B_AX_RXAGG_0_EN
        | enc(0, B_AX_RXAGG_0_NUM_TH)
        | enc(32, B_AX_RXAGG_0_TIME_32US_TH)
        | enc(u32::from(rx_buf_4k), B_AX_RXAGG_0_BUF_SZ_4K);
    io.write32(R_AX_RXAGG_0, agg).await
}

/// `rtw89_mac_init` after `rtw89_mac_partial_init` (DMAC pre-init and
/// firmware download done by the caller): BB/RF enable, system and TRX
/// init, USB post-init, offload configuration.
///
/// # Errors
/// [`MacError`].
pub async fn init_after_fwdl<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    rx_buf_4k: u8,
) -> Result<(), MacError<I::Error, O::Error>> {
    enable_bb_rf(io).await.map_err(MacError::Power)?;
    run::<I, O::Error>(io, SYS_INIT).await?;
    trx_init(io).await?;
    usb_post_init(io, rx_buf_4k).await?;
    h2c.set_ofld_cfg(out).await.map_err(MacError::H2c)?;
    Ok(())
}
