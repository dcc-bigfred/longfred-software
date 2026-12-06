#![no_std]
//! Host side of the AIC8800 USB Wi-Fi dongle protocol for `LongFred` v1b
//! (plan v1b §9.3). Wire format as observed in the Linux `aic8800` driver,
//! summarised in `docs/plans/v1b/aic8800.md`. Message ids, struct layouts and
//! configuration tables were taken from the driver with the C compiler
//! (TODO licencja, O3: `docs/plans/v1b/etapy.md`).
//!
//! - [`ids`] — USB allow-list (§9.1);
//! - [`frame`] — command frames to the dongle and the split of bulk-IN
//!   transfers into configuration messages and data packets;
//! - [`dbg`] — `TASK_DBG` messages used to load patches and start the
//!   firmware;
//! - [`dongle`] — transport/file traits and memory helpers;
//! - [`dw`] — the AIC8800DC/DW bring-up as done by the Linux `aic8800_fdrv`;
//! - [`lmac`] — `FullMAC` bring-up messages; [`msg_ids`] — all message ids;
//! - [`tables_dc`] — configuration tables from the driver (generated);
//! - [`userconfig`] — `aic_userconfig_*.txt`;
//! - [`link`] — [`dongle::Dongle`] over the message endpoints;
//! - [`sta`] — station runtime messages and indications;
//! - [`data`] — data frames (TX descriptor, RX header, 802.11 → 802.3);
//! - [`reorder`] — Block-Ack receive reordering; [`rx_path`] — data
//!   endpoint dispatcher; [`net`] — `embassy-net` driver bridge;
//! - [`usb_enum`] — enumeration, endpoint choice, mass-storage eject;
//! - [`runtime`] — state shared by the dongle I/O loops and [`station`]
//!   (scan, connect, WPA2, rekey, disconnect);
//! - [`ap`], [`softap`] — Soft-AP (beacon, AP SME, 4-way per client);
//! - [`wpa_sta`] — WPA2-PSK association (supplicant ↔ dongle messages);
//! - [`boot`] — files the `LFAB` container must carry.

// Message ids and register constants are named after the driver; docs on
// the modules describe them.
#![allow(missing_docs)]
// Every fallible helper fails with the transport error or `BootError`.
#![allow(clippy::missing_errors_doc)]

pub use longfred_80211::{net, reorder, usb_enum};

pub mod ap;
pub mod boot;
pub mod data;
pub mod dbg;
pub mod dongle;
pub mod dw;
pub mod frame;
pub mod ids;
pub mod link;
pub mod lmac;
pub mod msg_ids;
pub mod runtime;
pub mod rx_path;
pub mod softap;
pub mod sta;
pub mod station;
pub mod tables_dc;
pub mod userconfig;
pub mod wpa_sta;
