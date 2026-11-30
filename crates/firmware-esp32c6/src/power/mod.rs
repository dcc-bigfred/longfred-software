//! Power: shared battery/sleep state from `longfred-app` plus ESP32-C6 ADC and deep sleep.

pub use longfred_app::power::*;

pub mod battery;
pub mod sleep;
