#![no_std]
//! Realtek RTL8811AU / RTL8821AU USB Wi-Fi (plan v1b §9.6, D26–D31), ported
//! from Linux `rtw88` (`rtw88_8821au`, GPL-2.0 OR BSD-3-Clause; notes in
//! `docs/plans/v1b/rtl8821a.md`). The chip is a `SoftMAC`: scan, authentication,
//! association, roaming (FT, 802.11k/v) and the Soft-AP beacon are done here
//! on the host.
//!
//! - [`ids`] — USB allow-list (rtw88 `rtw8821au.c`);
//! - [`hci`] — register access over USB vendor requests, [`regs`];
//! - [`power`] — power sequences (card enable / disable);
//! - [`chip`] — chip version / cut; [`efuse`] — eFuse maps and MAC;
//! - [`fw`] — firmware download to the 8051 core; [`h2c`] — firmware
//!   commands (media status, rate adaptation) and reports;
//! - [`mac_init`] — MAC part of the power-on (FIFO, LLT, queues, EDCA, …);
//! - [`phy`] — BB/RF config, RF access, band / channel / bandwidth;
//! - [`txpower`] — transmit power index (eFuse, by rate, limits), TXAGC;
//! - [`calib`] — IQ calibration (IQK, LO leakage); [`pwrtrack`] — thermal
//!   power tracking; [`dig`] — dynamic initial gain and CCK packet detection;
//! - [`trx`] — TX / RX descriptors, phy status → RSSI; [`sta`] — station
//!   port (addresses, link state, receive filter); [`runtime`] — dongle
//!   task loops and the SME's radio; [`sec`] — security engine, key table
//!   (Block Ack reordering: `longfred_80211::rxq`);
//! - [`phy_table`] — conditional register tables, [`tables`] — MAC/BB/AGC
//!   / RF tables of the 8821A (generated).

#![allow(missing_docs)]

pub mod calib;
pub mod chip;
pub mod dig;
pub mod efuse;
pub mod fw;
pub mod h2c;
pub mod hci;
pub mod ids;
pub mod lz;
pub mod mac_init;
pub mod phy;
pub mod phy_table;
pub mod power;
pub mod ps;
pub mod pwrtrack;
pub mod regs;
pub mod runtime;
pub mod sec;
pub mod sta;
pub mod tables;
pub mod trx;
pub mod txpower;
pub mod txpower_tables;
