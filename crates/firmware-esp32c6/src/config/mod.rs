//! Compile-time configuration: shared values from `longfred-app` plus the
//! shared ESP32-C6 board constants and build-time power constants.

pub use longfred_app::config::{DEFAULT_DEVICE_NAME, DEVICE_NAME, buttons, network, sizes};

pub mod board;
pub mod power;
