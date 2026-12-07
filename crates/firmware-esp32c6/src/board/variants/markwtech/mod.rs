//! MarkWTech / WiTcontroller-style ControlSurface.
//!
//! Hardware: 3×4 keypad matrix, extra tact cluster, KY-040 encoder, OLED 128×64
//! (SSD1309), no MCP expanders. Programming chord: Star (`*`) + Stop held for 8 s.
//!
//! GPIO numbers live in [`pins`] (TinyC6, `pins_v1_1`).

pub mod pins;
mod pins_v1_1;

pub use pins::{
    BATTERY_CONVERSION_FACTOR, BatteryAdcPin, ENCODER_A, ENCODER_B, ENCODER_BUTTON,
    EXTRA_BUTTON_PINS, I2C_SCL, I2C_SDA, KEYPAD_COL_PINS, KEYPAD_ROW_PINS, PANEL_PROFILE, VBUS_PIN,
    WAKE_PIN, WIFI_MAX_TX_POWER,
};

// The chip-independent part (what each button emits, the keypad map and the
// descriptor) lives in `longfred-app` so the Linux emulator shares it.
pub use longfred_app::board::surfaces::markwtech::{
    DESCRIPTOR, EXTRA_BUTTON_MAP, EXTRA_BUTTON_NAMES, KEYPAD_MAP, MarkwtechSurface,
};

/// Control surface of this board.
pub type Surface = MarkwtechSurface;

/// Control surface of this board.
#[must_use]
pub const fn surface() -> Surface {
    MarkwtechSurface::new()
}
