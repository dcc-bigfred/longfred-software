#![cfg_attr(not(test), no_std)]
//! WPA2-PSK key management for `LongFred` v1b (plan v1b §9.4): PMK derivation,
//! PTK/GTK handling, EAPOL-Key frames, the 4-way and group-key handshakes for
//! both roles (station = supplicant, Soft-AP = authenticator).
//!
//! Scope of this first part: open networks need nothing from here; WPA2-PSK
//! (AKM 00-0F-AC:2) with CCMP. FT-PSK, PSK-SHA256/PMF and SAE come next.
//! No I/O: the Wi-Fi driver hands EAPOL frames in and sends what comes out.

pub mod crypto;
pub mod eapol;
pub mod fourway;
pub mod rsn;

pub use fourway::{Authenticator, Supplicant};
