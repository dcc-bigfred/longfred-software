//! Board constants of the active variant ([`crate::board::variants`]):
//! GPIO numbers, ADC pin types and per-board settings used by the drivers.

pub use super::variants::{
    BATTERY_CONVERSION_FACTOR, BatteryAdcPin, ENCODER_A, ENCODER_B, ENCODER_BUTTON, I2C_SCL,
    I2C_SDA, PANEL_PROFILE, WAKE_PIN, WIFI_MAX_TX_POWER,
};

#[cfg(feature = "estop-pin")]
pub use super::variants::ESTOP;
#[cfg(feature = "power-vbus-pin")]
pub use super::variants::VBUS_PIN;
#[cfg(feature = "power-lipo")]
pub use super::variants::{Cc1AdcPin, Cc2AdcPin};
#[cfg(feature = "display-autodetect")]
pub use super::variants::{
    DISPLAY_BUSY, DISPLAY_CS, DISPLAY_DC, DISPLAY_MOSI, DISPLAY_RST, DISPLAY_SCK,
};
#[cfg(feature = "expander-tca9555")]
pub use super::variants::{EXPANDER_INT, EXPANDER_MAP, EXPANDERS};
#[cfg(feature = "gpio-buttons")]
pub use super::variants::{EXTRA_BUTTON_MAP, EXTRA_BUTTON_NAMES, EXTRA_BUTTON_PINS};
#[cfg(feature = "keypad-matrix")]
pub use super::variants::{KEYPAD_COL_PINS, KEYPAD_MAP, KEYPAD_ROW_PINS};
