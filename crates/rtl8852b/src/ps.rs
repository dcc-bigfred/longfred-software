//! Leisure power save of the station (plan v1b WX7, rtw89 `ps.c` on USB:
//! `ps_mode` NONE, so no deep power save and no RPWM; firmware 0.29.29.19
//! without `LPS_DACK_BY_C2H_REG` / `BEACON_TRACKING`).
//!
//! - at association the firmware gets its general packets
//!   (`rtw89_fw_h2c_general_pkt`): PS-Poll, Null and `QoS` Null templates by
//!   packet offload, then their IDs; deleted at disconnection
//!   (`rtw89_fw_release_general_pkt_list_vif`). Packet offload is
//!   fire-and-forget here (rtw89 waits for the firmware's C2H);
//! - enter (`__rtw89_enter_lps_link`): coexistence told `FW_CTRL`, then
//!   `LPS_PARM` legacy mode; `rf_ps_info` / `lps_ch_info` are BE only;
//! - leave (`rtw89_leave_lps`): DM set up again (`rtw89_phy_dm_reinit`),
//!   `LPS_PARM` active, wait until the firmware's power bits of the MAC ID
//!   clear (`rtw89_fw_leave_lps_check`), coexistence `WL_ON`
//!   (`digital_pwr_comp` is not for the 8852B, `init_trx_protect` BE only).

use crate::btc::{self, BtcError};
use crate::dm::{self, Dm, DmError};
use crate::fwdl::H2cOut;
use crate::h2c::{H2c, H2cError};
use crate::hci::RegIo;
use crate::role::{CAT_MAC, CL_FW_OFLD, put};

/// `H2C_CL_MAC_PS` / `H2C_FUNC_MAC_LPS_PARM`.
const CL_MAC_PS: u32 = 0x2;
const FUNC_LPS_PARM: u32 = 0x0;
/// `H2C_CL_FW_INFO` / `H2C_FUNC_MAC_GENERAL_PKT`.
const CL_FW_INFO: u32 = 0x0;
const FUNC_GENERAL_PKT: u32 = 0x1;
/// `H2C_FUNC_PACKET_OFLD` (class `H2C_CL_MAC_FW_OFLD`).
const FUNC_PACKET_OFLD: u32 = 0x1;
/// `H2C_GENERAL_PKT_ID_UND`.
const PKT_ID_UND: u8 = 0xFF;
/// `RTW89_PKT_OFLD_OP_ADD` / `_DEL`.
const OFLD_ADD: u32 = 0;
const OFLD_DEL: u32 = 1;
/// `R_AX_PPWRBIT_SETTING` (`mac->ps_status`).
const R_AX_PPWRBIT_SETTING: u32 = 0xCA0C;
/// Leave check: 1 ms steps, 50 ms at most.
const LEAVE_POLLS: u32 = 50;
/// Offloaded templates: PS-Poll, Null, `QoS` Null (IDs 0, 1, 2: nothing
/// else is offloaded, `rtw89_core_acquire_bit_map` takes the first free).
pub const PKT_IDS: [u8; 3] = [0, 1, 2];
/// Longest template (`QoS` Null).
const TEMPLATE_MAX: usize = 26;

/// Failure of a power-save step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsError<E, O> {
    Io(E),
    /// SWSI busy (PTA set-up).
    Busy,
    H2c(H2cError<O>),
}

impl<E, O> From<H2cError<O>> for PsError<E, O> {
    fn from(e: H2cError<O>) -> Self {
        Self::H2c(e)
    }
}

impl<E, O> From<BtcError<E, ()>> for PsError<E, O> {
    fn from(e: BtcError<E, ()>) -> Self {
        match e {
            BtcError::Io(e) => Self::Io(e),
            _ => Self::Busy,
        }
    }
}

impl<E, O> From<DmError<E>> for PsError<E, O> {
    fn from(e: DmError<E>) -> Self {
        match e {
            DmError::Io(e) => Self::Io(e),
            DmError::Busy => Self::Busy,
        }
    }
}

/// `rtw89_fw_h2c_lps_parm` payload: legacy power save (`enter`, last RPWM
/// PS) or active (last RPWM ACTIVE); RLBM 1, smart PS 1, awake interval 1,
/// no U-APSD.
#[must_use]
pub fn lps_parm(mac_id: u8, enter: bool) -> [u8; 8] {
    let (mode, rpwm) = if enter { (1u32, 0x0u32) } else { (0, 0x6) };
    let mut b = [0u8; 8];
    put(
        &mut b,
        0,
        u32::from(mac_id) | mode << 8 | 1 << 16 | 1 << 20 | 1 << 24,
    );
    put(&mut b, 1, rpwm << 8);
    b
}

/// `ieee80211_pspoll_get`: PS-Poll with the AID to the BSSID from `ta`.
#[must_use]
pub fn pspoll(aid: u16, bssid: &[u8; 6], ta: &[u8; 6]) -> [u8; 16] {
    let mut f = [0u8; 16];
    f[0] = 0xA4;
    f[2..4].copy_from_slice(&(aid | 0xC000).to_le_bytes());
    f[4..10].copy_from_slice(bssid);
    f[10..16].copy_from_slice(ta);
    f
}

/// `ieee80211_nullfunc_get`: (`QoS`, TID 7) Null data to the AP; length.
#[must_use]
pub fn null(bssid: &[u8; 6], ta: &[u8; 6], qos: bool) -> ([u8; TEMPLATE_MAX], usize) {
    let mut f = [0u8; TEMPLATE_MAX];
    f[0] = if qos { 0xC8 } else { 0x48 };
    // To-DS
    f[1] = 0x01;
    f[4..10].copy_from_slice(bssid);
    f[10..16].copy_from_slice(ta);
    f[16..22].copy_from_slice(bssid);
    if qos {
        f[24] = 7;
        (f, 26)
    } else {
        (f, 24)
    }
}

/// `rtw89_fw_h2c_general_pkt` payload: no probe response / CTS-to-self.
#[must_use]
pub fn general_pkt(mac_id: u8, ids: [u8; 3]) -> [u8; 6] {
    [mac_id, PKT_ID_UND, ids[0], ids[1], ids[2], PKT_ID_UND]
}

/// `RTW89_SET_FWCMD_PACKET_OFLD_*` header: index, operation, length.
fn ofld_hdr(id: u8, op: u32, len: usize) -> [u8; 4] {
    #[allow(clippy::cast_possible_truncation, reason = "template length")]
    let len = len as u32;
    (u32::from(id) | op << 8 | len << 16).to_le_bytes()
}

/// General packets at association (`rtw89_fw_h2c_general_pkt`): the three
/// templates (`QoS` Null only for a WMM AP, a plain Null otherwise, as
/// `ieee80211_nullfunc_get` does without `sta->wme`), then their IDs.
///
/// # Errors
/// [`H2cError`].
pub async fn general_pkts<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    mac_id: u8,
    aid: u16,
    bssid: &[u8; 6],
    own: &[u8; 6],
    qos: bool,
) -> Result<(), H2cError<O::Error>> {
    let poll = pspoll(aid, bssid, own);
    let (n0, l0) = null(bssid, own, false);
    let (n1, l1) = null(bssid, own, qos);
    for (id, t) in PKT_IDS.into_iter().zip([&poll[..], &n0[..l0], &n1[..l1]]) {
        let mut b = [0u8; 4 + TEMPLATE_MAX];
        b[..4].copy_from_slice(&ofld_hdr(id, OFLD_ADD, t.len()));
        b[4..4 + t.len()].copy_from_slice(t);
        h2c.send(
            out,
            CAT_MAC,
            CL_FW_OFLD,
            FUNC_PACKET_OFLD,
            true,
            true,
            &b[..4 + t.len()],
        )
        .await?;
    }
    let g = general_pkt(mac_id, PKT_IDS);
    h2c.send(out, CAT_MAC, CL_FW_INFO, FUNC_GENERAL_PKT, false, true, &g)
        .await
        .map(|_| ())
}

/// The templates deleted at disconnection.
///
/// # Errors
/// [`H2cError`].
pub async fn general_pkts_del<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
) -> Result<(), H2cError<O::Error>> {
    for id in PKT_IDS {
        let b = ofld_hdr(id, OFLD_DEL, 0);
        h2c.send(out, CAT_MAC, CL_FW_OFLD, FUNC_PACKET_OFLD, true, true, &b)
            .await?;
    }
    Ok(())
}

/// `rtw89_enter_lps` for the station `mac_id`.
///
/// # Errors
/// [`PsError`].
pub async fn enter<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    rfe_type: u8,
    mac_id: u8,
) -> Result<(), PsError<I::Error, O::Error>> {
    btc::radio_state(io, rfe_type, false).await?;
    // psmode legacy: no data ACK (`done_ack = !psmode`)
    h2c.send(
        out,
        CAT_MAC,
        CL_MAC_PS,
        FUNC_LPS_PARM,
        false,
        false,
        &lps_parm(mac_id, true),
    )
    .await?;
    Ok(())
}

/// `rtw89_leave_lps` for the station `mac_id`; `false` when the firmware
/// did not leave within 50 ms (rtw89 only counts it).
///
/// # Errors
/// [`PsError`].
pub async fn leave<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    dm: &mut Dm,
    rfe_type: u8,
    mac_id: u8,
) -> Result<bool, PsError<I::Error, O::Error>> {
    dm::reinit(io, dm).await?;
    h2c.send(
        out,
        CAT_MAC,
        CL_MAC_PS,
        FUNC_LPS_PARM,
        false,
        true,
        &lps_parm(mac_id, false),
    )
    .await?;
    let mask = 0xEu32 << (4 * u32::from(mac_id & 7));
    let mut left = false;
    for _ in 0..LEAVE_POLLS {
        if io.read32(R_AX_PPWRBIT_SETTING).await.map_err(PsError::Io)? & mask == 0 {
            left = true;
            break;
        }
        io.delay_us(1000).await;
    }
    btc::radio_state(io, rfe_type, true).await?;
    Ok(left)
}

/// Traffic level of a 2 s track period (`rtw89_get_traffic_level` with
/// `RTW89_TFC_INTERVAL_2SEC`): fewer than 100 frames idle, otherwise by
/// the EWMA throughput in Mb/s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum TfcLevel {
    #[default]
    Idle,
    UltraLow,
    Low,
    Mid,
    High,
}

/// Unicast traffic of one direction (`rtw89_traffic_stats`): frames and
/// bytes in the current period, throughput average (`DECLARE_EWMA(tp, 10,
/// 2)`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Traffic {
    pub cnt: u32,
    pub bytes: u32,
    ewma: u32,
    pub level: TfcLevel,
}

impl Traffic {
    /// One frame of `len` bytes.
    pub fn count(&mut self, len: usize) {
        self.cnt = self.cnt.saturating_add(1);
        #[allow(clippy::cast_possible_truncation, reason = "saturating below")]
        let len = len.min(u32::MAX as usize) as u32;
        self.bytes = self.bytes.saturating_add(len);
    }

    /// End of a 2 s period (`rtw89_traffic_stats_calc`): bytes → Mb/s
    /// (`>> 18`), EWMA, level; counters cleared.
    pub fn period(&mut self) -> TfcLevel {
        let raw = self.bytes >> 18;
        // ewma_tp: precision 10, weight 1/4, restarts from a zero average
        let v = raw << 10;
        self.ewma = if self.ewma == 0 {
            v
        } else {
            ((self.ewma << 2) - self.ewma + v) >> 2
        };
        let tp = self.ewma >> 10;
        self.level = if self.cnt < 100 {
            TfcLevel::Idle
        } else if tp > 50 {
            TfcLevel::High
        } else if tp > 10 {
            TfcLevel::Mid
        } else if tp > 2 {
            TfcLevel::Low
        } else {
            TfcLevel::UltraLow
        };
        self.cnt = 0;
        self.bytes = 0;
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lps_parm_words() {
        assert_eq!(
            lps_parm(0, true),
            [0x00, 0x01, 0x11, 0x01, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            lps_parm(3, false),
            [0x03, 0x00, 0x11, 0x01, 0x00, 0x06, 0x00, 0x00]
        );
    }

    #[test]
    fn templates() {
        let bssid = [1, 2, 3, 4, 5, 6];
        let ta = [0xA; 6];
        let p = pspoll(5, &bssid, &ta);
        assert_eq!(p[..4], [0xA4, 0x00, 0x05, 0xC0]);
        assert_eq!(p[4..10], bssid);
        let (n, l) = null(&bssid, &ta, false);
        assert_eq!((l, n[0], n[1]), (24, 0x48, 0x01));
        assert_eq!(n[16..22], bssid);
        let (q, l) = null(&bssid, &ta, true);
        assert_eq!((l, q[0], q[24], q[25]), (26, 0xC8, 7, 0));
        assert_eq!(ofld_hdr(2, OFLD_ADD, 26), [2, 0, 26, 0]);
        assert_eq!(ofld_hdr(1, OFLD_DEL, 0), [1, 1, 0, 0]);
        assert_eq!(general_pkt(0, PKT_IDS), [0, 0xFF, 0, 1, 2, 0xFF]);
    }

    #[test]
    fn traffic_levels() {
        let mut t = Traffic::default();
        for _ in 0..99 {
            t.count(1500);
        }
        assert_eq!(t.period(), TfcLevel::Idle);
        // 3000 frames of 1500 B in 2 s: 17 Mb/s
        for _ in 0..3000 {
            t.count(1500);
        }
        assert_eq!(t.period(), TfcLevel::Mid);
        // 200 small frames: the average decays (17 → 12 → 9 Mb/s)
        for _ in 0..200 {
            t.count(100);
        }
        assert_eq!(t.period(), TfcLevel::Mid);
        for _ in 0..200 {
            t.count(100);
        }
        assert_eq!(t.period(), TfcLevel::Low);
        assert_eq!(Traffic::default().period(), TfcLevel::Idle);
    }
}
