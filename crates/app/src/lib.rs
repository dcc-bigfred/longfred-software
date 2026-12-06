#![no_std]
//! LongFred firmware logic shared by every board (plan v1b §3.1, D20).
//!
//! No HAL here: chip crates (`longfred-firmware-esp32c6` for ESP32-C6,
//! `longfred-firmware-lpc55` for v1b) register their platform
//! ([`board::platform::register`], [`system::set_reset_hook`]), provide drivers
//! behind small traits ([`storage::PersistBackend`], [`board::ControlSurface`])
//! and spawn the tasks defined here.
//!
//! Public item docs are filled incrementally; CI clippy allows `missing_docs` for the
//! same reason. Prefer documenting new public API when adding it.
#![allow(missing_docs)]

pub mod board;
pub mod brief;
pub mod config;
pub mod domain;
pub mod hal;
pub mod input;
pub mod link;
pub mod loconet;
pub mod net;
pub mod ota;
pub mod overlay;
pub mod power;
pub mod storage;
pub mod system;
pub mod ui;
pub mod usb_port;
pub mod usbcfg;

/// Spawn an embassy task or software-reset. Silent spawn skips brick the handset.
#[macro_export]
macro_rules! spawn_or_reset {
    ($spawner:expr, $expr:expr, $name:expr) => {{
        match $expr {
            Ok(token) => {
                $spawner.spawn(token);
            }
            Err(_) => {
                ::log::error!("boot: {} task pool exhausted — reset", $name);
                $crate::system::reset($crate::system::ResetReason::TaskPoolExhausted);
            }
        }
    }};
}

/// Spawn a helper task or continue in degraded mode. Does not reset the MCU.
#[macro_export]
macro_rules! spawn_or_warn {
    ($spawner:expr, $expr:expr, $name:expr) => {{
        match $expr {
            Ok(token) => {
                $spawner.spawn(token);
            }
            Err(_) => {
                ::log::warn!("boot: {} task pool busy — degraded mode", $name);
            }
        }
    }};
}
