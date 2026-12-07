//! Soft-AP frames and messages (plan v1b D23, W6), sans-IO. The FullMAC
//! firmware beacons by itself but leaves the AP SME to the host (the Linux
//! driver does not set `WIPHY_FLAG_HAVE_AP_SME`; hostapd answers probe,
//! authentication and association requests through `mgmt_tx` and adds the
//! station with `ME_STA_ADD_REQ`). Layouts from the C compiler
//! (`lmac_msg.h`, fdrv build flags):
//!
//! - `apm_set_bcn_ie_req` 516 B: `vif_idx`, `bcn_ie_len` u16 @2, `bcn_ie[512]` @4;
//! - `apm_start_req` 52 B: `basic_rates` @0 (`mac_rateset`, 13 B), `chan` @14
//!   (`freq` u16, `band`, `flags`, `tx_power`), `center_freq1` @20,
//!   `center_freq2` @24, `ch_width` @28, `bcn_addr` @32, `bcn_len` @36,
//!   `tim_oft` @38, `bcn_int` @40, `flags` @44, `ctrl_port_ethertype` @48,
//!   `tim_len` @50, `vif_idx` @51;
//! - `apm_start_cfm` 4 B: `status`, `vif_idx`, `ch_idx`, `bcmc_idx`;
//! - `me_sta_add_req` 136 B: `mac_addr` @0, `rate_set` @6, `ht_cap` @20,
//!   `flags` @120, `aid` @124, `vif_idx` @129;
//! - `me_sta_add_cfm` 4 B: `sta_idx`, `status`, `pm_state`;
//! - `me_sta_del_req` 2 B: `sta_idx`, `tdls_sta`.
//!
//! Frames themselves (beacon, responses, parser) are in
//! [`longfred_80211::mgmt`], re-exported here.

pub use longfred_80211::mgmt::*;

use crate::sta::{CONTROL_PORT_HOST, WPA_WPA2_IN_USE};

pub const APM_SET_BEACON_IE_LEN: usize = 516;
pub const APM_START_LEN: usize = 52;
pub const ME_STA_ADD_LEN: usize = 136;

fn zeroed(out: &mut [u8], len: usize) -> Option<&mut [u8]> {
    let o = out.get_mut(..len)?;
    o.fill(0);
    Some(o)
}

/// `APM_SET_BEACON_IE_REQ` parameters.
#[must_use]
pub fn apm_set_beacon_ie(vif_idx: u8, beacon: &[u8], out: &mut [u8]) -> Option<usize> {
    if beacon.len() > BEACON_MAX {
        return None;
    }
    let o = zeroed(out, APM_SET_BEACON_IE_LEN)?;
    o[0] = vif_idx;
    o[2..4].copy_from_slice(&u16::try_from(beacon.len()).ok()?.to_le_bytes());
    o[4..4 + beacon.len()].copy_from_slice(beacon);
    Some(APM_SET_BEACON_IE_LEN)
}

/// `APM_START_REQ` parameters (20 MHz, `CONTROL_PORT_HOST` like hostapd,
/// `WPA_WPA2_IN_USE` with an RSN element).
#[must_use]
pub fn apm_start(
    vif_idx: u8,
    cfg: &ApConfig<'_>,
    bcn_len: usize,
    tim_oft: usize,
    out: &mut [u8],
) -> Option<usize> {
    let o = zeroed(out, APM_START_LEN)?;
    let basic: heapless::Vec<u8, 12> = RATES.iter().copied().filter(|r| r & 0x80 != 0).collect();
    o[0] = u8::try_from(basic.len()).ok()?;
    o[1..=basic.len()].copy_from_slice(&basic);
    let freq = cfg.freq();
    o[14..16].copy_from_slice(&freq.to_le_bytes());
    o[18] = 20; // tx_power: regulatory max (dBm)
    o[20..24].copy_from_slice(&u32::from(freq).to_le_bytes());
    o[36..38].copy_from_slice(&u16::try_from(bcn_len).ok()?.to_le_bytes());
    o[38..40].copy_from_slice(&u16::try_from(tim_oft).ok()?.to_le_bytes());
    o[40..42].copy_from_slice(&BEACON_INT.to_le_bytes());
    let mut flags = CONTROL_PORT_HOST;
    if cfg.rsne.is_some() {
        flags |= WPA_WPA2_IN_USE;
    }
    o[44..48].copy_from_slice(&flags.to_le_bytes());
    o[48..50].copy_from_slice(&[0x88, 0x8E]);
    o[50] = u8::try_from(TIM_LEN).ok()?;
    o[51] = vif_idx;
    Some(APM_START_LEN)
}

/// `ME_STA_ADD_REQ` for a legacy (non-HT, non-QoS) station.
#[must_use]
pub fn me_sta_add(
    vif_idx: u8,
    mac: &[u8; 6],
    rates: &[u8],
    aid: u16,
    out: &mut [u8],
) -> Option<usize> {
    let o = zeroed(out, ME_STA_ADD_LEN)?;
    o[0..6].copy_from_slice(mac);
    let n = rates.len().min(12);
    o[6] = u8::try_from(n).ok()?;
    o[7..7 + n].copy_from_slice(&rates[..n]);
    o[124..126].copy_from_slice(&aid.to_le_bytes());
    o[129] = vif_idx;
    Some(ME_STA_ADD_LEN)
}

/// `ME_STA_DEL_REQ` parameters.
#[must_use]
pub const fn me_sta_del(sta_idx: u8) -> [u8; 2] {
    [sta_idx, 0]
}
