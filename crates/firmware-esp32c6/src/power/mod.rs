//! Power: shared battery/sleep state from `longfred-app` plus the ESP32-C6
//! ADC, the power source of the build (`power-*` features) and deep sleep.

pub use longfred_app::power::*;

pub mod battery;
pub mod sleep;

// `power-aaa` is a build option that replaces the board's own source.
#[cfg(feature = "power-aaa")]
mod aaa;
#[cfg(all(feature = "power-lipo", not(feature = "power-aaa")))]
mod lipo;
#[cfg(all(feature = "power-vbus-pin", not(feature = "power-aaa")))]
mod vbus_pin;

#[cfg(feature = "power-aaa")]
use aaa as power_source;
#[cfg(all(feature = "power-lipo", not(feature = "power-aaa")))]
use lipo as power_source;
#[cfg(all(feature = "power-vbus-pin", not(feature = "power-aaa")))]
use vbus_pin as power_source;

#[cfg(all(feature = "power-lipo", feature = "power-vbus-pin"))]
compile_error!("a board has one power source (`power-lipo` or `power-vbus-pin`)");

#[cfg(not(any(
    feature = "power-lipo",
    feature = "power-aaa",
    feature = "power-vbus-pin"
)))]
compile_error!("the board feature selects no power source");

use embassy_executor::Spawner;

use crate::input::i2c_bus::SharedI2cBus;

/// Spawn the battery measurement (and the charger, when the source has one).
pub fn spawn(spawner: Spawner, i2c: &'static SharedI2cBus) {
    if crate::config::power::USE_BATTERY_TEST {
        power_source::spawn(spawner, i2c);
    }
}
