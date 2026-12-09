#![no_std]
//! IEEE 802.11 code shared by the `LongFred` v1b Wi-Fi drivers (plan v1b
//! D26: AIC8800 and RTL8811AU in parallel). No HAL, no I/O:
//!
//! - [`mgmt`] — management frames (Soft-AP beacon and responses,
//!   deauthentication, element lookup, received-frame parser);
//! - [`data`] — data MPDU → Ethernet (LLC/SNAP, A-MSDU);
//! - [`sme`] — station SME of `SoftMAC` chips (scan, join, supervision,
//!   FT roaming); [`roam`] — 802.11k / 802.11v frames; [`softap`] — Soft-AP
//!   SME (clients, WPA2 4-way per client); [`policy`] — where and when a
//!   station of a mesh network looks for APs (known channels, roaming scan
//!   channels, APs that sent us away, candidate order);
//! - [`reorder`] — Block-Ack receive reordering window; [`rxq`] — the
//!   per-TID reorder buffer of a station data path (frames in a small pool);
//! - [`net`] — `embassy-net` driver bridge; [`phy`] — HT / VHT / WMM of a
//!   station (elements, operating channel);
//! - [`usb_enum`] — USB enumeration of a dongle (descriptors, endpoint
//!   choice, mass-storage eject); [`files`] — firmware file access;
//! - [`outline`] — awaiting a future in its own stack frame; [`brief`] —
//!   errors in `warn` / `error` logs of release images (variant only).

#![allow(missing_docs)]

pub mod brief;
pub mod data;
pub mod files;
pub mod keys;
pub mod mgmt;
pub mod net;
pub mod outline;
pub mod phy;
pub mod policy;
pub mod reorder;
pub mod roam;
pub mod rxq;
pub mod sme;
pub mod softap;
pub mod stages;
pub mod usb_enum;

/// Insertion sort, descending by `key` (stable). For the short lists here
/// (≤ 24 entries) it replaces `sort_unstable`, whose generic code costs
/// kilobytes per element type on the MCU.
pub fn sort_desc_by_key<T, K: Ord>(v: &mut [T], key: impl Fn(&T) -> K) {
    for i in 1..v.len() {
        let mut j = i;
        while j > 0 && key(&v[j - 1]) < key(&v[j]) {
            v.swap(j - 1, j);
            j -= 1;
        }
    }
}
