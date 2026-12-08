//! Station-mode runtime messages (`rwnx_open`, `rwnx_send_scanu_req`,
//! `rwnx_send_sm_connect_req`, key and port control) in the parameter layout
//! of `aic8800_fdrv`, plus parsers for the indications they trigger.
//! Offsets and sizes come from the C compiler (`lmac_msg.h`).

use crate::dongle::{BootError, Dbg, Dongle};
use crate::frame::task;
use crate::lmac::CHANNELS_2G4;
use crate::msg_ids as m;

pub const MM_START_LEN: usize = 72;
pub const MM_SET_COEX_LEN: usize = 16;
pub const MM_ADD_IF_LEN: usize = 10;
pub const SCANU_START_LEN: usize = 376;
pub const SM_CONNECT_LEN: usize = 320;
pub const MM_KEY_ADD_LEN: usize = 44;
pub const SM_DISCONNECT_LEN: usize = 4;

/// `MM_STA` / `MM_AP` interface types.
pub const MM_STA: u8 = 0;
pub const MM_AP: u8 = 2;
/// `MM_PS_MODE_*`.
pub const PS_OFF: u8 = 0;
pub const PS_ON: u8 = 1;
pub const PS_ON_DYN: u8 = 2;
/// `MAC_CIPHER_*`.
pub const CIPHER_TKIP: u8 = 1;
pub const CIPHER_CCMP: u8 = 2;
pub const CIPHER_BIP_CMAC_128: u8 = 5;
/// `mac_connection_flags`.
pub const CONTROL_PORT_HOST: u32 = 1 << 0;
pub const CONTROL_PORT_NO_ENC: u32 = 1 << 1;
pub const DISABLE_HT: u32 = 1 << 2;
pub const WPA_WPA2_IN_USE: u32 = 1 << 3;
pub const MFP_IN_USE: u32 = 1 << 4;
pub const REASSOCIATION: u32 = 1 << 5;
/// 802.11 authentication algorithms (`WLAN_AUTH_*`).
pub const AUTH_OPEN: u8 = 0;
pub const AUTH_FT: u8 = 2;
pub const AUTH_SAE: u8 = 3;
/// RX gain written after `MM_START` on DC/DW (`rwnx_open`).
pub const RX_GAIN_ADDR: u32 = 0x4033_B300;
pub const RX_GAIN: u32 = 0x0E;
/// Station index for group (default) keys.
pub const STA_IDX_GROUP: u8 = 0xFF;

fn zeroed(out: &mut [u8], len: usize) -> Option<&mut [u8]> {
    let o = out.get_mut(..len)?;
    o.fill(0);
    Some(o)
}

/// `mm_start_req`: `phy_cfg` all zero (the driver's `rwnx_set_rf_params` is
/// compiled out), `uapsd_timeout` 300 ms, `lp_clk_accuracy` 20 ppm.
#[must_use]
pub fn mm_start(out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, MM_START_LEN)?;
    o[64..68].copy_from_slice(&300u32.to_le_bytes());
    o[68..70].copy_from_slice(&20u16.to_le_bytes());
    Some(MM_START_LEN)
}

/// `mm_set_coex_req` as `rwnx_send_coex_req(hw, 0, 1)` (`CONFIG_COEX`).
#[must_use]
pub fn mm_set_coex(out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, MM_SET_COEX_LEN)?;
    o[..5].copy_from_slice(&[1, 0, 1, 0, 0]);
    Some(MM_SET_COEX_LEN)
}

/// `mm_add_if_req {type, addr, p2p}`.
#[must_use]
pub fn mm_add_if(kind: u8, mac: &[u8; 6], out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, MM_ADD_IF_LEN)?;
    o[0] = kind;
    o[2..8].copy_from_slice(mac);
    Some(MM_ADD_IF_LEN)
}

/// `scanu_start_req` over the 2.4 GHz channels (`tx_power` = regulatory max,
/// 20 dBm in domain "00"), wildcard BSSID, optional directed SSID.
#[must_use]
pub fn scanu_start(vif_idx: u8, ssid: Option<&[u8]>, out: &mut [u8]) -> Option<usize> {
    scanu_start_on(vif_idx, ssid, &[], out)
}

/// [`scanu_start`] over the 2.4 GHz `channels` only (channel numbers; empty
/// or none of them valid: all channels): the known channels of a network.
#[must_use]
pub fn scanu_start_on(
    vif_idx: u8,
    ssid: Option<&[u8]>,
    channels: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let o = zeroed(out, SCANU_START_LEN)?;
    let listed = |i: usize| u8::try_from(i + 1).is_ok_and(|c| channels.contains(&c));
    let any = (0..CHANNELS_2G4.len()).any(listed);
    let mut n = 0;
    for (i, f) in CHANNELS_2G4.iter().enumerate() {
        if any && !listed(i) {
            continue;
        }
        let e = o.get_mut(n * 6..n * 6 + 6)?;
        e[0..2].copy_from_slice(&f.to_le_bytes());
        e[4] = 20;
        n += 1;
    }
    let mut ssid_cnt = 0;
    if let Some(s) = ssid {
        if s.len() > 32 {
            return None;
        }
        o[252] = u8::try_from(s.len()).ok()?;
        o[253..253 + s.len()].copy_from_slice(s);
        ssid_cnt = 1;
    }
    o[352..358].fill(0xFF);
    o[366] = vif_idx;
    o[367] = u8::try_from(n).ok()?;
    o[368] = ssid_cnt;
    Some(SCANU_START_LEN)
}

/// Parameters of a station connection (`cfg80211_connect_params` subset).
#[derive(Clone, Copy, Debug)]
pub struct Connect<'a> {
    pub vif_idx: u8,
    pub ssid: &'a [u8],
    /// `None` → wildcard (driver uses broadcast).
    pub bssid: Option<[u8; 6]>,
    /// Channel frequency, `None` → any (`0xFFFF`).
    pub freq: Option<u16>,
    /// `mac_connection_flags` (`CONTROL_PORT_HOST | WPA_WPA2_IN_USE` for WPA2-PSK
    /// with the host supplicant).
    pub flags: u32,
    pub auth_type: u8,
    /// Association request IEs (RSN IE …), ≤ 256 bytes.
    pub ies: &'a [u8],
}

/// `sm_connect_req`. EAPOL control port ethertype `0x888E` (network order),
/// listen interval 0, wait for BC/MC, U-APSD on `AC_VO` (driver defaults).
#[must_use]
pub fn sm_connect(c: &Connect<'_>, out: &mut [u8]) -> Option<usize> {
    if c.ssid.len() > 32 || c.ies.len() > 256 {
        return None;
    }
    let o = zeroed(out, SM_CONNECT_LEN)?;
    o[0] = u8::try_from(c.ssid.len()).ok()?;
    o[1..=c.ssid.len()].copy_from_slice(c.ssid);
    o[34..40].copy_from_slice(&c.bssid.unwrap_or([0xFF; 6]));
    match c.freq {
        Some(f) => o[40..42].copy_from_slice(&f.to_le_bytes()),
        None => o[40..42].copy_from_slice(&0xFFFFu16.to_le_bytes()),
    }
    o[48..52].copy_from_slice(&c.flags.to_le_bytes());
    if c.flags & CONTROL_PORT_HOST != 0 {
        o[52..54].copy_from_slice(&[0x88, 0x8E]);
    }
    o[54..56].copy_from_slice(&u16::try_from(c.ies.len()).ok()?.to_le_bytes());
    o[59] = c.auth_type;
    o[60] = 1; // IEEE80211_WMM_IE_STA_QOSINFO_AC_VO
    o[61] = c.vif_idx;
    o[64..64 + c.ies.len()].copy_from_slice(c.ies);
    Some(SM_CONNECT_LEN)
}

/// `mm_key_add_req`. Pairwise: `sta_idx` of the AP; group: `STA_IDX_GROUP` and
/// `key_idx`.
#[must_use]
pub fn mm_key_add(
    vif_idx: u8,
    sta_idx: u8,
    pairwise: bool,
    key: &[u8],
    key_idx: u8,
    cipher: u8,
    out: &mut [u8],
) -> Option<usize> {
    if key.len() > 32 {
        return None;
    }
    let o = zeroed(out, MM_KEY_ADD_LEN)?;
    o[0] = if sta_idx == STA_IDX_GROUP { key_idx } else { 0 };
    o[1] = sta_idx;
    o[4] = u8::try_from(key.len()).ok()?;
    o[8..8 + key.len()].copy_from_slice(key);
    o[40] = cipher;
    o[41] = vif_idx;
    o[43] = u8::from(pairwise);
    Some(MM_KEY_ADD_LEN)
}

/// `me_set_control_port_req {sta_idx, control_port_open}`.
#[must_use]
pub fn me_set_control_port(sta_idx: u8, open: bool) -> [u8; 2] {
    [sta_idx, u8::from(open)]
}

/// `sm_disconnect_req {reason_code, vif_idx}` (3 = deauth leaving).
#[must_use]
pub fn sm_disconnect(vif_idx: u8, reason: u16) -> [u8; SM_DISCONNECT_LEN] {
    let r = reason.to_le_bytes();
    [r[0], r[1], vif_idx, 0]
}

/// `sm_external_auth_required_rsp`: `vif_idx`, status (802.11 status code,
/// 0 = SAE done; `u16` at offset 2).
#[must_use]
pub fn external_auth_rsp(vif_idx: u8, status: u16) -> [u8; 4] {
    let s = status.to_le_bytes();
    [vif_idx, 0, s[0], s[1]]
}

/// `scanu_result_ind`: received beacon / probe response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanResult<'a> {
    pub center_freq: u16,
    pub rssi: i8,
    /// The 802.11 management frame.
    pub frame: &'a [u8],
}

impl<'a> ScanResult<'a> {
    #[must_use]
    pub fn parse(p: &'a [u8]) -> Option<Self> {
        let len = usize::from(u16::from_le_bytes(p.get(0..2)?.try_into().ok()?));
        Some(Self {
            center_freq: u16::from_le_bytes(p.get(4..6)?.try_into().ok()?),
            rssi: i8::from_le_bytes([*p.get(9)?]),
            frame: p.get(12..12 + len)?,
        })
    }

    /// BSSID (address 3) of the beacon / probe response.
    #[must_use]
    pub fn bssid(&self) -> Option<[u8; 6]> {
        self.frame.get(16..22)?.try_into().ok()
    }

    /// Information elements after the fixed beacon fields.
    #[must_use]
    pub fn ies(&self) -> &'a [u8] {
        self.frame.get(36..).unwrap_or(&[])
    }

    /// SSID element.
    #[must_use]
    pub fn ssid(&self) -> Option<&'a [u8]> {
        let mut ies = self.ies();
        while ies.len() >= 2 {
            let (id, len) = (ies[0], usize::from(ies[1]));
            let body = ies.get(2..2 + len)?;
            if id == 0 {
                return Some(body);
            }
            ies = &ies[2 + len..];
        }
        None
    }
}

/// `sm_connect_ind` essentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectInd {
    /// 0 = success (802.11 status code).
    pub status_code: u16,
    pub bssid: [u8; 6],
    pub roamed: bool,
    pub vif_idx: u8,
    /// Station index of the AP (pairwise key, control port).
    pub ap_idx: u8,
    pub center_freq: u16,
}

impl ConnectInd {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        Some(Self {
            status_code: u16::from_le_bytes(p.get(0..2)?.try_into().ok()?),
            bssid: p.get(2..8)?.try_into().ok()?,
            roamed: *p.get(8)? != 0,
            vif_idx: *p.get(9)?,
            ap_idx: *p.get(10)?,
            center_freq: u16::from_le_bytes(p.get(824..826)?.try_into().ok()?),
        })
    }
}

/// `mm_cfg_rssi_req {vif_index, rssi_thold, rssi_hyst}` (CQM RSSI monitor):
/// the firmware sends `MM_RSSI_STATUS_IND` when the RSSI crosses the threshold.
#[must_use]
pub fn mm_cfg_rssi(vif_idx: u8, threshold: i8, hysteresis: u8) -> [u8; 3] {
    [vif_idx, threshold.to_le_bytes()[0], hysteresis]
}

/// `mm_rssi_status_ind {vif_index, rssi_status, rssi}`; `low` = below the
/// threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RssiStatusInd {
    pub vif_idx: u8,
    pub low: bool,
    pub rssi: i8,
}

impl RssiStatusInd {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        Some(Self {
            vif_idx: *p.first()?,
            low: *p.get(1)? != 0,
            rssi: i8::from_le_bytes([*p.get(2)?]),
        })
    }
}

/// `sm_disconnect_ind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisconnectInd {
    pub reason_code: u16,
    pub vif_idx: u8,
    pub ft_over_ds: bool,
    pub reassoc: bool,
}

impl DisconnectInd {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        Some(Self {
            reason_code: u16::from_le_bytes(p.get(0..2)?.try_into().ok()?),
            vif_idx: *p.get(2)?,
            ft_over_ds: *p.get(3)? != 0,
            reassoc: *p.get(4)? != 0,
        })
    }
}

/// `sm_external_auth_required_ind` (WPA3-SAE done by the host).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalAuthInd {
    pub vif_idx: u8,
    pub bssid: [u8; 6],
    pub akm: u32,
}

impl ExternalAuthInd {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        Some(Self {
            vif_idx: *p.first()?,
            bssid: p.get(34..40)?.try_into().ok()?,
            akm: u32::from_le_bytes(p.get(40..44)?.try_into().ok()?),
        })
    }
}

/// Bring up a station interface as `rwnx_open` does on DC/DW: `MM_START`,
/// RX gain, `MM_SET_COEX`, `MM_ADD_IF`. Returns the VIF index.
pub async fn open_sta<D: Dongle>(
    dongle: &mut D,
    mac: &[u8; 6],
) -> Result<u8, BootError<D::Error, ()>> {
    open_iface(dongle, mac, MM_STA).await
}

/// As [`open_sta`] for any interface type ([`MM_STA`], [`MM_AP`]).
pub async fn open_iface<D: Dongle>(
    dongle: &mut D,
    mac: &[u8; 6],
    kind: u8,
) -> Result<u8, BootError<D::Error, ()>> {
    let mut p = [0u8; MM_START_LEN];
    let mut out = [0u8; 16];
    let n = mm_start(&mut p).unwrap_or(0);
    dongle
        .request(
            m::MM_START_REQ,
            task::MM,
            &p[..n],
            m::MM_START_CFM,
            &mut out,
        )
        .await
        .map_err(BootError::Dongle)?;
    Dbg {
        dongle: &mut *dongle,
    }
    .mask_write::<()>(RX_GAIN_ADDR, 0xFF, RX_GAIN)
    .await?;
    let n = mm_set_coex(&mut p).unwrap_or(0);
    dongle
        .request(
            m::MM_SET_COEX_REQ,
            task::MM,
            &p[..n],
            m::MM_SET_COEX_CFM,
            &mut out,
        )
        .await
        .map_err(BootError::Dongle)?;
    let n = mm_add_if(kind, mac, &mut p).unwrap_or(0);
    let r = dongle
        .request(
            m::MM_ADD_IF_REQ,
            task::MM,
            &p[..n],
            m::MM_ADD_IF_CFM,
            &mut out,
        )
        .await
        .map_err(BootError::Dongle)?;
    match out.get(..r) {
        Some([0, inst, ..]) => Ok(*inst),
        _ => Err(BootError::BadConfirm(m::MM_ADD_IF_CFM)),
    }
}
