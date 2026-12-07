//! MAC part of `rtw88xxa_power_on` for the 8821A over USB 2.0 (rtw88
//! `rtw88xxa.c`, `mac.c` `rtw_set_trx_fifo_info`; values from the C
//! compiler). Order as in the driver:
//!
//! hardware reset (when the 8051 was running) → power-on flow → FIFO and
//! LLT → firmware → MAC table → queue pages, boundaries, priorities → WMAC /
//! EDCA / aggregation / beacon / DMA settings → MAC TX/RX on. BB/RF tables,
//! band switch and PHY init follow (WR2).

use longfred_80211::files::FirmwareFiles;

use crate::fw::{self, FwError, FwInfo};
use crate::hci::RegIo;
use crate::lz::table;
use crate::phy_table::{self, PhyCond};
use crate::power::{self, PowerError};
#[allow(clippy::wildcard_imports)] // the register map
use crate::regs::*;

/// TX FIFO 64 KiB, RX FIFO 16 128 B, pages of 256 B; the 8051 keeps only
/// the 8 driver-reserved pages (`rsvd_drv_pg_num`).
pub const TXFF_SIZE: u32 = 65_536;
pub const RXFF_SIZE: u16 = 16_128;
pub const PAGE_SIZE: u32 = 256;
pub const RSVD_DRV_PG_NUM: u16 = 8;
/// `txff_size / page_size`.
pub const TXFF_PG_NUM: u16 = 256;
const _: () = assert!(TXFF_PG_NUM as u32 * PAGE_SIZE == TXFF_SIZE);
/// `REPORT_BUF`, `PHY_STATUS_SIZE`.
const REPORT_BUF: u16 = 128;
const PHY_STATUS_SIZE: u8 = 4;
/// `usb_tx_agg_desc_num` of the 8821A.
const USB_TX_AGG_DESC_NUM: u32 = 6;
const USB_TX_AGG_DESC_NUM_8: u8 = 6;
const LAST_LLT_ENTRY: u32 = 255;

/// `rtw_fifo_conf` subset for the 8051 chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FifoConf {
    pub txff_pg_num: u16,
    pub rsvd_pg_num: u16,
    pub acq_pg_num: u16,
    pub rsvd_boundary: u16,
}

/// `rtw_set_trx_fifo_info` (8051 branch).
#[must_use]
pub const fn fifo_conf() -> FifoConf {
    let txff = TXFF_PG_NUM;
    FifoConf {
        txff_pg_num: txff,
        rsvd_pg_num: RSVD_DRV_PG_NUM,
        acq_pg_num: txff - RSVD_DRV_PG_NUM,
        rsvd_boundary: txff - RSVD_DRV_PG_NUM,
    }
}

/// `page_table_8821a` per number of bulk-OUT endpoints (2, 3, 4):
/// (hq, nq, lq, exq, gapq).
const fn page_table(bulkout: u8) -> Option<[u16; 5]> {
    match bulkout {
        2 => Some([8, 0, 0, 0, 1]),
        3 => Some([8, 0, 8, 0, 1]),
        4 => Some([8, 0, 8, 4, 1]),
        _ => None,
    }
}

/// `rqpn_table_8821a` (vo, vi, be, bk, mg, hi) per bulk-OUT count;
/// `RTW_DMA_MAPPING_*`: EXTRA 0, LOW 1, NORMAL 2, HIGH 3.
pub(crate) const fn rqpn(bulkout: u8) -> Option<[u16; 6]> {
    match bulkout {
        2 => Some([3, 3, 2, 2, 3, 3]),
        3 => Some([3, 2, 1, 1, 3, 3]),
        4 => Some([2, 2, 1, 1, 0, 3]),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InitError<E, F> {
    Io(E),
    Power(PowerError<E>),
    Firmware(FwError<E, F>),
    /// LLT entry not acknowledged.
    Llt(u32),
    /// Unsupported number of bulk-OUT endpoints (2–4).
    Endpoints(u8),
}

/// Result of the MAC bring-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacUp {
    pub cut: u8,
    pub firmware: FwInfo,
    /// Bluetooth function present (RTL8821AU; 0 on RTL8811AU).
    pub btcoex: bool,
}

/// `rtw88xxa_reset_8051` + the first part of `rtw88xxau_hw_reset` (MCU
/// wrapper reset, firmware download off, BB clock gate, BB / RF / TRX reset,
/// MAC auto-FSM off). `val8 & !BIT(2)` then `val8 | BIT(2)` of
/// `REG_SYS_FUNC_EN + 1` is a clear followed by a set of that bit.
const HW_RESET_A: &[RegOp] = &[
    RegOp::Clr8(REG_RSV_CTRL, 1 << 1),
    RegOp::Clr8(REG_RSV_CTRL + 1, 1 << 0),
    RegOp::Clr8(REG_SYS_FUNC_EN + 1, 1 << 2),
    RegOp::Clr8(REG_RSV_CTRL, 1 << 1),
    RegOp::Set8(REG_RSV_CTRL + 1, 1 << 0),
    RegOp::Set8(REG_SYS_FUNC_EN + 1, 1 << 2),
    RegOp::W8(REG_MCUFW_CTRL, 0),
    RegOp::Set32(REG_FPGA0_XCD_RF_PARA, 1 << 6),
    RegOp::Clr8(REG_SYS_FUNC_EN, 0x03),
    RegOp::W8(REG_RF_CTRL, 0),
    RegOp::W16(REG_CR, 0),
    RegOp::Set8(REG_APS_FSMCO + 1, APS_FSMCO_MAC_OFF_8),
];

/// End of `rtw88xxau_hw_reset`: BB / RF function toggled.
const HW_RESET_B: &[RegOp] = &[
    RegOp::Clr8(REG_SYS_FUNC_EN + 1, (1 << 4) | (1 << 7)),
    RegOp::Set8(REG_SYS_FUNC_EN + 1, (1 << 4) | (1 << 7)),
];

/// `rtw88xxau_hw_reset`: only when a previous session left the 8051 running.
async fn hw_reset<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    if io.read8(REG_MCUFW_CTRL).await? & BIT_RAM_DL_SEL_8 == 0 {
        return Ok(());
    }
    run_ops(io, HW_RESET_A).await?;
    let mut v = 0;
    for _ in 0..5000 {
        v = io.read8(REG_APS_FSMCO + 1).await?;
        if v & APS_FSMCO_MAC_OFF_8 == 0 {
            break;
        }
        io.delay_us(1).await;
    }
    run_ops(
        io,
        &[RegOp::W8(REG_APS_FSMCO + 1, v | APS_FSMCO_MAC_ENABLE_8)],
    )
    .await?;
    run_ops(io, HW_RESET_B).await
}

async fn llt_write<I: RegIo, F>(
    io: &mut I,
    addr: u32,
    data: u32,
) -> Result<(), InitError<I::Error, F>> {
    io.write32(REG_LLT_INIT, BIT_LLT_WRITE_ACCESS | (addr << 8) | data)
        .await
        .map_err(InitError::Io)?;
    for _ in 0..=20 {
        if io.read32(REG_LLT_INIT).await.map_err(InitError::Io)? & 0xC000_0000 == 0 {
            return Ok(());
        }
    }
    Err(InitError::Llt(addr))
}

/// `rtw88xxa_llt_init`: linked list of TX pages up to the reserved boundary.
async fn llt_init<I: RegIo, F>(io: &mut I, boundary: u32) -> Result<(), InitError<I::Error, F>> {
    for i in 0..boundary - 1 {
        llt_write(io, i, i + 1).await?;
    }
    llt_write(io, boundary - 1, 0xFF).await?;
    for i in boundary..LAST_LLT_ENTRY {
        llt_write(io, i, i + 1).await?;
    }
    llt_write(io, LAST_LLT_ENTRY, boundary).await
}

/// Queue pages, boundaries and priorities (`rtw88xxau_init_queue_*`,
/// `init_tx_buffer_boundary`).
async fn queues<I: RegIo>(
    io: &mut I,
    fifo: FifoConf,
    pg: [u16; 5],
    map: [u16; 6],
    bulkout: u8,
) -> Result<(), I::Error> {
    let [hq, nq, lq, exq, gapq] = pg;
    let pubq = fifo.acq_pg_num - hq - lq - nq - exq - gapq;
    let b = fifo.rsvd_boundary.to_le_bytes()[0];
    let pq = io.read16(REG_TXDMA_PQ_MAP).await? & 0x7;
    let [vo, vi, be, bk, mg, hi] = map;
    let pq = pq | hi << 14 | mg << 12 | bk << 10 | be << 8 | vi << 6 | vo << 4;
    let ops = [
        RegOp::W32(REG_RQPN_NPQ, u32::from(nq) | u32::from(exq) << 16),
        RegOp::W32(
            REG_RQPN,
            BIT_LD_RQPN | u32::from(hq) | u32::from(lq) << 8 | u32::from(pubq) << 16,
        ),
        RegOp::W8(REG_BCNQ_BDNY, b),
        RegOp::W8(REG_MGQ_BDNY, b),
        RegOp::W8(REG_WMAC_LBK_BF_HD, b),
        RegOp::W8(REG_TRXFF_BNDY, b),
        RegOp::W8(REG_DWBCN0_CTRL + 1, b),
        RegOp::W16(REG_TXDMA_PQ_MAP, pq),
        // Hi queue without ATIM limit, 4 endpoints only.
        if bulkout == 4 {
            RegOp::W8(REG_HIQ_NO_LMT_EN, 0xFF)
        } else {
            RegOp::Nop
        },
    ];
    run_ops(io, &ops).await
}

/// One register operation of a fixed sequence.
#[derive(Clone, Copy, Debug)]
enum RegOp {
    Nop,
    W8(u16, u8),
    W16(u16, u16),
    W32(u16, u32),
    Set8(u16, u8),
    Clr8(u16, u8),
    Set16(u16, u16),
    Set32(u16, u32),
    /// `rtw_write32_mask(addr, mask, value)`.
    Mask32(u16, u32, u32),
}

async fn run_ops<I: RegIo>(io: &mut I, ops: &[RegOp]) -> Result<(), I::Error> {
    for op in ops {
        match *op {
            RegOp::Nop => {}
            RegOp::W8(a, v) => io.write8(a, v).await?,
            RegOp::W16(a, v) => io.write16(a, v).await?,
            RegOp::W32(a, v) => io.write32(a, v).await?,
            RegOp::Set8(a, v) => io.set8(a, v).await?,
            RegOp::Clr8(a, v) => io.clr8(a, v).await?,
            RegOp::Set16(a, v) => io.set16(a, v).await?,
            RegOp::Set32(a, v) => {
                let r = io.read32(a).await?;
                io.write32(a, r | v).await?;
            }
            RegOp::Mask32(a, m, v) => io.write32_mask(a, m, v).await?,
        }
    }
    Ok(())
}

/// Registers written after the queues (`rtw88xxa_power_on`, USB 2.0, 8821A,
/// no Bluetooth coexistence), in the driver's order.
const MAC_SETTINGS: &[RegOp] = &[
    RegOp::W16(REG_TRXFF_BNDY + 2, RXFF_SIZE - REPORT_BUF - 1),
    RegOp::W8(REG_RX_DRVINFO_SZ, PHY_STATUS_SIZE),
    RegOp::W32(REG_HIMR0, 0),
    RegOp::W32(REG_HIMR1, 0),
    RegOp::Mask32(REG_CR, 0x30000, 0x2),
    // init_wmac_setting
    RegOp::W16(REG_RXFLTMAP0, 0xFFFF),
    RegOp::W16(REG_RXFLTMAP1, 0x0400),
    RegOp::W16(REG_RXFLTMAP2, 0xFFFF),
    RegOp::W32(REG_MAR, 0xFFFF_FFFF),
    RegOp::W32(REG_MAR + 4, 0xFFFF_FFFF),
    // init_adaptive_ctrl
    RegOp::Mask32(REG_RRSR, 0xF_FFFF, 0xF_FFF1),
    RegOp::W16(REG_RETRY_LIMIT, 0x3030),
    // init_edca
    RegOp::W16(REG_SPEC_SIFS, 0x100A),
    RegOp::W16(REG_MAC_SPEC_SIFS, 0x100A),
    RegOp::W16(REG_SIFS, 0x100A),
    RegOp::W16(REG_SIFS + 2, 0x100A),
    RegOp::W32(REG_EDCA_BE_PARAM, 0x005E_A42B),
    RegOp::W32(REG_EDCA_BK_PARAM, 0x0000_A44F),
    RegOp::W32(REG_EDCA_VI_PARAM, 0x005E_A324),
    RegOp::W32(REG_EDCA_VO_PARAM, 0x002F_A226),
    RegOp::W8(REG_USTIME_TSF, 0x50),
    RegOp::W8(REG_USTIME_EDCA, 0x50),
    RegOp::Set8(REG_FWHW_TXQ_CTRL, 1 << 7),
    RegOp::W8(REG_ACKTO, 0x80),
    // rtw88xxau_tx_aggregation
    RegOp::Mask32(REG_DWBCN0_CTRL, 0xF0, USB_TX_AGG_DESC_NUM),
    RegOp::W8(REG_DWBCN1_CTRL, USB_TX_AGG_DESC_NUM_8 << 1),
    // init_beacon_parameters (no BT coexistence)
    RegOp::W16(REG_BCN_CTRL, BIT_DIS_TSF_UDT << 8 | BIT_DIS_TSF_UDT),
    RegOp::Mask32(REG_TBTT_PROHIBIT, 0xF_FFFF, WLAN_TBTT_TIME),
    RegOp::W8(REG_DRVERLYINT, 0x05),
    RegOp::W8(REG_BCNDMATIM, WLAN_BCN_DMA_TIME),
    RegOp::W16(REG_BCNTCFG, 0x4413),
    RegOp::W8(REG_BCN_MAX_ERR, 0xFF),
    // rtw_usb_interface_cfg (USB 2.0 high speed: 512-byte bursts)
    RegOp::W8(REG_RXDMA_MODE, RXDMA_MODE_USB2),
    RegOp::Set16(REG_TXDMA_OFFSET_CHK, BIT_DROP_DATA_EN_16),
    RegOp::W8(REG_USB3_RXITV, 0x01),
    RegOp::W16(REG_RXDMA_STATUS, 0x7400),
    RegOp::W8(REG_RXDMA_STATUS + 1, 0xF5),
    RegOp::W8(REG_AMPDU_MAX_TIME, 0x5E),
    RegOp::W32(REG_AMPDU_MAX_LENGTH, 0xFFFF_FFFF),
    RegOp::W8(REG_USTIME_TSF, 0x50),
    RegOp::W8(REG_USTIME_EDCA, 0x50),
    RegOp::Set8(REG_SINGLE_AMPDU_CTRL, BIT_EN_SINGLE_APMDU),
    RegOp::W8(REG_RX_PKT_LIMIT, 0x18),
    RegOp::W8(REG_PIFS, 0x00),
    RegOp::W16(REG_MAX_AGGR_NUM, 0x1F1F),
    RegOp::W8(REG_FWHW_TXQ_CTRL, 0x80),
    RegOp::W32(REG_FAST_EDCA_CTRL, 0x0308_7777),
    RegOp::Set8(REG_RSV_CTRL, (1 << 5) | (1 << 6)),
    // ARFB tables 9–12 (11ac 5G 2SS/1SS, 2.4G 1SS/2SS)
    RegOp::W32(REG_ARFR0, 0x0000_0010),
    RegOp::W32(REG_ARFRH0, 0xFFFF_F000),
    RegOp::W32(REG_ARFR1_V1, 0x0000_0010),
    RegOp::W32(REG_ARFRH1_V1, 0x003F_F000),
    RegOp::W32(REG_ARFR2_V1, 0x0000_0015),
    RegOp::W32(REG_ARFRH2_V1, 0x003F_F000),
    RegOp::W32(REG_ARFR3_V1, 0x0000_0015),
    RegOp::W32(REG_ARFRH3_V1, 0xFFCF_F000),
    RegOp::Set8(REG_CR, BIT_MACTXEN | BIT_MACRXEN),
];

/// MAC bring-up up to MAC TX/RX enabled; `bulkout` = bulk-OUT endpoints.
///
/// # Errors
/// [`InitError`].
pub async fn power_on<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    bulkout: u8,
) -> Result<MacUp, InitError<I::Error, F::Error>> {
    let (Some(pg), Some(map)) = (page_table(bulkout), rqpn(bulkout)) else {
        return Err(InitError::Endpoints(bulkout));
    };
    let e = InitError::Io;
    let cut = crate::chip::read_version(io).await.map_err(e)?.cut;
    let btcoex = io.read32(REG_WL_BT_PWR_CTRL).await.map_err(e)? & BIT_BT_FUNC_EN != 0;
    hw_reset(io).await.map_err(e)?;
    power::init_power_on(io, cut)
        .await
        .map_err(InitError::Power)?;
    let fifo = fifo_conf();
    llt_init(io, u32::from(fifo.rsvd_boundary)).await?;
    let v = io.read32(REG_TXDMA_OFFSET_CHK).await.map_err(e)?;
    io.write32(REG_TXDMA_OFFSET_CHK, v | BIT_DROP_DATA_EN)
        .await
        .map_err(e)?;
    let firmware = fw::download(io, files).await.map_err(InitError::Firmware)?;
    run_ops(io, &[RegOp::W8(REG_HMETFR, 0x0F)])
        .await
        .map_err(e)?;
    phy_table::apply_mac(io, table::MAC.words(), PhyCond::usb(cut, 0))
        .await
        .map_err(e)?;
    queues(io, fifo, pg, map, bulkout).await.map_err(e)?;
    run_ops(io, MAC_SETTINGS).await.map_err(e)?;
    Ok(MacUp {
        cut,
        firmware,
        btcoex,
    })
}
