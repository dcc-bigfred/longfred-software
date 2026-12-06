//! Soft-AP on port 0 (plan v1b WX6), what mac80211 + rtw89 do for an AP
//! interface:
//!
//! - [`start`]: `change_interface` from the station (`rtw89_mac_vif_deinit`
//!   then `rtw89_mac_vif_init` as AP) and `rtw89_ops_start_ap` (port with
//!   beacon interval / DTIM, CMAC table, firmware role, join info, CAM);
//!   the channel calibration (`rtw89_chip_rfk_channel`) is the caller's
//!   ([`crate::chip::rfk_channel`]);
//! - [`update_beacon`]: `BSS_CHANGED_BEACON` → `rtw89_fw_h2c_update_beacon`
//!   (the firmware sends it and keeps the TIM element);
//! - [`client_add`] / [`client_remove`]: `rtw89_core_sta_link_add` +
//!   `_assoc`, `_disconnect` + `_remove` for a station of our AP (own MAC
//!   ID and address CAM entry);
//! - [`set_key`]: CCMP keys (`rtw89_cam_sec_key_add`), pairwise on the
//!   client's address CAM, group on the AP's.
//!
//! Deviations: fixed slots instead of rtw89's first-free allocation —
//! client `n` (1–[`MAX_CLIENTS`]) has MAC ID `n` and address CAM `n`, its
//! pairwise key security CAM [`client_sec_cam`]`(n)`; group key `i` stays
//! in `GROUP_SEC_CAM + i` as for the station. No stop: the AP lasts until
//! the reset that ends provisioning. No power-save buffering (WX7).

use crate::dmac::enc;
use crate::fwdl::H2cOut;
use crate::h2c::{H2c, H2cError};
use crate::hci::RegIo;
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::role::{
    self, CAT_MAC, CAT_OUTSRC, CL_ADDR_CAM_UPDATE, CL_FR_EXCHG, CL_FW_OFLD, CL_MEDIA_RPT,
    CL_SEC_CAM, CamEntry, FUNC_ADDR_CAM_UPD, FUNC_CCTLINFO_UD, FUNC_FWROLE_MAINTAIN, FUNC_JOININFO,
    FUNC_MACID_PAUSE, FUNC_SEC_UPD, GROUP_SEC_CAM, RoleError, SEC_KEY_TYPE_CCMP128, SecEnts, Vif,
};
use crate::trx::{MGMT_HW_SEQ_MODE, MGMT_HW_SSN_SEL, RATE_CCK1};
use longfred_80211::mgmt::BEACON_MAX;
use longfred_80211::softap::ApKey;

/// Clients at once (MAC IDs 1..=4).
pub const MAX_CLIENTS: u8 = 4;
/// `struct rtw89_h2c_bcn_upd` (AX): three words before the beacon.
pub const BCN_UPD_HDR: usize = 12;
/// Largest beacon command.
pub const BCN_CMD_MAX: usize = BCN_UPD_HDR + BEACON_MAX;
/// `H2C_FUNC_MAC_BCN_UPD`.
const FUNC_BCN_UPD: u32 = H2C_FUNC_MAC_BCN_UPD;
/// Header of a beacon (`ieee80211_hdrlen` of a management frame) and the
/// fixed fields before its elements.
const MGMT_HDR: usize = 24;
const BEACON_FIXED: usize = 12;

/// Security CAM entry of client `mac_id`'s pairwise key (after the group
/// keys 1–3 + `GROUP_SEC_CAM`).
#[must_use]
pub const fn client_sec_cam(mac_id: u8) -> u8 {
    4 + mac_id
}

/// A station of our AP as the hardware knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Client {
    pub mac: [u8; 6],
    pub mac_id: u8,
    pub aid: u16,
    pub sec: SecEnts,
}

impl Client {
    fn cam(&self, valid: bool) -> CamEntry {
        CamEntry {
            idx: self.mac_id,
            valid,
            mac_id: self.mac_id,
            tma: self.mac,
            aid: self.aid,
            sec: if valid { self.sec } else { SecEnts::default() },
        }
    }
}

/// `(category, class, function, rack, dack, payload)` sent in order.
type Cmd<'a> = (u32, u32, u32, bool, bool, &'a [u8]);

async fn send_all<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    cmds: &[Cmd<'_>],
) -> Result<(), H2cError<O::Error>> {
    for &(cat, class, func, rack, dack, p) in cmds {
        h2c.send(out, cat, class, func, rack, dack, p).await?;
    }
    Ok(())
}

/// The AP's own address CAM entry (index 0, MAC ID 0, transmitter = BSSID
/// = own address, group keys attached).
fn own_cam(v: &Vif, valid: bool) -> [u8; 60] {
    let e = CamEntry {
        idx: 0,
        valid,
        mac_id: 0,
        tma: v.bssid,
        aid: 0,
        sec: if valid { v.sec } else { SecEnts::default() },
    };
    role::addr_cam_of(v, None, &e, valid)
}

/// Station → AP on port 0 and `rtw89_ops_start_ap` with beacon interval
/// `beacon_int` and `dtim`; `v` becomes the AP.
///
/// # Errors
/// [`RoleError`].
pub async fn start<I: RegIo, O: H2cOut>(
    io: &mut I,
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
    beacon_int: u16,
    dtim: u8,
) -> Result<(), RoleError<I::Error, O::Error>> {
    // rtw89_mac_vif_deinit: role removed, CAM entries invalid
    let remove = role::role_maintain_of(v, 0, false, RTW89_ROLE_REMOVE);
    let gone = role::addr_cam_of(
        v,
        None,
        &CamEntry {
            idx: 0,
            valid: false,
            mac_id: 0,
            tma: v.bssid,
            aid: 0,
            sec: SecEnts::default(),
        },
        false,
    );
    send_all(
        out,
        h2c,
        &[
            (
                CAT_MAC,
                CL_MEDIA_RPT,
                FUNC_FWROLE_MAINTAIN,
                false,
                true,
                &remove,
            ),
            (
                CAT_MAC,
                CL_ADDR_CAM_UPDATE,
                FUNC_ADDR_CAM_UPD,
                false,
                true,
                &gone,
            ),
        ],
    )
    .await
    .map_err(RoleError::H2c)?;
    *v = Vif::ap(v.mac, v.ntx_path);
    role::vif_init(io, out, h2c, v).await?;
    // rtw89_ops_start_ap
    role::port_update(io, v, beacon_int, dtim).await?;
    let cmac = role::assoc_cmac_of(RATE_CCK1, 0, true, false);
    let change = role::role_maintain_of(v, 0, false, RTW89_ROLE_TYPE_CHANGE);
    let join = role::join_info_of(v, 0, false, true);
    let cam = own_cam(v, true);
    send_all(
        out,
        h2c,
        &[
            (CAT_MAC, CL_FR_EXCHG, FUNC_CCTLINFO_UD, false, true, &cmac),
            (
                CAT_MAC,
                CL_MEDIA_RPT,
                FUNC_FWROLE_MAINTAIN,
                false,
                true,
                &change,
            ),
            (CAT_MAC, CL_MEDIA_RPT, FUNC_JOININFO, false, true, &join),
            (
                CAT_MAC,
                CL_ADDR_CAM_UPDATE,
                FUNC_ADDR_CAM_UPD,
                false,
                true,
                &cam,
            ),
        ],
    )
    .await
    .map_err(RoleError::H2c)
}

/// Offset of the TIM element in a beacon (`tim_offset` of
/// `ieee80211_beacon_get_tim`).
#[must_use]
pub fn tim_offset(beacon: &[u8]) -> Option<usize> {
    let mut i = MGMT_HDR + BEACON_FIXED;
    while let (Some(&id), Some(&len)) = (beacon.get(i), beacon.get(i + 1)) {
        if id == 5 {
            return Some(i);
        }
        i += 2 + usize::from(len);
    }
    None
}

/// `rtw89_fw_h2c_update_beacon` payload for port 0 / MAC ID 0 on 2.4 GHz
/// (CCK 1M, hardware sequence numbers) into `out`; its length. The group
/// IE offset is the TIM's from the frame body, flagged valid by bit 7
/// (rtw89 takes the header length of the skb instead of the frame: 24
/// either way for a beacon).
#[must_use]
pub fn beacon_cmd(beacon: &[u8], out: &mut [u8; BCN_CMD_MAX]) -> usize {
    let n = beacon.len().min(BEACON_MAX);
    let tim = tim_offset(beacon).map_or(0, |t| t.saturating_sub(MGMT_HDR) & 0x7F);
    #[allow(clippy::cast_possible_truncation, reason = "< 128")]
    let grp = (tim as u32) | 1 << 7;
    let w0 = enc(0, RTW89_H2C_BCN_UPD_W0_PORT)
        | enc(0, RTW89_H2C_BCN_UPD_W0_MBSSID)
        | enc(0, RTW89_H2C_BCN_UPD_W0_BAND)
        | enc(grp, RTW89_H2C_BCN_UPD_W0_GRP_IE_OFST);
    let w1 = enc(0, RTW89_H2C_BCN_UPD_W1_MACID)
        | enc(u32::from(MGMT_HW_SSN_SEL), RTW89_H2C_BCN_UPD_W1_SSN_SEL)
        | enc(u32::from(MGMT_HW_SEQ_MODE), RTW89_H2C_BCN_UPD_W1_SSN_MODE)
        | enc(u32::from(RATE_CCK1), RTW89_H2C_BCN_UPD_W1_RATE);
    role::put(out, 0, w0);
    role::put(out, 1, w1);
    role::put(out, 2, 0);
    out[BCN_UPD_HDR..BCN_UPD_HDR + n].copy_from_slice(&beacon[..n]);
    BCN_UPD_HDR + n
}

/// The beacon to the firmware.
///
/// # Errors
/// [`H2cError`].
pub async fn update_beacon<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    beacon: &[u8],
) -> Result<(), H2cError<O::Error>> {
    let mut b = [0u8; BCN_CMD_MAX];
    let n = beacon_cmd(beacon, &mut b);
    h2c.send(
        out,
        CAT_MAC,
        CL_FR_EXCHG,
        FUNC_BCN_UPD,
        false,
        true,
        &b[..n],
    )
    .await
    .map(|_| ())
}

/// A client associated (`rtw89_core_sta_link_add` + `_assoc` in AP mode):
/// MAC ID un-paused, firmware role, CMAC tables, join info, address CAM,
/// rate adaptation from its legacy `rates`.
///
/// # Errors
/// [`H2cError`].
pub async fn client_add<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &Vif,
    c: &Client,
    rates: u16,
) -> Result<(), H2cError<O::Error>> {
    let id = c.mac_id;
    let pause = role::macid_pause_of(id, false);
    let create = role::role_maintain_of(v, id, true, RTW89_ROLE_CREATE);
    let default = role::default_cmac_of(v.ntx_path, id, true);
    let assoc = role::assoc_cmac_of(RATE_CCK1, id, true, true);
    let join = role::join_info_of(v, id, true, false);
    let cam = role::addr_cam_of(v, None, &c.cam(true), true);
    let ra = role::ra_legacy_of(id, rates, 0);
    send_all(
        out,
        h2c,
        &[
            (CAT_MAC, CL_FW_OFLD, FUNC_MACID_PAUSE, true, false, &pause),
            (
                CAT_MAC,
                CL_MEDIA_RPT,
                FUNC_FWROLE_MAINTAIN,
                false,
                true,
                &create,
            ),
            (
                CAT_MAC,
                CL_FR_EXCHG,
                FUNC_CCTLINFO_UD,
                false,
                true,
                &default,
            ),
            (CAT_MAC, CL_FR_EXCHG, FUNC_CCTLINFO_UD, false, true, &assoc),
            (CAT_MAC, CL_MEDIA_RPT, FUNC_JOININFO, false, true, &join),
            (
                CAT_MAC,
                CL_ADDR_CAM_UPDATE,
                FUNC_ADDR_CAM_UPD,
                false,
                true,
                &cam,
            ),
            (
                CAT_OUTSRC,
                H2C_CL_OUTSRC_RA,
                H2C_FUNC_OUTSRC_RA_MACIDCFG,
                false,
                false,
                &ra,
            ),
        ],
    )
    .await
}

/// A client gone (`rtw89_core_sta_link_disconnect` + `_remove`): CMAC
/// table, join info (no link), address CAM invalid, role removed.
///
/// # Errors
/// [`H2cError`].
pub async fn client_remove<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &Vif,
    c: &Client,
) -> Result<(), H2cError<O::Error>> {
    let id = c.mac_id;
    let assoc = role::assoc_cmac_of(RATE_CCK1, id, true, true);
    let join = role::join_info_of(v, id, true, true);
    let cam = role::addr_cam_of(v, None, &c.cam(false), true);
    let remove = role::role_maintain_of(v, id, true, RTW89_ROLE_REMOVE);
    send_all(
        out,
        h2c,
        &[
            (CAT_MAC, CL_FR_EXCHG, FUNC_CCTLINFO_UD, false, true, &assoc),
            (CAT_MAC, CL_MEDIA_RPT, FUNC_JOININFO, false, true, &join),
            (
                CAT_MAC,
                CL_ADDR_CAM_UPDATE,
                FUNC_ADDR_CAM_UPD,
                false,
                true,
                &cam,
            ),
            (
                CAT_MAC,
                CL_MEDIA_RPT,
                FUNC_FWROLE_MAINTAIN,
                false,
                true,
                &remove,
            ),
        ],
    )
    .await
}

/// A CCMP key of the AP: pairwise of `client` (attached to its address
/// CAM) or group (attached to the AP's). Returns the security CAM entry
/// for the TX descriptor.
///
/// # Errors
/// [`H2cError`].
pub async fn set_key<O: H2cOut>(
    out: &mut O,
    h2c: &mut H2c,
    v: &mut Vif,
    client: Option<&mut Client>,
    key: &ApKey,
) -> Result<u8, H2cError<O::Error>> {
    let (idx, k) = match (*key, &client) {
        (ApKey::Pairwise { tk, .. }, Some(c)) => (client_sec_cam(c.mac_id), tk),
        (ApKey::Group { index, key }, _) => (GROUP_SEC_CAM + (index & 3), key),
        (ApKey::Pairwise { .. }, None) => return Ok(0),
    };
    let cmd = role::sec_cam_cmd(idx, SEC_KEY_TYPE_CCMP128, &k);
    h2c.send(out, CAT_MAC, CL_SEC_CAM, FUNC_SEC_UPD, true, false, &cmd)
        .await?;
    let cam = match (*key, client) {
        (ApKey::Pairwise { .. }, Some(c)) => {
            c.sec.attach(true, 0, idx);
            role::addr_cam_of(v, None, &c.cam(true), true)
        }
        (ApKey::Group { index, .. }, _) => {
            v.sec.attach(false, index & 3, idx);
            own_cam(v, true)
        }
        (ApKey::Pairwise { .. }, None) => return Ok(0),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn word(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
    }

    #[test]
    fn tim_is_found_after_the_fixed_fields() {
        let mut b = [0u8; 60];
        b[0] = 0x80;
        // SSID "ab", rates (1), DS (ch 6), TIM
        b[36..40].copy_from_slice(&[0, 2, b'a', b'b']);
        b[40..43].copy_from_slice(&[1, 1, 0x82]);
        b[43..46].copy_from_slice(&[3, 1, 6]);
        b[46..52].copy_from_slice(&[5, 4, 0, 2, 0, 0]);
        assert_eq!(tim_offset(&b[..52]), Some(46));
        assert_eq!(tim_offset(&b[..46]), None);
    }

    #[test]
    fn beacon_command_header() {
        let mut beacon = [0u8; 52];
        beacon[36..38].copy_from_slice(&[0, 0]);
        beacon[38..44].copy_from_slice(&[5, 4, 0, 2, 0, 0]);
        let mut out = [0u8; BCN_CMD_MAX];
        let n = beacon_cmd(&beacon, &mut out);
        assert_eq!(n, 12 + 52);
        // grp_ie_ofst = (38 − 24) | BIT(7) in [31:24]
        assert_eq!(word(&out, 0), (14 | 0x80) << 24);
        // SSN_SEL 1 << 8, SSN_MODE 1 << 10, rate CCK1
        assert_eq!(word(&out, 1), 0x0500);
        assert_eq!(word(&out, 2), 0);
        assert_eq!(&out[12..n], &beacon[..]);
    }
}
