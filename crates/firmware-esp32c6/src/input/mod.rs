//! Input: shared events/channels from `longfred-app` plus ESP32-C6 drivers.
//!
//! Keypad, extra buttons, and MCP expanders are compiled from
//! [`crate::board::variants`] so a variant feature is not named here.

pub use longfred_app::input::*;

pub mod encoder;
pub mod i2c_bus;
