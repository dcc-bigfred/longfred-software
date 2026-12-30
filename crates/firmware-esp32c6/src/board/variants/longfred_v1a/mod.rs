//! LongFred v1a (ESP32-C6 QFN-40, `longfred-hardware/boards/longfred-v1a`).
//!
//! One board family, two revisions (Cargo `variant-longfred-v1a-rev1` /
//! `-rev2`, each enabling `variant-longfred-v1a`). Everything here is shared;
//! a revision module ([`rev1`] / [`rev2`]) only names itself and gives what
//! differs between the PCBs.
//!
//! Pin map from the schematic netlist (plan v1a §1.2): TCA9555 ×2 on I²C,
//! EStop on GPIO15, SGM41511 charger, USB-C CC on ADC, J10 / J9 OLED on SPI2
//! or I²C. Programming chord: Shift1 + Back held 8 s.

use esp_hal::peripherals::{GPIO3, GPIO4, GPIO5};
use longfred_app::board::descriptor::{LAYOUT_128X64, VariantDescriptor};
use longfred_app::input::quadrature::HALF_CYCLE_STEPS;
use longfred_app::input::tca9555::PinMap;
use longfred_app::ui::panel::PanelProfile;

pub use longfred_app::board::surfaces::LongFredSurface as Surface;

use crate::config::board::Gpio;

#[cfg(all(
    feature = "variant-longfred-v1a-rev1",
    feature = "variant-longfred-v1a-rev2"
))]
compile_error!("LongFred v1a: enable only one board revision");
#[cfg(not(any(
    feature = "variant-longfred-v1a-rev1",
    feature = "variant-longfred-v1a-rev2"
)))]
compile_error!(
    "LongFred v1a: select a board revision (variant-longfred-v1a-rev1 or variant-longfred-v1a-rev2)"
);

#[cfg(feature = "variant-longfred-v1a-rev1")]
mod rev1;
#[cfg(feature = "variant-longfred-v1a-rev1")]
use rev1 as rev;
#[cfg(feature = "variant-longfred-v1a-rev2")]
mod rev2;
#[cfg(feature = "variant-longfred-v1a-rev2")]
use rev2 as rev;

pub const DESCRIPTOR: VariantDescriptor = VariantDescriptor {
    id: rev::ID,
    name: rev::NAME,
    mcu: "esp32c6",
    display: Some(LAYOUT_128X64),
    has_expanders: true,
    has_encoder: true,
    has_keypad: false,
    has_pot: false,
    auto_pair_when_unconfigured: false,
    // EC11E15244B2: 30 detents, 15 pulses per turn.
    encoder_detent_steps: HALF_CYCLE_STEPS,
};

/// Control surface of this board.
#[must_use]
pub const fn surface() -> Surface {
    Surface::new(&DESCRIPTOR)
}

/// I²C SDA (GPIO6, package pin 12): U3 0x6B, U5 0x20, U6 0x21, OLED 0x3C.
pub const I2C_SDA: Gpio = 6;
/// I²C SCL (GPIO7, package pin 13).
pub const I2C_SCL: Gpio = 7;

/// Encoder A (GPIO1, pin 7), 100 Ω + 10 nF, no external pull-up.
pub const ENCODER_A: Gpio = 1;
/// Encoder B (GPIO2, pin 8).
pub const ENCODER_B: Gpio = 2;
/// Encoder SW (GPIO0, pin 6, LP pin): deep-sleep wake.
pub const ENCODER_BUTTON: Gpio = 0;
pub const WAKE_PIN: Gpio = ENCODER_BUTTON;

/// `/MCP_INTA` (GPIO11): open-drain INT of both TCA9555, R22 10 k pull-up.
pub const EXPANDER_INT: Gpio = 11;
/// TCA9555 addresses (U5, U6, same sheets as v1b).
pub const EXPANDERS: [u8; 2] = longfred_app::board::surfaces::LONGFRED_EXPANDERS;
/// Pin map of the revision (the J6 joystick differs).
pub static EXPANDER_MAP: &[PinMap] = rev::EXPANDER_MAP;

/// `/SW_ESTOP` (GPIO15), R42 10 k pull-up; also on U5.P04.
pub const ESTOP: Gpio = 15;

/// Display connector lines (J10 / J9 / J5).
pub const DISPLAY_MOSI: Gpio = 18;
pub const DISPLAY_SCK: Gpio = 19;
/// R44 pull-up; held low in I²C mode.
pub const DISPLAY_CS: Gpio = 20;
/// D/C in SPI, SA0 in I²C (low → 0x3C).
pub const DISPLAY_DC: Gpio = 21;
/// R45 pull-up.
pub const DISPLAY_RST: Gpio = 22;
/// J5 e-ink only; floats without a module.
pub const DISPLAY_BUSY: Gpio = 23;
/// Bare J10 glass on the internal charge pump (`v1a/oled.md` §5).
pub const PANEL_PROFILE: PanelProfile = PanelProfile::InternalPump;

/// `/VBAT_ADC` (GPIO4, `ADC1_CH4`): R7 442 k / R8 160 k; JP7 picks the Li-Po
/// cell or the AAA pack.
pub type BatteryAdcPin = GPIO4<'static>;
/// `/CC1_ADC` (GPIO3, `ADC1_CH3`), Rd 5.1 kΩ, no divider.
pub type Cc1AdcPin = GPIO3<'static>;
/// `/CC2_ADC` (GPIO5, `ADC1_CH5`).
pub type Cc2AdcPin = GPIO5<'static>;
/// `/CHG_INT` (GPIO10) is the SGM41511 nINT; the charger is polled every
/// second, so the line is not used yet.
pub const CHARGER_INT: Gpio = 10;

/// ADC counts → millivolts. Measured on a rev1 board (2026-12-13): raw 1050
/// at 4.03 V on J2 while charging (divider ratio alone: 3.76). The TinyC6
/// value 1.7 read ~1.8 V, i.e. 0 % and sleep as soon as USB was unplugged.
/// Override per board with `BATTERY_FACTOR`.
pub const BATTERY_CONVERSION_FACTOR: f32 = 3.838;

/// `wifi-tx-limit`: 16 dBm (unit 0.25 dBm). With the 3.3 dBi N2420 antenna the
/// EIRP stays under 20 dBm (ETSI EN 300 328). [DO WERYFIKACJI z badaniem RED.]
pub const WIFI_MAX_TX_POWER: i8 = 64;
