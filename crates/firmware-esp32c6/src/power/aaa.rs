//! 3×AAA (LongFred v1a with JP6 / JP7 on AAA, plan v1a D52): battery
//! measurement only. The charger is not powered from the cells, so its driver
//! is not in this image.

use embassy_executor::Spawner;
use esp_hal::analog::adc::AdcConfig;
use longfred_app::power::source::AaaCells;

use super::battery;
use crate::input::i2c_bus::SharedI2cBus;

#[embassy_executor::task]
async fn battery_task() {
    battery::run(AaaCells, AdcConfig::new(), battery::idle).await;
}

/// Spawn the battery measurement.
pub fn spawn(spawner: Spawner, _i2c: &'static SharedI2cBus) {
    log::info!("battery: 3xAAA");
    crate::spawn_or_reset!(spawner, battery_task(), "battery");
}
