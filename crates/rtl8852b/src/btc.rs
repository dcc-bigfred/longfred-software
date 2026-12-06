//! Wi-Fi / Bluetooth coexistence of the 8852B for a Wi-Fi-only dongle (rtw89
//! `coex.c`, `mac.c` `rtw89_mac_coex_init` / `_cfg_gnt` / `_cfg_sb`,
//! `rtw8852b_common.c` `__rtw8852bx_btc_init_cfg`): the PTA set-up and the
//! firmware coexistence tables of `rtw89_btc_ntfy_init`, then directly the
//! state rtw89 settles in when the BT core reports nothing — `_action_bt_off`
//! (antenna grant to WL by software, control path WL, PLT on WL, TDMA off
//! with slot `CXST_OFF` = 0xE5555555), the pre-AGC tables off, the reports
//! of a BT-off map, an empty role and the scoreboard.
//!
//! Not ported: the coexistence engine (`_run_coex` with BT links), the
//! per-calibration notifications (`rtw89_btc_ntfy_wl_rfk`: no firmware
//! command, and with BT off the grant is already WL), the BT reports
//! (C2H class `BTFC_*` are dropped). rtw89 sends the INIT / CTRL / slot /
//! register tables twice at init and repeats the PTA set-up at
//! `radio_state(WL_ON)`; here once.
//!
//! Formats of firmware 0.29.29.x (`rtw89_btc_ver_defs` entry
//! `RTL8852B 0.29.29.0`: `fcxbtcrpt` 105, `fcxtdma` 3, `fcxslots` 1,
//! `fcxmreg` 2, `fcxctrl` 1, `fwlrole` 2, `drvinfo_ver` 0). [DO WERYFIKACJI
//! na sprzęcie: odczyt `R_AX_GNT_VAL` po starcie — WL S0/S1.]

use crate::bb;
use crate::fwdl::H2cOut;
use crate::h2c::{H2c, H2cError};
use crate::hci::RegIo;
use crate::ops::{self, Op, OpError};
use crate::phy_init::RFREG_MASK;
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `H2C_CAT_OUTSRC`, `BTFC_SET` and its functions.
const CAT_OUTSRC: u32 = 0x2;
const BTFC_SET: u32 = 0x10;
const SET_REPORT_EN: u32 = 0x0;
const SET_SLOT_TABLE: u32 = 0x1;
const SET_MREG_TABLE: u32 = 0x2;
const SET_CX_POLICY: u32 = 0x3;
const SET_DRV_INFO: u32 = 0x5;
/// `CXDRVINFO_*`.
const DRVINFO_INIT: u8 = 0;
const DRVINFO_ROLE: u8 = 1;
const DRVINFO_CTRL: u8 = 6;
/// `RPT_EN_MONITER`: report types sent one by one (`fcxbtcrpt` 105 → v1,
/// `fver` 5).
const RPT_EN_NUM: u32 = 14;
/// `_set_fw_report_map` with BT off: TDMA, cycle, register monitor.
const RPT_MAP_BT_OFF: u32 = 0x07;
/// `BTC_WSCB_ACTIVE | BTC_WSCB_ON | BTC_WSCB_BTLOG`.
const SCBD_WL_ON: u32 = 0x4003;
/// `ant.isolation`, `wl_guard_ch` (`afh_guard_ch`).
const ANT_ISOLATION: u8 = 10;
const WL_GUARD_CH: u8 = 6;
/// `max_role_num` of the 0.29.29 entry (ROLE v2 length).
const MAX_ROLE_NUM: usize = 6;

/// `s_def`: (duration ms, table, `SLOT_ISO`) of `CXST_OFF` .. `CXST_B1FDD`.
const SLOTS: [(u16, u32, bool); 18] = [
    (100, 0x5555_5555, false),
    (5, 0xEA5A_5A5A, true),
    (70, 0xEA5A_5A5A, true),
    (15, 0xEA5A_5A5A, true),
    (15, 0xEA5A_5A5A, true),
    (250, 0xE555_5555, false),
    (7, 0xEA5A_5A5A, false),
    (5, 0xE555_5555, false),
    (50, 0xE555_5555, false),
    (20, 0xEA5A_5A5A, true),
    (500, 0x5555_5555, false),
    (5, 0xEA5A_5A5A, false),
    (5, 0xFFFF_FFFF, true),
    (5, 0xE555_5555, false),
    (5, 0x5555_5555, false),
    (250, 0xEA5A_5A5A, false),
    (50, 0xFFFF_FFFF, true),
    (50, 0xFFFF_DFFF, true),
];
/// `BTC_CXP_OFF_BT`: `CXST_OFF` table `cxtbl[2]`.
const OFF_BT_TABLE: u32 = 0xE555_5555;

/// `rtw89_btc_8852b_mon_reg`: (`REG_BB`, offset).
const MON_REGS: [(bool, u32); 16] = [
    (false, 0xDA24),
    (false, 0xDA28),
    (false, 0xDA2C),
    (false, 0xDA30),
    (false, 0xDA4C),
    (false, 0xDA10),
    (false, 0xDA20),
    (false, 0xDA34),
    (false, 0xCEF4),
    (false, 0x8424),
    (false, 0xD200),
    (false, 0xD220),
    (true, 0x980),
    (true, 0x4738),
    (true, 0x4688),
    (true, 0x4694),
];

/// Coexistence failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtcError<E, O> {
    Io(E),
    /// SWSI busy.
    Rf,
    H2c(H2cError<O>),
}

impl<E, O> From<OpError<E>> for BtcError<E, O> {
    fn from(e: OpError<E>) -> Self {
        match e {
            OpError::Io(e) => Self::Io(e),
            OpError::Busy => Self::Rf,
        }
    }
}

/// Antenna layout of `rtw8852b_btc_set_rfe`: an odd RFE type (or 0) has 2
/// antennas shared with BT on the BTG path, an even one 3 (BT alone).
#[must_use]
pub const fn shared_antenna(rfe_type: u8) -> bool {
    rfe_type == 0 || rfe_type % 2 == 1
}

/// Waits for the LTE indirect port (`R_AX_LTE_CTRL + 3` bit 5, 50 µs steps,
/// 50 ms); `false` on timeout.
async fn lte_ready<I: RegIo>(io: &mut I) -> Result<bool, I::Error> {
    for _ in 0..=1000 {
        if io.read8(R_AX_LTE_CTRL + 3).await? & (1 << 5) != 0 {
            return Ok(true);
        }
        io.delay_us(50).await;
    }
    Ok(false)
}

/// `rtw89_mac_write_lte` (written even after a timeout, as rtw89).
async fn lte_write<I: RegIo>(io: &mut I, offset: u32, v: u32) -> Result<bool, I::Error> {
    let ok = lte_ready(io).await?;
    io.write32(R_AX_LTE_WDATA, v).await?;
    io.write32(R_AX_LTE_CTRL, 0xC00F_0000 | offset).await?;
    Ok(ok)
}

/// `rtw89_mac_read_lte`.
async fn lte_read<I: RegIo>(io: &mut I, offset: u32) -> Result<(bool, u32), I::Error> {
    let ok = lte_ready(io).await?;
    io.write32(R_AX_LTE_CTRL, 0x800F_0000 | offset).await?;
    Ok((ok, io.read32(R_AX_LTE_RDATA).await?))
}

/// `rtw89_mac_coex_init` (RTK PTA, inner direction) up to the CCA
/// configuration.
#[allow(clippy::cast_possible_truncation, reason = "byte lanes")]
const PTA_1: [Op; 6] = [
    Op::Set8(R_AX_GPIO_MUXCFG, B_AX_ENBT as u8),
    Op::Set8(R_AX_BTC_FUNC_EN, B_AX_PTA_WL_TX_EN as u8),
    Op::Set8(R_AX_BT_COEX_CFG_2 + 1, (B_AX_GNT_BT_POLARITY >> 8) as u8),
    Op::Set8(R_AX_CSR_MODE, (B_AX_STATIS_BT_EN | B_AX_WL_ACT_MSK) as u8),
    Op::Set8(R_AX_CSR_MODE + 2, (B_AX_BT_CNT_RST >> 16) as u8),
    Op::Clr8(R_AX_TRXPTCL_RESP_0 + 3, (B_AX_RSP_CHK_BTCCA >> 24) as u8),
];

/// Ops after the LTE part of `rtw89_mac_coex_init` (skipped by rtw89 when
/// the LTE port does not answer).
const PTA_2_LEN: usize = 4;

/// End of `rtw89_mac_coex_init` ([`PTA_2_LEN`] ops), the rest of
/// `__rtw8852bx_btc_init_cfg` and `_set_wl_tx_power(255)`: WL TX response
/// and beacons high priority, RF grant debug off, the TRX masks
/// (`rtw8852bx_set_trx_mask`, groups `BTC_BT_SS_GROUP` 0 / `TX_GROUP` 2),
/// PTA break table, BT counters, no forced TX power, no BT-grant TX AGC.
#[allow(clippy::cast_possible_truncation, reason = "byte lanes")]
const fn init_rest(shared: bool) -> [Op; 32] {
    let (ss, tx_b) = if shared {
        (0x5FF, 0x55F)
    } else {
        (0x5DF, 0x5FF)
    };
    let masks = [(0, 0, ss), (1, 0, ss), (0, 2, 0x5FF), (1, 2, tx_b)];
    let mut ops = [Op::Delay(0); 32];
    let head = [
        // MAC_AX_BT_MODE_0_3, RTK_BT_ENABLE, MAC_AX_RTK_RATE (5), inner
        Op::M8(R_AX_GPIO_MUXCFG, B_AX_BTMODE_MASK as u8, 0),
        Op::Set8(R_AX_TDMA_MODE, B_AX_RTK_BT_ENABLE as u8),
        Op::M8(R_AX_BT_COEX_CFG_5, B_AX_BT_RPT_SAMPLE_RATE_MASK as u8, 5),
        Op::M8(R_AX_GPIO_MUXCFG + 1, 0x06, 0x01),
        Op::Set32(R_BTC_BT_COEX_MSK_TABLE, B_BTC_PRI_MASK_TX_RESP_V1),
        Op::Set32(R_AX_WL_PRI_MSK, B_AX_PTA_WL_PRI_MASK_BCNQ),
        Op::Rf(0, RR_WLSEL, RFREG_MASK, 0),
        Op::Rf(1, RR_WLSEL, RFREG_MASK, 0),
    ];
    let mut n = 0;
    while n < head.len() {
        ops[n] = head[n];
        n += 1;
    }
    let mut k = 0;
    while k < masks.len() {
        let (path, group, val) = masks[k];
        ops[n] = Op::Rf(path, RR_LUTWE, RFREG_MASK, 0x2_0000);
        ops[n + 1] = Op::Rf(path, RR_LUTWA, RFREG_MASK, group);
        ops[n + 2] = Op::Rf(path, RR_LUTWD0, RFREG_MASK, val);
        ops[n + 3] = Op::Rf(path, RR_LUTWE, RFREG_MASK, 0);
        n += 4;
        k += 1;
    }
    ops[n] = Op::W32(R_BTC_BREAK_TABLE, BTC_BREAK_PARAM);
    ops[n + 1] = Op::Set32(R_AX_CSR_MODE, B_AX_BT_CNT_RST | B_AX_STATIS_BT_EN);
    ops[n + 2] = Op::M32(
        R_AX_PWR_RATE_CTRL,
        B_AX_FORCE_PWR_BY_RATE_VALUE_MASK | B_AX_FORCE_PWR_BY_RATE_EN,
        0,
    );
    ops[n + 3] = Op::M32(
        R_AX_PWR_COEXT_CTRL,
        B_AX_TXAGC_BT_MASK | B_AX_TXAGC_BT_EN,
        0,
    );
    ops
}
const INIT_SHARED: [Op; 32] = init_rest(true);
const INIT_DEDICATED: [Op; 32] = init_rest(false);

/// `__rtw8852bx_btc_init_cfg` (with `rtw89_mac_coex_init`) and
/// `_set_wl_tx_power(255)`.
async fn init_cfg<I: RegIo>(io: &mut I, shared: bool) -> Result<(), BtcError<I::Error, ()>> {
    ops::run(io, &PTA_1).await?;
    let v = io.read16(R_AX_CCA_CFG_0).await.map_err(BtcError::Io)?;
    #[allow(clippy::cast_possible_truncation, reason = "16-bit register")]
    let v = (v | B_AX_BTCCA_EN as u16) & !(B_AX_BTCCA_BRK_TXOP_EN as u16);
    io.write16(R_AX_CCA_CFG_0, v).await.map_err(BtcError::Io)?;
    let (ok, cfg2) = lte_read(io, R_AX_LTE_SW_CFG_2)
        .await
        .map_err(BtcError::Io)?;
    let skip = if ok {
        lte_write(io, R_AX_LTE_SW_CFG_2, cfg2 & B_AX_WL_RX_CTRL)
            .await
            .map_err(BtcError::Io)?;
        0
    } else {
        // rtw89_mac_coex_init returns, init_cfg goes on
        PTA_2_LEN
    };
    let list = if shared {
        &INIT_SHARED
    } else {
        &INIT_DEDICATED
    };
    ops::run(io, &list[skip..]).await?;
    Ok(())
}

/// `rtw89_mac_cfg_gnt` value of `_set_gnt(PHY_ALL, SW_HI, SW_LO)`: WL
/// granted by software on S0 and S1, BT denied by software.
#[must_use]
pub const fn gnt_wl_only() -> u32 {
    let s0 = B_AX_GNT_WL_RFC_S0_SW_VAL
        | B_AX_GNT_WL_BB_S0_SW_VAL
        | B_AX_GNT_WL_RFC_S0_SW_CTRL
        | B_AX_GNT_WL_BB_S0_SW_CTRL
        | B_AX_GNT_BT_RFC_S0_SW_CTRL
        | B_AX_GNT_BT_BB_S0_SW_CTRL;
    let s1 = B_AX_GNT_WL_RFC_S1_SW_VAL
        | B_AX_GNT_WL_BB_S1_SW_VAL
        | B_AX_GNT_WL_RFC_S1_SW_CTRL
        | B_AX_GNT_WL_BB_S1_SW_CTRL
        | B_AX_GNT_BT_RFC_S1_SW_CTRL
        | B_AX_GNT_BT_BB_S1_SW_CTRL;
    s0 | s1
}

/// Control path by WL (`rtw89_mac_cfg_ctrl_path`), PLT on the WL grant
/// (`rtw89_mac_cfg_plt_ax`).
#[allow(clippy::cast_possible_truncation, reason = "16-bit PLT")]
const ANT_WL: [Op; 2] = [
    Op::Set8(R_AX_SYS_SDIO_CTRL + 3, 1 << 2),
    Op::W16(
        R_AX_BT_PLT,
        (B_AX_TX_PLT_GNT_WL | B_AX_RX_PLT_GNT_WL | B_AX_PLT_EN) as u16,
    ),
];

/// `_set_ant(BTC_ANT_WONLY)`: grant, control path by WL
/// (`rtw89_mac_cfg_ctrl_path`), PLT on the WL grant (`rtw89_mac_cfg_plt_ax`).
async fn set_ant_wl_only<I: RegIo>(io: &mut I) -> Result<(), BtcError<I::Error, ()>> {
    lte_write(io, R_AX_LTE_SW_CFG_1, gnt_wl_only())
        .await
        .map_err(BtcError::Io)?;
    ops::run(io, &ANT_WL).await?;
    Ok(())
}

/// `rtw89_mac_cfg_sb`: the driver half of the scoreboard with the toggle,
/// the firmware half kept (BTG S1 notify cleared, `TP_MAJOR` after power
/// on; bit 7 of it falls outside the 7-bit field as in rtw89), then 1 ms.
async fn scoreboard<I: RegIo>(io: &mut I, v: u32) -> Result<(), I::Error> {
    let old = io.read32(R_AX_SCOREBOARD).await?;
    let fw = ((old & B_MAC_AX_SB_FW_MASK) >> 24) & !B_MAC_AX_BTGS1_NOTIFY | MAC_AX_NOTIFY_TP_MAJOR;
    let w = B_AX_TOGGLE | (v & B_MAC_AX_SB_DRV_MASK) | ((fw << 24) & B_MAC_AX_SB_FW_MASK);
    io.write32(R_AX_SCOREBOARD, w).await?;
    io.delay_us(1000).await;
    Ok(())
}

/// `rtw89_btc_ntfy_radio_state` around leisure power save: `FW_CTRL`
/// (`on` false) takes `WSCB_ACTIVE` out of the scoreboard, `WL_ON` puts
/// it back and sets the PTA up again (`btc_init_cfg`). The coexistence
/// run (`_run_coex`) is not ported (BT off map).
///
/// # Errors
/// [`BtcError`].
pub async fn radio_state<I: RegIo>(
    io: &mut I,
    rfe_type: u8,
    on: bool,
) -> Result<(), BtcError<I::Error, ()>> {
    if on {
        scoreboard(io, SCBD_WL_ON).await.map_err(BtcError::Io)?;
        init_cfg(io, shared_antenna(rfe_type)).await
    } else {
        // BTC_WSCB_ACTIVE (bit 0) cleared
        scoreboard(io, SCBD_WL_ON & !1).await.map_err(BtcError::Io)
    }
}

/// `rtw89_fw_h2c_cxdrv_init` (v0).
#[must_use]
pub fn drv_init(rfe_type: u8, cv: u8) -> [u8; 14] {
    let shared = shared_antenna(rfe_type);
    [
        DRVINFO_INIT,
        12,
        u8::from(!shared),
        if shared { 2 } else { 3 },
        ANT_ISOLATION,
        0,
        rfe_type,
        cv,
        // bt0_pos BTC_BT_BTG (shared) at BIT1, switch internal
        if shared { 0x02 } else { 0 },
        0,
        WL_GUARD_CH,
        // wl_init_ok
        0x02,
        0,
        0,
    ]
}

/// `rtw89_btc_fw_set_slots` (v1 table) of `slots`.
fn slot_table(slots: &[(u16, u32, bool); 18], out: &mut [u8; 2 + 18 * 8]) {
    out[0] = 1;
    out[1] = 18;
    for (i, &(dur, tbl, iso)) in slots.iter().enumerate() {
        let e = &mut out[2 + i * 8..2 + i * 8 + 8];
        e[..2].copy_from_slice(&dur.to_le_bytes());
        e[2..6].copy_from_slice(&tbl.to_le_bytes());
        e[6..8].copy_from_slice(&u16::from(iso).to_le_bytes());
    }
}

/// `btc_fw_set_monreg` (v1 struct, `fver` 2).
#[must_use]
pub fn mon_regs() -> [u8; 2 + 16 * 8] {
    let mut out = [0u8; 2 + 16 * 8];
    out[0] = 2;
    out[1] = 16;
    for (i, &(bb, off)) in MON_REGS.iter().enumerate() {
        let e = &mut out[2 + i * 8..2 + i * 8 + 8];
        e[..2].copy_from_slice(&u16::from(bb).to_le_bytes());
        e[2..4].copy_from_slice(&4u16.to_le_bytes());
        e[4..8].copy_from_slice(&off.to_le_bytes());
    }
    out
}

/// `_fw_set_policy` forced (`tdma_instant_excute`): TDMA TLV (v3, TDMA
/// off, bind 0x01, option BIT0) and all 18 slot TLVs.
#[must_use]
pub fn policy_off_bt() -> [u8; 14 + 18 * 12] {
    let mut out = [0u8; 14 + 18 * 12];
    // CXPOLICY_TDMA, len 12: fver 3, rsvd, rsvd1, then
    // type rxflctrl txflctrl bind leak_n ext_ctrl rxflctrl_role option
    out[..14].copy_from_slice(&[0, 12, 3, 0, 0, 0, 0, 0, 0, 0x01, 0, 0, 0, 0x01]);
    let mut slots = SLOTS;
    slots[0].1 = OFF_BT_TABLE;
    for (i, &(dur, tbl, iso)) in slots.iter().enumerate() {
        let e = &mut out[14 + i * 12..14 + i * 12 + 12];
        // CXPOLICY_SLOT, len 10, fver 1, slot id
        #[allow(clippy::cast_possible_truncation, reason = "18 slots")]
        e[..4].copy_from_slice(&[1, 10, 1, i as u8]);
        e[4..6].copy_from_slice(&dur.to_le_bytes());
        e[6..10].copy_from_slice(&tbl.to_le_bytes());
        e[10..12].copy_from_slice(&u16::from(iso).to_le_bytes());
    }
    out
}

/// `rtw89_fw_h2c_cxdrv_role_v2` with no role (before association).
#[must_use]
pub fn role_none() -> [u8; 4 + 8 * MAX_ROLE_NUM + 12 + 2] {
    let mut out = [0u8; 4 + 8 * MAX_ROLE_NUM + 12 + 2];
    out[0] = DRVINFO_ROLE;
    #[allow(clippy::cast_possible_truncation, reason = "64")]
    {
        out[1] = (out.len() - 2) as u8;
    }
    out
}

/// `rtw89_btc_ntfy_init(BTC_MODE_NORMAL)` and the BT-off state
/// (`_action_bt_off` of `radio_state(WL_ON)`), after the BB / RF tables and
/// before `rtw89_phy_dm_init`. The register part first (PTA, TX power
/// control, antenna, pre-AGC), then the firmware commands in rtw89 order
/// (`_send_fw_cmd` with data ACK, `rtw89_fw_h2c_cxdrv_*` without), then the
/// scoreboard; rtw89 interleaves the two parts.
///
/// # Errors
/// [`BtcError`].
pub async fn init<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    rfe_type: u8,
    cv: u8,
) -> Result<(), BtcError<I::Error, O::Error>> {
    let io_err = |e: BtcError<I::Error, ()>| match e {
        BtcError::Io(e) => BtcError::Io(e),
        _ => BtcError::Rf,
    };
    init_cfg(io, shared_antenna(rfe_type))
        .await
        .map_err(io_err)?;
    // _action_bt_off: antenna to WL; _action_common: pre-AGC off
    set_ant_wl_only(io).await.map_err(io_err)?;
    bb::ctrl_nbtg_bt_tx(io, false).await.map_err(BtcError::Io)?;

    let drv = drv_init(rfe_type, cv);
    let mut slots = [0u8; 2 + 18 * 8];
    slot_table(&SLOTS, &mut slots);
    let mreg = mon_regs();
    let policy = policy_off_bt();
    let mut rpt = [[0u8; 9]; RPT_EN_NUM as usize];
    for (i, r) in (0u32..).zip(rpt.iter_mut()) {
        r[0] = 5;
        r[1..5].copy_from_slice(&i.to_le_bytes());
        r[5..9].copy_from_slice(&u32::from(RPT_MAP_BT_OFF & (1 << i) != 0).to_le_bytes());
    }
    let role = role_none();
    let ctrl = [DRVINFO_CTRL, 4, 0, 0, 0, 0];
    let mut cmds: [(u32, bool, &[u8]); 20] = [(0, false, &[]); 20];
    cmds[..5].copy_from_slice(&[
        (SET_DRV_INFO, false, &drv[..]),
        (SET_DRV_INFO, false, &ctrl[..]),
        (SET_SLOT_TABLE, true, &slots[..]),
        (SET_MREG_TABLE, true, &mreg[..]),
        (SET_CX_POLICY, true, &policy[..]),
    ]);
    for (c, r) in cmds[5..19].iter_mut().zip(&rpt) {
        *c = (SET_REPORT_EN, true, &r[..]);
    }
    cmds[19] = (SET_DRV_INFO, false, &role[..]);
    for (func, dack, p) in cmds {
        h2c.send(out, CAT_OUTSRC, BTFC_SET, func, false, dack, p)
            .await
            .map_err(BtcError::H2c)?;
    }
    scoreboard(io, SCBD_WL_ON).await.map_err(BtcError::Io)
}
