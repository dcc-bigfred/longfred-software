//! Input: shared events/channels from `longfred-app` plus the ESP32-C6
//! drivers. Each driver is compiled when the board has the capability
//! (Cargo features, see `Cargo.toml`).

pub use longfred_app::input::*;

pub mod encoder;
#[cfg(feature = "estop-pin")]
pub mod estop;
#[cfg(feature = "expander-tca9555")]
pub mod expanders;
#[cfg(feature = "gpio-buttons")]
pub mod extra_buttons;
pub mod i2c_bus;
#[cfg(feature = "keypad-matrix")]
pub mod keypad;

use embassy_executor::Spawner;

use crate::board::raw::RawSender;
use i2c_bus::SharedI2cBus;

/// Spawn the input drivers of this board.
#[cfg_attr(not(feature = "expander-tca9555"), allow(unused_variables))]
pub fn spawn(spawner: Spawner, i2c: &'static SharedI2cBus, raw_sender: RawSender) {
    #[cfg(feature = "keypad-matrix")]
    crate::spawn_or_reset!(spawner, keypad::task(keypad::build(), raw_sender), "keypad");
    #[cfg(feature = "gpio-buttons")]
    crate::spawn_or_reset!(
        spawner,
        extra_buttons::task(extra_buttons::build(), raw_sender),
        "extra-buttons"
    );
    #[cfg(feature = "expander-tca9555")]
    crate::spawn_or_reset!(
        spawner,
        expanders::task(i2c_bus::device(i2c), expanders::int_pin()),
        "expanders"
    );
    #[cfg(feature = "estop-pin")]
    crate::spawn_or_reset!(spawner, estop::task(estop::pin()), "estop");

    let enc = encoder::build();
    crate::spawn_or_reset!(spawner, encoder::task(enc.a, enc.b, raw_sender), "encoder");
    crate::spawn_or_reset!(spawner, encoder::button_task(enc.button), "encoder-btn");
}
