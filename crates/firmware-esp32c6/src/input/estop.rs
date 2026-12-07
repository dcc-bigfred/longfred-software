//! EStop on its own MCU pin (the expander branch is a redundant second path):
//! the shared debounced button with the 10 ms stable time (002 §5.6).

use esp_hal::gpio::{AnyPin, Input, InputConfig, Pull};
use longfred_app::input::buttons::{ESTOP_STABLE, debounced};

use crate::board::pins;
use crate::board::raw::ButtonId;

/// EStop task (external pull-up on the line).
#[embassy_executor::task]
pub async fn task(pin: Input<'static>) {
    debounced(pin, ButtonId::EStop, ESTOP_STABLE).await;
}

/// The EStop input (call once from `main`).
#[allow(unsafe_code)]
#[must_use]
pub fn pin() -> Input<'static> {
    // SAFETY: `ESTOP` is reserved for this driver; single owner.
    let pin = unsafe { AnyPin::steal(pins::ESTOP) };
    Input::new(pin, InputConfig::default().with_pull(Pull::None))
}
