//! Network: shared session/mDNS/statics from `longfred-app` plus the ESP32-C6
//! Wi-Fi driver and Soft-AP provisioning.

pub use longfred_app::net::*;

pub mod provisioning;
pub mod wifi;
