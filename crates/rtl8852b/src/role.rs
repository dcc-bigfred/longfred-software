//! The station role in the MAC and the firmware (rtw89 `mac.c`
//! `rtw89_mac_vif_init` / `rtw89_mac_port_update`, `fw.c`
//! `rtw89_fw_h2c_{macid_pause,role_maintain,join_info,cam,
//! default_cmac_tbl}`, `cam.c`): port 0 of MAC 0, MAC ID 0, address CAM 0
//! and BSSID CAM 0 — what `add_interface` sets up and what the firmware
//! needs before it sends any frame of ours (management frames carry the MAC
//! ID of the role). The 8852B has no default DMAC table command
//! (`h2c_default_dmac_tbl` NULL) and uses address CAM version 0.

use crate::dmac::enc;
use crate::fwdl::H2cOut;
use crate::h2c::{H2c, H2cError};
use crate::hci::RegIo;
use crate::ops::{self, Op, OpError};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `H2C_CAT_MAC` and the classes / functions used here.
pub(crate) const CAT_MAC: u32 = 0x1;
pub(crate) const CL_FR_EXCHG: u32 = 0x5;
pub(crate) const FUNC_CCTLINFO_UD: u32 = 0x2;
pub(crate) const CL_ADDR_CAM_UPDATE: u32 = 0x6;
pub(crate) const FUNC_ADDR_CAM_UPD: u32 = 0x0;
pub(crate) const CL_MEDIA_RPT: u32 = 0x8;
pub(crate) const FUNC_JOININFO: u32 = 0x0;
pub(crate) const FUNC_FWROLE_MAINTAIN: u32 = 0x4;
pub(crate) const CL_FW_OFLD: u32 = 0x9;
/// `H2C_FUNC_MAC_MACID_PAUSE` (firmware 0.29.29 has no `MACID_PAUSE_SLEEP`).
pub(crate) const FUNC_MACID_PAUSE: u32 = 0x8;
/// `H2C_CL_MAC_SEC_CAM` / `H2C_FUNC_MAC_SEC_UPD` (`rtw89_cam_send_sec_key_cmd`).
pub(crate) const CL_SEC_CAM: u32 = 0xA;
pub(crate) const FUNC_SEC_UPD: u32 = 0x1;
/// `H2C_SEC_CAM_LEN`, `RTW89_SEC_CAM_LEN`.
pub const SEC_CMD_LEN: usize = 24;
const SEC_CAM_LEN: u32 = 20;
/// `RTW89_SEC_KEY_TYPE_CCMP128` (also the descriptor's `sec_type`).
pub const SEC_KEY_TYPE_CCMP128: u8 = 6;
/// Security CAM entry of the pairwise key; group key `i` uses
/// `GROUP_SEC_CAM + i` (rtw89 hands out the first free entry, in the order
/// mac80211 installs: pairwise first).
pub const PAIRWISE_SEC_CAM: u8 = 0;
pub(crate) const GROUP_SEC_CAM: u8 = 1;
/// `BCN_INTERVAL`, `BCN_SETUP_DEF`, `BCN_HOLD_DEF`, `BCN_MASK_DEF`,
/// `TBTT_ERLY_DEF`, `TBTT_AGG_DEF`, `BCN_ERLY_DEF`, `BCN_ERLY_SET_DLY`.
const BCN_INTERVAL: u32 = 100;
const BCN_SETUP_DEF: u32 = 2;
const BCN_HOLD_DEF: u32 = 200;
const TBTT_ERLY_DEF: u16 = 5;
const TBTT_AGG_DEF: u16 = 1;
const BCN_ERLY_DEF: u32 = 160;
const BCN_ERLY_SET_DLY_US: u32 = 20;

/// Role failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleError<E, O> {
    Io(E),
    /// From [`OpError::Busy`] (no RF / SI op is used here).
    Busy,
    H2c(H2cError<O>),
}

impl<E, O> From<OpError<E>> for RoleError<E, O> {
    fn from(e: OpError<E>) -> Self {
        match e {
            OpError::Io(e) => Self::Io(e),
            OpError::Busy => Self::Busy,
        }
    }
}

/// `struct rtw89_vif_link` fields of a station on port 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vif {
    /// Own address (`mac_addr`; the scan address while scanning).
    pub mac: [u8; 6],
    /// `bssid` (zero before a join).
    pub bssid: [u8; 6],
    /// `RTW89_NET_TYPE_*`.
    pub net_type: u8,
    /// Association ID once associated.
    pub aid: u16,
    /// `trigger`: HE AP (`bss_conf->he_support`).
    pub trigger: bool,
    /// `cmac_tbl` TX paths (`__rtw89_fw_h2c_set_tx_path`, from
    /// [`crate::h2creg::PhyCap::ntx_path`]).
    pub ntx_path: u8,
    /// Keys attached to the address CAM.
    pub sec: SecEnts,
}

/// Key slots of the address CAM (`struct rtw89_addr_cam_entry`
/// `sec_cam_map`, `sec_ent_keyid`, `sec_ent`), mode
/// `RTW89_ADDR_CAM_SEC_NORMAL`: slots 0–1 unicast, 2–4 group, 5–6 BIP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecEnts {
    /// `sec_cam_map` (bit per slot).
    pub valid: u8,
    /// Key ID per slot.
    pub keyid: [u8; 7],
    /// Security CAM entry per slot.
    pub ent: [u8; 7],
}

impl SecEnts {
    /// `rtw89_cam_get_addr_cam_key_idx` for CCMP: pairwise in slot 0, group
    /// key `index` (1–3) in slots 2–4.
    pub(crate) fn attach(&mut self, pairwise: bool, index: u8, sec_cam: u8) {
        let slot = if pairwise {
            0
        } else {
            2 + usize::from((index + 2) % 3)
        };
        self.valid |= 1 << slot;
        self.keyid[slot] = index & 3;
        self.ent[slot] = sec_cam;
    }
}

impl Vif {
    /// A station before association (`rtw89_vif_type_mapping(false)`).
    #[must_use]
    pub const fn station(mac: [u8; 6], ntx_path: u8) -> Self {
        Self {
            mac,
            bssid: [0; 6],
            #[allow(clippy::cast_possible_truncation, reason = "0")]
            net_type: RTW89_NET_TYPE_NO_LINK as u8,
            aid: 0,
            trigger: false,
            ntx_path,
            sec: SecEnts {
                valid: 0,
                keyid: [0; 7],
                ent: [0; 7],
            },
        }
    }

    /// An access point on port 0 (`rtw89_vif_type_mapping` for
    /// `NL80211_IFTYPE_AP`): BSSID = own address.
    #[must_use]
    pub const fn ap(mac: [u8; 6], ntx_path: u8) -> Self {
        Self {
            mac,
            bssid: mac,
            #[allow(clippy::cast_possible_truncation, reason = "3")]
            net_type: RTW89_NET_TYPE_AP_MODE as u8,
            aid: 0,
            trigger: false,
            ntx_path,
            sec: SecEnts {
                valid: 0,
                keyid: [0; 7],
                ent: [0; 7],
            },
        }
    }

    fn infra(&self) -> bool {
        u32::from(self.net_type) == RTW89_NET_TYPE_INFRA
    }

    /// Access point mode.
    #[must_use]
    pub fn is_ap(&self) -> bool {
        u32::from(self.net_type) == RTW89_NET_TYPE_AP_MODE
    }

    /// `wifi_role` and `self_role` of the vif (`client`: a station of our
    /// AP, `RTW89_SELF_ROLE_AP_CLIENT`).
    fn roles(&self, client: bool) -> (u32, u32) {
        if self.is_ap() {
            let own = if client {
                RTW89_SELF_ROLE_AP_CLIENT
            } else {
                RTW89_SELF_ROLE_AP
            };
            (RTW89_WIFI_ROLE_AP, own)
        } else {
            (RTW89_WIFI_ROLE_STATION, RTW89_SELF_ROLE_CLIENT)
        }
    }
}

/// `rtw89_write16_port_mask` (port 0).
async fn m16<I: RegIo>(io: &mut I, addr: u32, mask: u32, v: u16) -> Result<(), I::Error> {
    let old = u32::from(io.read16(addr).await?);
    #[allow(clippy::cast_possible_truncation, reason = "16-bit register")]
    let new = ((old & !mask) | (enc(u32::from(v), mask) & mask)) as u16;
    io.write16(addr, new).await
}

/// `rtw89_mac_port_update` of port 0 for `v` (`beacon_int` / `dtim` of the
/// BSS, 0 before a join; BSS color 0).
///
/// # Errors
/// I/O.
pub async fn port_update<I: RegIo>(
    io: &mut I,
    v: &Vif,
    beacon_int: u16,
    dtim: u8,
) -> Result<(), OpError<I::Error>> {
    let net = u32::from(v.net_type);
    let infra = v.infra();
    let ap = v.is_ap();
    // rtw89_mac_port_cfg_func_sw: only if the port runs already. An AP
    // drops its queued beacons first (`rtw89_mac_bcn_drop`); ours never
    // has one queued here (the beacon follows `start_ap`), and the fields
    // it touches are all written again below.
    let cfg = io.read32(R_AX_PORT_CFG_P0).await?;
    if cfg & B_AX_PORT_FUNC_EN != 0 {
        io.delay_us((u32::from(beacon_int) + 1) * 1000).await;
        ops::run(
            io,
            &[
                Op::Clr32(R_AX_PORT_CFG_P0, B_AX_PORT_FUNC_EN | B_AX_BRK_SETUP),
                Op::Set32(R_AX_PORT_CFG_P0, B_AX_TSFTR_RST),
                Op::W32(R_AX_BCN_CNT_TMR_P0, 0),
            ],
        )
        .await?;
    }
    let link = net != RTW89_NET_TYPE_NO_LINK;
    let bcn_int = if beacon_int == 0 {
        BCN_INTERVAL
    } else {
        u32::from(beacon_int)
    };
    let set_or_clr = |on: bool, bits: u32| {
        if on {
            Op::Set32(R_AX_PORT_CFG_P0, bits)
        } else {
            Op::Clr32(R_AX_PORT_CFG_P0, bits)
        }
    };
    ops::run(
        io,
        &[
            // TX / RX beacon reports off, net type, TBTT protection
            Op::Clr32(R_AX_PORT_CFG_P0, B_AX_TXBCN_RPT_EN),
            Op::Clr32(R_AX_PORT_CFG_P0, B_AX_RXBCN_RPT_EN),
            Op::M32(R_AX_PORT_CFG_P0, B_AX_NET_TYPE_MASK, net),
            set_or_clr(link, B_AX_TBTT_PROHIB_EN | B_AX_BRK_SETUP),
            // RX BSSID fit and TSF update for infrastructure, beacon TX
            // for an AP
            set_or_clr(infra, B_AX_RX_BSSID_FIT_EN),
            set_or_clr(infra, B_AX_TSF_UDT_EN),
            set_or_clr(ap, B_AX_BCNTX_EN),
            Op::M32(R_AX_BCN_SPACE_CFG_P0, B_AX_BCN_SPACE_MASK, bcn_int),
            // hiq window (16 for an AP), DTIM update
            Op::W8(R_AX_P0MB_HGQ_WINDOW_CFG_0, if ap { 16 } else { 0 }),
            #[allow(clippy::cast_possible_truncation, reason = "byte register")]
            Op::Set8(
                R_AX_MD_TSFT_STMP_CTL,
                (B_AX_UPD_HGQMD | B_AX_UPD_TIMIE) as u8,
            ),
        ],
    )
    .await?;
    m16(io, R_AX_DTIM_CTRL_P0, B_AX_DTIM_NUM_MASK, u16::from(dtim)).await?;
    // rtw89_mac_port_cfg_hiq_drop: port 0 bit of the drop mask and BIT(0)
    let drop = io.read32(R_AX_MBSSID_DROP_0).await?;
    let drop = drop & !enc(1, B_AX_PORT_DROP_4_0_MASK) & !1;
    io.write32(R_AX_MBSSID_DROP_0, drop).await?;
    ops::run(
        io,
        &[
            Op::M32(R_AX_TBTT_PROHIB_P0, B_AX_TBTT_SETUP_MASK, BCN_SETUP_DEF),
            Op::M32(R_AX_TBTT_PROHIB_P0, B_AX_TBTT_HOLD_MASK, BCN_HOLD_DEF),
            Op::M32(R_AX_BCN_AREA_P0, B_AX_BCN_MSK_AREA_MASK, 0),
        ],
    )
    .await?;
    m16(
        io,
        R_AX_TBTTERLYINT_CFG_P0,
        B_AX_TBTTERLY_MASK,
        TBTT_ERLY_DEF,
    )
    .await?;
    m16(io, R_AX_TBTT_AGG_P0, B_AX_TBTT_AGG_NUM_MASK, TBTT_AGG_DEF).await?;
    ops::run(
        io,
        &[Op::M32(
            R_AX_PTCL_BSS_COLOR_0,
            B_AX_BSS_COLOB_AX_PORT_0_MASK,
            0,
        )],
    )
    .await?;
    if !ap {
        // rtw89_mac_port_cfg_mbssid (port 0, not AP)
        ops::run(io, &[Op::Clr32(R_AX_MBSSID_CTRL, B_AX_P0MB_ALL_MASK)]).await?;
    }
    ops::run(
        io,
        &[
            Op::Set32(R_AX_PORT_CFG_P0, B_AX_PORT_FUNC_EN),
            // TSF resync: nothing with one port (an AP syncs to another
            // port only); then beacon early, PSR report index 0
            Op::Delay(BCN_ERLY_SET_DLY_US),
            Op::M32(R_AX_BCNERLYINT_CFG_P0, B_AX_BCNERLY_MASK, BCN_ERLY_DEF),
            Op::M32(R_AX_BCN_PSR_RPT_P0, B_AX_BCAID_P0_MASK, 0),
        ],
    )
    .await?;
    Ok(())
}

/// `rtw89_mac_dmac_tbl_init` + `rtw89_mac_cmac_tbl_init` for MAC ID 0
/// (indirect access; not under secure boot, which the port refuses).
const TBL_INIT: [Op; 17] = [
    Op::W32(R_AX_FILTER_MODEL_ADDR, DMAC_TBL_BASE_ADDR),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY, 0),
    Op::W32(R_AX_FILTER_MODEL_ADDR, DMAC_TBL_BASE_ADDR + 4),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY, 0),
    Op::W32(R_AX_FILTER_MODEL_ADDR, DMAC_TBL_BASE_ADDR + 8),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY, 0),
    Op::W32(R_AX_FILTER_MODEL_ADDR, DMAC_TBL_BASE_ADDR + 12),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY, 0),
    Op::W32(R_AX_FILTER_MODEL_ADDR, CMAC_TBL_BASE_ADDR),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY, 0x4),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 4, 0x400A_0004),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 8, 0),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 12, 0),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 16, 0),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 20, 0x0E43_000B),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 24, 0),
    Op::W32(R_AX_INDIR_ACCESS_ENTRY + 28, 0x000B_8109),
];

pub(crate) fn put(b: &mut [u8], dw: usize, v: u32) {
    b[dw * 4..dw * 4 + 4].copy_from_slice(&v.to_le_bytes());
}

/// `rtw89_fw_h2c_macid_pause` (`struct rtw89_fw_macid_pause_grp`): MAC ID
/// 0 (group 0, bit 0) un-paused.
#[must_use]
pub fn macid_pause(pause: bool) -> [u8; 32] {
    macid_pause_of(0, pause)
}

/// [`macid_pause`] of `mac_id` (< 32: group 0).
#[must_use]
pub fn macid_pause_of(mac_id: u8, pause: bool) -> [u8; 32] {
    let mut b = [0u8; 32];
    let bit = 1u32 << (mac_id & 31);
    if pause {
        put(&mut b, 0, bit);
    }
    put(&mut b, 4, bit);
    b
}

/// `rtw89_fw_h2c_role_maintain` (station, MAC ID 0, band 0, port 0).
#[must_use]
pub fn role_maintain(upd_mode: u32) -> [u8; 4] {
    role_maintain_of(&Vif::default(), 0, false, upd_mode)
}

/// `rtw89_fw_h2c_role_maintain` for the vif (`client`: its station
/// `mac_id` of an AP).
#[must_use]
pub fn role_maintain_of(v: &Vif, mac_id: u8, client: bool, upd_mode: u32) -> [u8; 4] {
    let (wifi, own) = v.roles(client);
    (enc(u32::from(mac_id), RTW89_H2C_ROLE_MAINTAIN_W0_MACID)
        | enc(own, RTW89_H2C_ROLE_MAINTAIN_W0_SELF_ROLE)
        | enc(upd_mode, RTW89_H2C_ROLE_MAINTAIN_W0_UPD_MODE)
        | enc(wifi, RTW89_H2C_ROLE_MAINTAIN_W0_WIFI_ROLE))
    .to_le_bytes()
}

/// `rtw89_fw_h2c_join_info` (AX format, one word).
#[must_use]
pub fn join_info(v: &Vif, dis_conn: bool) -> [u8; 4] {
    join_info_of(v, 0, false, dis_conn)
}

/// [`join_info`] of the vif or (`client`) of a station `mac_id` of our AP
/// (no link once disconnected).
#[must_use]
pub fn join_info_of(v: &Vif, mac_id: u8, client: bool, dis_conn: bool) -> [u8; 4] {
    let (wifi, own) = v.roles(client);
    let net = if client && dis_conn {
        RTW89_NET_TYPE_NO_LINK
    } else {
        u32::from(v.net_type)
    };
    (enc(u32::from(mac_id), RTW89_H2C_JOININFO_W0_MACID)
        | enc(u32::from(dis_conn), RTW89_H2C_JOININFO_W0_OP)
        | enc(u32::from(v.trigger), RTW89_H2C_JOININFO_W0_TGR)
        | enc(net, RTW89_H2C_JOININFO_W0_NET_TYPE)
        | enc(wifi, RTW89_H2C_JOININFO_W0_WIFI_ROLE)
        | enc(own, RTW89_H2C_JOININFO_W0_SELF_ROLE))
    .to_le_bytes()
}

/// `rtw89_cam_addr_hash` from byte 0.
fn addr_hash(a: [u8; 6]) -> u32 {
    u32::from(a.iter().fold(0, |h, b| h ^ b))
}

/// `rtw89_fw_h2c_cam` (address CAM v0 with the BSSID CAM): address CAM 0
/// (64 bytes), BSSID CAM 0 (8 bytes), no mask, security mode normal,
/// `scan_mac` instead of the own address while scanning, `peer` (the AP)
/// as transmitter once known, else the BSSID.
#[must_use]
pub fn addr_cam(v: &Vif, scan_mac: Option<&[u8; 6]>, peer: Option<&[u8; 6]>) -> [u8; 60] {
    let e = CamEntry {
        idx: 0,
        valid: true,
        mac_id: 0,
        tma: *peer.unwrap_or(&v.bssid),
        aid: if v.infra() { v.aid } else { 0 },
        sec: v.sec,
    };
    addr_cam_of(v, scan_mac, &e, true)
}

/// An address CAM entry and what `rtw89_cam_fill_addr_cam_info` takes from
/// its station: index, MAC ID, transmitter address, AID (infrastructure /
/// AP), key slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CamEntry {
    pub idx: u8,
    pub valid: bool,
    pub mac_id: u8,
    pub tma: [u8; 6],
    pub aid: u16,
    pub sec: SecEnts,
}

/// `rtw89_fw_h2c_cam` for entry `e` of the vif (BSSID CAM 0 of the vif,
/// valid while the vif exists: `bssid_valid`).
#[must_use]
pub fn addr_cam_of(
    v: &Vif,
    scan_mac: Option<&[u8; 6]>,
    e: &CamEntry,
    bssid_valid: bool,
) -> [u8; 60] {
    let mut b = [0u8; 60];
    let sma = scan_mac.unwrap_or(&v.mac);
    let tma = &e.tma;
    let by = |a: &[u8; 6], i: usize| u32::from(a[i]);
    put(
        &mut b,
        1,
        enc(u32::from(e.idx), ADDR_CAM_W1_IDX) | enc(ADDR_CAM_ENT_SIZE, ADDR_CAM_W1_LEN),
    );
    put(
        &mut b,
        2,
        enc(u32::from(e.valid), ADDR_CAM_W2_VALID)
            | enc(u32::from(v.net_type), ADDR_CAM_W2_NET_TYPE)
            | enc(RTW89_NO_MSK, ADDR_CAM_W2_MASK_SEL)
            | enc(addr_hash(*sma), ADDR_CAM_W2_SMA_HASH)
            | enc(addr_hash(*tma), ADDR_CAM_W2_TMA_HASH),
    );
    put(
        &mut b,
        4,
        enc(by(sma, 0), ADDR_CAM_W4_SMA0)
            | enc(by(sma, 1), ADDR_CAM_W4_SMA1)
            | enc(by(sma, 2), ADDR_CAM_W4_SMA2)
            | enc(by(sma, 3), ADDR_CAM_W4_SMA3),
    );
    put(
        &mut b,
        5,
        enc(by(sma, 4), ADDR_CAM_W5_SMA4)
            | enc(by(sma, 5), ADDR_CAM_W5_SMA5)
            | enc(by(tma, 0), ADDR_CAM_W5_TMA0)
            | enc(by(tma, 1), ADDR_CAM_W5_TMA1),
    );
    put(
        &mut b,
        6,
        enc(by(tma, 2), ADDR_CAM_W6_TMA2)
            | enc(by(tma, 3), ADDR_CAM_W6_TMA3)
            | enc(by(tma, 4), ADDR_CAM_W6_TMA4)
            | enc(by(tma, 5), ADDR_CAM_W6_TMA5),
    );
    put(
        &mut b,
        8,
        enc(u32::from(v.trigger), ADDR_CAM_W8_TF_TRS) | enc(u32::from(e.mac_id), ADDR_CAM_W8_MACID),
    );
    let aid = enc(u32::from(e.aid) & 0xFFF, ADDR_CAM_W9_AID12);
    let k = &e.sec;
    let keyid = (0..7).fold(0, |w, i| w | u32::from(k.keyid[i] & 3) << (18 + 2 * i));
    put(
        &mut b,
        9,
        aid | enc(RTW89_ADDR_CAM_SEC_NORMAL, ADDR_CAM_W9_SEC_ENT_MODE) | keyid,
    );
    let ent = |i: usize| u32::from(k.ent[i]);
    put(
        &mut b,
        10,
        enc(u32::from(k.valid), ADDR_CAM_W10_SEC_ENT_VALID)
            | enc(ent(0), ADDR_CAM_W10_SEC_ENT0)
            | enc(ent(1), ADDR_CAM_W10_SEC_ENT1)
            | enc(ent(2), ADDR_CAM_W10_SEC_ENT2),
    );
    put(
        &mut b,
        11,
        enc(ent(3), ADDR_CAM_W11_SEC_ENT3)
            | enc(ent(4), ADDR_CAM_W11_SEC_ENT4)
            | enc(ent(5), ADDR_CAM_W11_SEC_ENT5)
            | enc(ent(6), ADDR_CAM_W11_SEC_ENT6),
    );
    // rtw89_cam_fill_bssid_cam_info: all six bytes matched, BSS color 0
    let bs = &v.bssid;
    put(&mut b, 12, enc(BSSID_CAM_ENT_SIZE, ADDR_CAM_W12_BSSID_LEN));
    put(
        &mut b,
        13,
        enc(u32::from(bssid_valid), ADDR_CAM_W13_BSSID_VALID)
            | enc(RTW89_BSSID_MATCH_ALL, ADDR_CAM_W13_BSSID_MASK)
            | enc(by(bs, 0), ADDR_CAM_W13_BSSID_BSSID0)
            | enc(by(bs, 1), ADDR_CAM_W13_BSSID_BSSID1),
    );
    put(
        &mut b,
        14,
        enc(by(bs, 2), ADDR_CAM_W14_BSSID_BSSID2)
            | enc(by(bs, 3), ADDR_CAM_W14_BSSID_BSSID3)
            | enc(by(bs, 4), ADDR_CAM_W14_BSSID_BSSID4)
            | enc(by(bs, 5), ADDR_CAM_W14_BSSID_BSSID5),
    );
    b
}

/// `rtw89_fw_h2c_default_cmac_tbl` (`H2C_FUNC_MAC_CCTLINFO_UD`, 68 bytes:
/// control word, 8 value words, 8 mask words): MAC ID 0 written, TX power
/// mode 0, TX paths, antenna select 0, management queue report on (USB
/// TX reports), no Doppler, no TX power tolerance.
#[must_use]
pub fn default_cmac_tbl(ntx_path: u8) -> [u8; 68] {
    default_cmac_of(ntx_path, 0, false)
}

/// [`default_cmac_tbl`] for `mac_id`; an AP clears DCM (`DATA_DCM`).
#[must_use]
pub fn default_cmac_of(ntx_path: u8, mac_id: u8, ap: bool) -> [u8; 68] {
    let mut b = [0u8; 68];
    let map_b = u32::from(ntx_path == crate::h2creg::RF_AB);
    // SET_CTRL_INFO_MACID, SET_CTRL_INFO_OPERATION
    put(&mut b, 0, 1 << 7 | u32::from(mac_id & 0x7F));
    // SET_CMC_TBL_MGQ_RPT_EN: word 1 bit 21 (+ mask)
    put(&mut b, 1, 1 << 21);
    put(&mut b, 9, 1 << 21);
    // SET_CMC_TBL_TXPWR_MODE: word 5 [11:9]; DATA_DCM bit 12 (AP)
    put(&mut b, 13, 0x7 << 9 | u32::from(ap) << 12);
    // NTX_PATH_EN [19:16], PATH_MAP_A..D [27:20], ANTSEL_A..D [31:28]
    put(&mut b, 6, u32::from(ntx_path & 0xF) << 16 | map_b << 22);
    put(&mut b, 14, 0xFFFF_0000);
    // DOPPLER_CTRL [19:18], TXPWR_TOLERENCE [27:24] of word 7
    put(&mut b, 15, 0x3 << 18 | 0xF << 24);
    b
}

/// `rtw89_mac_vif_init` (from `add_interface`) for a station before
/// association or an access point before `start_ap`.
///
/// # Errors
/// [`RoleError`].
pub async fn vif_init<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    v: &Vif,
) -> Result<(), RoleError<I::Error, O::Error>> {
    port_update(io, v, 0, 0).await?;
    ops::run(io, &TBL_INIT).await?;
    let pause = macid_pause(false);
    let role = role_maintain_of(v, 0, false, RTW89_ROLE_CREATE);
    let join = join_info(v, true);
    let cam = addr_cam(v, None, None);
    let cmac = default_cmac_of(v.ntx_path, 0, v.is_ap());
    let cmds: [(u32, u32, bool, bool, &[u8]); 5] = [
        (CL_FW_OFLD, FUNC_MACID_PAUSE, true, false, &pause),
        (CL_MEDIA_RPT, FUNC_FWROLE_MAINTAIN, false, true, &role),
        (CL_MEDIA_RPT, FUNC_JOININFO, false, true, &join),
        (CL_ADDR_CAM_UPDATE, FUNC_ADDR_CAM_UPD, false, true, &cam),
        (CL_FR_EXCHG, FUNC_CCTLINFO_UD, false, true, &cmac),
    ];
    for (class, func, rack, dack, p) in cmds {
        h2c.send(out, CAT_MAC, class, func, rack, dack, p)
            .await
            .map_err(RoleError::H2c)?;
    }
    Ok(())
}

/// `H2C_CAT_OUTSRC`.
pub(crate) const CAT_OUTSRC: u32 = 0x2;

/// `rtw89_fw_h2c_assoc_cmac_tbl` (`CCTLINFO_UD`): RTS / data fallback off,
/// RTS retry floor `lowest_rate` (CCK 1M on 2.4 GHz), TX count limit by
/// the table, uplink / downlink = station, port 0, no HE padding, BSR
/// format of a non-HE AP. Also sent at disconnection.
#[must_use]
pub fn assoc_cmac_tbl(lowest_rate: u16) -> [u8; 68] {
    assoc_cmac_of(lowest_rate, 0, false, true)
}

/// [`assoc_cmac_tbl`] for `mac_id`: of an AP (`ap`: uplink / downlink 0,
/// DCM cleared), with a station (`sta`: its BSR format; not for the AP's
/// own entry).
#[must_use]
pub fn assoc_cmac_of(lowest_rate: u16, mac_id: u8, ap: bool, sta: bool) -> [u8; 68] {
    let mut b = [0u8; 68];
    put(&mut b, 0, 1 << 7 | u32::from(mac_id & 0x7F));
    // DISRTSFB / DISDATAFB: word 1 bits 25 / 26
    put(&mut b, 1, 1 << 25 | 1 << 26);
    put(&mut b, 9, 1 << 25 | 1 << 26);
    // RTS_RTY_LOWEST_RATE [31:28], RTS_TXCNT_LMT_SEL bit 11 of word 2
    put(&mut b, 2, u32::from(lowest_rate & 0xF) << 28);
    put(&mut b, 10, 0xF << 28 | 1 << 11);
    // DATA_TXCNT_LMT_SEL: word 3 bit 6
    put(&mut b, 11, 1 << 6);
    // MULTI_PORT_ID: word 5 [2:0]; DATA_DCM bit 12 (AP)
    put(&mut b, 13, 0x7 | u32::from(ap) << 12);
    // BSR_QUEUE_SIZE_FORMAT: word 6 bit 13
    put(&mut b, 14, u32::from(sta) << 13);
    // ULDL bit 17 (station 1, AP 0), NOMINAL_PKT_PADDING (20 / 40 / 80)
    // [21:20] [23:22] [31:30] of word 7; PADDING160 [29:28] of word 8
    put(&mut b, 7, u32::from(!ap) << 17);
    put(&mut b, 15, 1 << 17 | 0x3 << 20 | 0x3 << 22 | 0x3 << 30);
    put(&mut b, 16, 0x3 << 28);
    b
}

/// `rtw89_phy_ra_mask_rssi` (`ratr_state` 0): rates dropped at a weak
/// signal; `rssi` in ½ dB + 110.
fn ra_mask_rssi(rssi: u8) -> u64 {
    let rssi = u32::from(rssi >> 1);
    let lv = [30u32, 44, 48, 52, 56, 60, 100]
        .iter()
        .position(|&t| rssi < t + RA_FLOOR_UP_GAP)
        .unwrap_or(0);
    match lv {
        0 => u64::MAX,
        1 => 0xFFFF_FFFF_FFFF_FFF0,
        2 => 0xFFFF_FFFF_FFFF_EFE0,
        3 => 0xFFFF_FFFF_FFFF_CFC0,
        4 => 0xFFFF_FFFF_FFFF_8F80,
        _ => 0xFFFF_FFFF_FFFF_0F00,
    }
}

/// `rtw89_phy_ra_mask_recover`.
fn ra_mask_recover(mask: u64, bak: u64) -> u64 {
    let legacy = u64::from(RA_MASK_CCK_RATES | RA_MASK_OFDM_RATES);
    let mut m = mask;
    if m & !legacy == 0 {
        m |= bak & !legacy;
    }
    if m == 0 {
        m |= bak & legacy;
    }
    m
}

/// `RA_MASK_HT_1SS_RATES` / `RA_MASK_HT_2SS_RATES` (`rtw89_ra_mask_ht_rates`).
const RA_MASK_HT_1SS: u64 = 0xFF << 12;
const RA_MASK_HT_2SS: u64 = 0xFF << 24;
/// HT capability bits (`IEEE80211_HT_CAP_*`).
pub const HT_CAP_LDPC: u16 = 1 << 0;
pub const HT_CAP_SGI_20: u16 = 1 << 5;
pub const HT_CAP_TX_STBC: u16 = 1 << 7;
pub const HT_CAP_RX_STBC: u16 = 0x3 << 8;
/// Bits kept when both sides have them (`ieee80211_ht_cap_ie_to_sta_ht_cap`):
/// LDPC, 20/40, greenfield, short GI 20 / 40, DSSS/CCK in 40 MHz.
const HT_CAP_BOTH: u16 = HT_CAP_LDPC | 1 << 1 | 1 << 4 | HT_CAP_SGI_20 | 1 << 6 | 1 << 12;

/// HT capabilities of a peer as mac80211 keeps them for the station
/// (`ieee80211_ht_cap_ie_to_sta_ht_cap`: intersected with ours).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HtPeer {
    /// HT capability information.
    pub cap: u16,
    /// RX MCS bitmaps of the first two streams.
    pub mcs: [u8; 2],
}

impl HtPeer {
    /// The peer's `cap` / `mcs` intersected with ours: common bits, its RX
    /// STBC when we can send STBC (and the reverse), MCS masks AND-ed.
    #[must_use]
    pub fn of(cap: u16, mcs: [u8; 2], own_cap: u16, own_mcs: [u8; 2]) -> Self {
        let mut c = cap & own_cap & HT_CAP_BOTH;
        if own_cap & HT_CAP_TX_STBC != 0 {
            c |= cap & HT_CAP_RX_STBC;
        }
        if own_cap & HT_CAP_RX_STBC != 0 {
            c |= cap & HT_CAP_TX_STBC;
        }
        Self {
            cap: c,
            mcs: [mcs[0] & own_mcs[0], mcs[1] & own_mcs[1]],
        }
    }

    /// Spatial streams the peer receives (`ieee80211_sta_set_rx_nss`).
    #[must_use]
    pub fn rx_nss(&self) -> u8 {
        let n = self.mcs.iter().filter(|&&m| m != 0).count();
        #[allow(clippy::cast_possible_truncation, reason = "≤ 2")]
        (n.max(1) as u8)
    }
}

/// Our HT capabilities (`rtw89_init_ht_cap`) for `rx_nss` streams: LDPC,
/// 20/40, short GI 20 / 40, TX STBC, RX STBC one stream, DSSS/CCK 40
/// (the 40 MHz bits are dropped on 2.4 GHz by `phy::sta_elems`); A-MPDU
/// up to 64 KiB, no density limit. Without `MAX_AMSDU` (3839 bytes): one
/// RX buffer of the bulk-IN pipe holds the A-MSDU (deviation).
#[must_use]
pub fn ht_caps(rx_nss: u8) -> longfred_80211::phy::PhyCaps {
    let two = rx_nss >= 2;
    longfred_80211::phy::PhyCaps {
        ht_cap: HT_CAP_LDPC | 1 << 1 | HT_CAP_SGI_20 | 1 << 6 | HT_CAP_TX_STBC | 1 << 8 | 1 << 12,
        ampdu: 3,
        ht_mcs: 0xFF,
        ht_mcs2: if two { 0xFF } else { 0 },
        ht_highest: if two { 300 } else { 150 },
        vht_cap: None,
        vht_map: 0,
        vht_highest: 0,
    }
}

/// What rate adaptation knows of a peer: legacy rates (2.4 GHz bitmap in
/// the hardware rate order, as `Bss::rates`) and HT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RaPeer {
    pub rates: u16,
    pub ht: Option<HtPeer>,
}

/// `rtw89_phy_ra_assoc` → `rtw89_fw_h2c_ra` (AX format, 16 bytes) for an
/// AP with legacy rates only, 20 MHz, one stream, average RSSI `rssi`
/// (½ dB + 110; 0 before any frame).
#[must_use]
pub fn ra_legacy(rates: u16, rssi: u8) -> [u8; 16] {
    ra_legacy_of(0, rates, rssi)
}

/// [`ra_legacy`] for the station `mac_id` (a client of our AP).
#[must_use]
pub fn ra_legacy_of(mac_id: u8, rates: u16, rssi: u8) -> [u8; 16] {
    ra_of(mac_id, &RaPeer { rates, ht: None }, 1, rssi, true)
}

/// `rtw89_phy_ra_sta_update` → `rtw89_fw_h2c_ra` for `mac_id` on 2.4 GHz
/// at 20 MHz: modes CCK / OFDM / HT, mask of the legacy rates and the HT
/// MCS of up to `tx_nss` streams (with OFDM 6M and CCK 1M / 5.5M under
/// HT), RSSI mask, short GI 20 / LDPC / STBC from the peer, streams
/// `min(peer RX, tx_nss)`. `assoc` (`rtw89_phy_ra_assoc`): start level
/// from the RSSI and all fields updated; otherwise the track update
/// (`rtw89_phy_ra_update`, mask only follows the RSSI).
#[must_use]
pub fn ra_of(mac_id: u8, p: &RaPeer, tx_nss: u8, rssi: u8, assoc: bool) -> [u8; 16] {
    let mut mode = 0u32;
    let mut bak = u64::from(p.rates);
    let (mut sgi, mut ldpc, mut stbc, mut ss) = (false, false, false, 0u32);
    if let Some(h) = &p.ht {
        mode |= RTW89_RA_MODE_HT;
        bak |= u64::from(h.mcs[1]) << 24 | u64::from(h.mcs[0]) << 12;
        sgi = h.cap & HT_CAP_SGI_20 != 0;
        ldpc = h.cap & HT_CAP_LDPC != 0;
        stbc = h.cap & HT_CAP_RX_STBC != 0;
        ss = u32::from(h.rx_nss().min(tx_nss.max(1)) - 1);
    }
    if p.rates & 0xF != 0 {
        mode |= RTW89_RA_MODE_CCK;
    }
    if p.rates & 0xFF0 != 0 {
        mode |= RTW89_RA_MODE_OFDM;
    }
    let mut mask = bak;
    if mode & RTW89_RA_MODE_HT != 0 {
        let mut m = RA_MASK_HT_1SS;
        if tx_nss >= 2 {
            m |= RA_MASK_HT_2SS;
        }
        if mode & RTW89_RA_MODE_OFDM != 0 {
            m |= u64::from(RA_MASK_SUBOFDM_RATES);
        }
        if mode & RTW89_RA_MODE_CCK != 0 {
            m |= u64::from(RA_MASK_SUBCCK_RATES);
        }
        mask &= m;
    } else if mode & RTW89_RA_MODE_OFDM != 0 {
        mask &= u64::from(RA_MASK_OFDM_RATES | RA_MASK_SUBCCK_RATES);
    }
    if mode != RTW89_RA_MODE_CCK {
        mask &= ra_mask_rssi(rssi);
    }
    // no user rate mask (rtw89_phy_ra_mask_cfg: all)
    let mask = ra_mask_recover(mask, bak);
    let mut w0 = enc(u32::from(mac_id), RTW89_H2C_RA_W0_MACID)
        | enc(mode, RTW89_H2C_RA_W0_MODE)
        | enc(ss, RTW89_H2C_RA_W0_SS_NUM);
    for (on, bit) in [
        (sgi, RTW89_H2C_RA_W0_SGI),
        (ldpc, RTW89_H2C_RA_W0_LDPC),
        (stbc, RTW89_H2C_RA_W0_STBC),
    ] {
        if on {
            w0 |= bit;
        }
    }
    if assoc {
        let lv = match rssi >> 1 {
            41.. => 1,
            21..=40 => 2,
            2..=20 => 3,
            _ => 0,
        };
        w0 |= enc(lv, RTW89_H2C_RA_W0_INIT_RATE_LV) | RTW89_H2C_RA_W0_UPD_ALL;
    }
    let mut b = [0u8; 16];
    put(&mut b, 0, w0);
    #[allow(clippy::cast_possible_truncation, reason = "low / high words")]
    {
        put(&mut b, 1, mask as u32);
        put(&mut b, 2, (mask >> 32) as u32 & RTW89_H2C_RA_W2_RAMASK_HI32);
    }
    b
}

/// [`ra_of`] sent to the firmware (`OUTSRC/RA/MACIDCFG`, no ACK).
///
/// # Errors
/// [`H2cError`].
pub async fn ra_update<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    mac_id: u8,
    p: &RaPeer,
    tx_nss: u8,
    rssi: u8,
) -> Result<(), H2cError<O::Error>> {
    let ra = ra_of(mac_id, p, tx_nss, rssi, false);
    h2c.send(
        out,
        CAT_OUTSRC,
        H2C_CL_OUTSRC_RA,
        H2C_FUNC_OUTSRC_RA_MACIDCFG,
        false,
        false,
        &ra,
    )
    .await
    .map(|_| ())
}

/// `H2C_CL_BA_CAM` / `H2C_FUNC_MAC_BA_CAM`.
const CL_BA_CAM: u32 = 0xC;
const FUNC_BA_CAM: u32 = 0x0;
/// Static BA CAM entries of the 8852B (`bacam_num`).
pub const BA_CAM_NUM: usize = 2;

/// Static receive BA CAM (`cam_info->ba_cam_map`): the TID of each entry.
/// Sessions without an entry still work, the hardware makes dynamic ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BaCam([Option<u8>; BA_CAM_NUM]);

impl BaCam {
    /// `rtw89_core_acquire_sta_ba_entry`: the first free entry; when full,
    /// TID 0 / 5 take over an entry of another TID. An entry the TID holds
    /// already is reused (mac80211 stops a session before restarting it).
    pub fn acquire(&mut self, tid: u8) -> Option<u8> {
        let i = self
            .0
            .iter()
            .position(|e| *e == Some(tid))
            .or_else(|| self.0.iter().position(Option::is_none))
            .or_else(|| {
                if tid != 0 && tid != 5 {
                    return None;
                }
                self.0.iter().position(|e| !matches!(e, Some(0 | 5)))
            })?;
        self.0[i] = Some(tid);
        #[allow(clippy::cast_possible_truncation, reason = "< BA_CAM_NUM")]
        Some(i as u8)
    }

    /// `rtw89_core_release_sta_ba_entry`.
    pub fn release(&mut self, tid: u8) -> Option<u8> {
        let i = self.0.iter().position(|e| *e == Some(tid))?;
        self.0[i] = None;
        #[allow(clippy::cast_possible_truncation, reason = "< BA_CAM_NUM")]
        Some(i as u8)
    }

    /// TIDs holding an entry.
    pub fn tids(&self) -> impl Iterator<Item = u8> + '_ {
        self.0.iter().filter_map(|e| *e)
    }
}

/// `rtw89_fw_h2c_ba_cam` (`RTW89_BACAM_V0`) payload: entry `idx` of
/// `mac_id` invalid, or valid for `(tid, ssn, buf_size)` with the
/// hardware taking the SSN (`INIT_REQ`), 64- or 256-bit bitmap.
#[must_use]
pub fn ba_cam_cmd(mac_id: u8, idx: u8, start: Option<(u8, u16, u16)>) -> [u8; 8] {
    let mut w0 = u32::from(mac_id) << 8 | u32::from(idx & 3) << 2;
    if let Some((tid, ssn, buf)) = start {
        let bmap = if buf > 64 { 4 } else { 0 };
        w0 |= 1 | 1 << 1 | u32::from(tid & 0xF) << 4 | bmap << 16 | u32::from(ssn & 0xFFF) << 20;
    }
    let mut b = [0u8; 8];
    put(&mut b, 0, w0);
    b
}

/// mac80211 `IEEE80211_AMPDU_RX_START` / `_STOP` → `rtw89_fw_h2c_ba_cam`
/// for `tid` of `mac_id` (`start`: SSN and buffer size); no command
/// without a static entry.
///
/// # Errors
/// [`H2cError`].
pub async fn rx_ba<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    cam: &mut BaCam,
    mac_id: u8,
    tid: u8,
    start: Option<(u16, u16)>,
) -> Result<(), H2cError<O::Error>> {
    let idx = if start.is_some() {
        cam.acquire(tid)
    } else {
        cam.release(tid)
    };
    let Some(idx) = idx else { return Ok(()) };
    let cmd = ba_cam_cmd(mac_id, idx, start.map(|(ssn, buf)| (tid, ssn, buf)));
    h2c.send(out, CAT_MAC, CL_BA_CAM, FUNC_BA_CAM, false, true, &cmd)
        .await
        .map(|_| ())
}

/// The BSS of a join (`BSS_CHANGED_BSSID`: BSSID CAM, `rtw89_fw_h2c_cam`
/// info change).
///
/// # Errors
/// [`RoleError::H2c`].
pub async fn set_bssid<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
    bssid: [u8; 6],
) -> Result<(), H2cError<O::Error>> {
    v.bssid = bssid;
    let cam = addr_cam(v, None, None);
    h2c.send(
        out,
        CAT_MAC,
        CL_ADDR_CAM_UPDATE,
        FUNC_ADDR_CAM_UPD,
        false,
        true,
        &cam,
    )
    .await
    .map(|_| ())
}

/// `rtw89_cam_get_sec_key_cmd`: a 128-bit key of type `key_type` into
/// security CAM entry `idx` (offset 0, length 20, no extended key / SPP).
#[must_use]
pub fn sec_cam_cmd(idx: u8, key_type: u8, key: &[u8; 16]) -> [u8; SEC_CMD_LEN] {
    let mut b = [0u8; SEC_CMD_LEN];
    put(&mut b, 0, u32::from(idx) | SEC_CAM_LEN << 16);
    put(&mut b, 1, u32::from(key_type & 0xF));
    b[8..].copy_from_slice(key);
    b
}

/// `rtw89_cam_sec_key_add` for a CCMP key of the station: security CAM
/// entry (`H2C_FUNC_MAC_SEC_UPD`), attached to the address CAM
/// (`rtw89_fw_h2c_cam`, `RTW89_ROLE_INFO_CHANGE`; the 8852B has no DCTL
/// security command). Returns the security CAM entry for the TX
/// descriptor.
///
/// # Errors
/// [`H2cError`].
pub async fn set_key<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
    key: &longfred_80211::sme::Key,
) -> Result<u8, H2cError<O::Error>> {
    use longfred_80211::sme::Key;
    let (pairwise, index, k) = match *key {
        Key::Pairwise(k) => (true, 0, k),
        Key::Group { index, key, .. } => (false, index & 3, key),
    };
    let idx = if pairwise {
        PAIRWISE_SEC_CAM
    } else {
        GROUP_SEC_CAM + index
    };
    let cmd = sec_cam_cmd(idx, SEC_KEY_TYPE_CCMP128, &k);
    h2c.send(out, CAT_MAC, CL_SEC_CAM, FUNC_SEC_UPD, true, false, &cmd)
        .await?;
    v.sec.attach(pairwise, index, idx);
    let peer = v.bssid;
    let cam = addr_cam(v, None, Some(&peer));
    h2c.send(
        out,
        CAT_MAC,
        CL_ADDR_CAM_UPDATE,
        FUNC_ADDR_CAM_UPD,
        false,
        true,
        &cam,
    )
    .await?;
    Ok(idx)
}

/// `rtw89_station_mode_sta_assoc` + `rtw89_core_sta_link_assoc` for a
/// legacy or HT AP: station type mapped to INFRA, association CMAC table,
/// join info (connected), CAM with the AID and the AP as transmitter, rate
/// adaptation ([`ra_of`]). Not sent: beamforming (no VHT / HE) and the
/// beacon filter (beacons supervised by the shared SME); the general
/// packets follow from the runtime ([`crate::ps`]).
///
/// # Errors
/// [`RoleError::H2c`].
pub async fn sta_assoc<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
    aid: u16,
    ap: &RaPeer,
    tx_nss: u8,
) -> Result<(), H2cError<O::Error>> {
    #[allow(clippy::cast_possible_truncation, reason = "2")]
    {
        v.net_type = RTW89_NET_TYPE_INFRA as u8;
    }
    v.aid = aid;
    v.trigger = false;
    // a new link starts without keys
    v.sec = SecEnts::default();
    let cmac = assoc_cmac_tbl(crate::trx::RATE_CCK1);
    let join = join_info(v, false);
    let peer = v.bssid;
    let cam = addr_cam(v, None, Some(&peer));
    // the station average starts at association in rtw89: no RSSI yet
    let ra = ra_of(0, ap, tx_nss, 0, true);
    let cmds: [(u32, u32, u32, bool, &[u8]); 4] = [
        (CAT_MAC, CL_FR_EXCHG, FUNC_CCTLINFO_UD, true, &cmac),
        (CAT_MAC, CL_MEDIA_RPT, FUNC_JOININFO, true, &join),
        (CAT_MAC, CL_ADDR_CAM_UPDATE, FUNC_ADDR_CAM_UPD, true, &cam),
        (
            CAT_OUTSRC,
            H2C_CL_OUTSRC_RA,
            H2C_FUNC_OUTSRC_RA_MACIDCFG,
            false,
            &ra,
        ),
    ];
    for (cat, class, func, dack, p) in cmds {
        h2c.send(out, cat, class, func, false, dack, p).await?;
    }
    Ok(())
}

/// `rtw89_core_sta_link_disconnect` for the AP: beamformee off
/// (`rtw89_mac_bf_disassoc`), station type back to no link, association
/// CMAC table, join info (disconnected), CAM without AID.
///
/// # Errors
/// [`RoleError`].
pub async fn sta_disconnect<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
) -> Result<(), RoleError<I::Error, O::Error>> {
    ops::run(
        io,
        &[Op::Clr32(
            R_AX_BFMEE_RESP_OPTION,
            B_AX_BFMEE_HT_NDPA_EN | B_AX_BFMEE_VHT_NDPA_EN | B_AX_BFMEE_HE_NDPA_EN,
        )],
    )
    .await?;
    #[allow(clippy::cast_possible_truncation, reason = "0")]
    {
        v.net_type = RTW89_NET_TYPE_NO_LINK as u8;
    }
    v.trigger = false;
    // keys removed (`rtw89_cam_sec_key_del` → detach, `rtw89_cam_deinit`)
    v.sec = SecEnts::default();
    let cmac = assoc_cmac_tbl(crate::trx::RATE_CCK1);
    let join = join_info(v, true);
    let peer = v.bssid;
    let cam = addr_cam(v, None, Some(&peer));
    let cmds: [(u32, u32, &[u8]); 3] = [
        (CL_FR_EXCHG, FUNC_CCTLINFO_UD, &cmac),
        (CL_MEDIA_RPT, FUNC_JOININFO, &join),
        (CL_ADDR_CAM_UPDATE, FUNC_ADDR_CAM_UPD, &cam),
    ];
    for (class, func, p) in cmds {
        h2c.send(out, CAT_MAC, class, func, false, true, p)
            .await
            .map_err(RoleError::H2c)?;
    }
    Ok(())
}
