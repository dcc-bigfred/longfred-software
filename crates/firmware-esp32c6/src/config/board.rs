//! Shared board constants. GPIO numbers of the active build come from
//! [`crate::board::pins`].

/// GPIO pin number (raw index on the package).
pub type Gpio = u8;

/// I²C bus clock (OLED, expanders, charger).
pub const I2C_FREQ_KHZ: u32 = 400;
