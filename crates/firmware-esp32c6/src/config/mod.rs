//! Compile-time configuration: shared values from `longfred-app` plus the
//! ESP32-C6 board map and build-time power constants.

pub use longfred_app::config::{DEFAULT_DEVICE_NAME, DEVICE_NAME, buttons, network, sizes};

pub mod board;
pub mod power;
