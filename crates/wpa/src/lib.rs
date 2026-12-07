#![cfg_attr(not(test), no_std)]
//! WPA2-PSK key management for `LongFred` v1b (plan v1b §9.4): PMK derivation,
//! PTK/GTK handling, EAPOL-Key frames, the 4-way and group-key handshakes for
//! both roles (station = supplicant, Soft-AP = authenticator).
//!
//! Scope of this first part: open networks need nothing from here; WPA2-PSK
//! (AKM 00-0F-AC:2) with CCMP; PSK-SHA256 / PMF, FT-PSK and WPA3-SAE /
//! FT-SAE ([`sae`]) on top.
//! No I/O: the Wi-Fi driver hands EAPOL frames in and sends what comes out.
//! [`ccmp`] / [`bip`]: frame protection a `SoftMAC` host does in software;
//! [`ft`]: 802.11r FT-PSK key hierarchy and elements.

pub mod bip;
pub mod ccmp;
pub mod crypto;
pub mod eapol;
pub mod fourway;
pub mod ft;
pub mod rsn;
pub mod sae;

pub use fourway::{Authenticator, Supplicant};
