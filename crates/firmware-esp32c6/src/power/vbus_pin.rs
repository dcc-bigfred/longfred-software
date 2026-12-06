//! Li-Po on a stand-alone charger (MarkWTech TinyC6): USB presence on a GPIO.

use embassy_executor::Spawner;
use esp_hal::analog::adc::AdcConfig;
use esp_hal::gpio::{AnyPin, Input, InputConfig, Pull};
use longfred_app::power::source::PowerSource;
use longfred_app::power::state::BatteryCurve;

use super::battery;
use crate::board::pins::VBUS_PIN;
use crate::input::i2c_bus::SharedI2cBus;

/// Li-Po whose charger reports USB power on a GPIO (high = present).
pub struct VbusPinLipo(Input<'static>);

impl PowerSource for VbusPinLipo {
    const CURVE: BatteryCurve = BatteryCurve::LIPO_3V2_4V2;

    fn charging(&self) -> bool {
        self.0.is_high()
    }
}

#[embassy_executor::task]
#[allow(unsafe_code)]
async fn battery_task() {
    // SAFETY: `VBUS_PIN` is reserved for this task; single owner.
    let pin = unsafe { AnyPin::steal(VBUS_PIN) };
    let vbus = Input::new(pin, InputConfig::default().with_pull(Pull::Down));
    battery::run(VbusPinLipo(vbus), AdcConfig::new(), battery::idle).await;
}

/// Spawn the battery measurement.
pub fn spawn(spawner: Spawner, _i2c: &'static SharedI2cBus) {
    crate::spawn_or_reset!(spawner, battery_task(), "battery");
}
