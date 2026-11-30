//! Board layer: shared types from `longfred-app` plus the ESP32-C6 variants.

pub use longfred_app::board::*;

pub mod pins;
pub mod variants;

pub use variants::{active, active_variant, spawn_inputs};
