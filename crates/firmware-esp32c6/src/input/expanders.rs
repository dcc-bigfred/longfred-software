//! TCA9555 expanders on the shared I²C bus (shared driver
//! [`longfred_app::input::tca9555`]), read on their common INT line.

use esp_hal::gpio::{AnyPin, Input, InputConfig, Pull};

use crate::board::pins;
use crate::input::i2c_bus::AsyncI2c;

/// Expander task: map and addresses from the board, INT on `EXPANDER_INT`
/// (open drain with an external pull-up).
#[embassy_executor::task]
pub async fn task(i2c: AsyncI2c, mut int: Input<'static>) {
    longfred_app::input::tca9555::run(i2c, pins::EXPANDERS, pins::EXPANDER_MAP, async || {
        int.wait_for_low().await;
    })
    .await;
}

/// The INT input (call once from `main`).
#[allow(unsafe_code)]
#[must_use]
pub fn int_pin() -> Input<'static> {
    // SAFETY: `EXPANDER_INT` is reserved for this driver; single owner.
    let pin = unsafe { AnyPin::steal(pins::EXPANDER_INT) };
    Input::new(pin, InputConfig::default().with_pull(Pull::None))
}
