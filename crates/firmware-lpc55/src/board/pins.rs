//! LPC55S69 HLQFP100 pin map of LongFred v1b (plan v1b §4, 002 §3.5, 006 §3.3).
//!
//! Documentation of which `embassy_nxp` peripheral goes where; drivers take the
//! pins from `embassy_nxp::Peripherals` in `main`.

/// LocoNet TX: `PIO1_25` (pin 77), `FC2_TXD`, inverted (Q8 open collector).
pub const LN_TX: &str = "PIO1_25";
/// LocoNet RX: `PIO0_20` (pin 74), `FC7_RXD`; level readable as GPIO for cable detection.
pub const LN_RX: &str = "PIO0_20";
/// LocoNet RX GPIO port (cable detection, §6.11).
pub const LN_RX_PORT: usize = 0;
/// LocoNet RX bit in GPIO port 0.
pub const LN_RX_BIT: u32 = 20;
/// Expansion port power (boost + USB switch), active high, 100 k pull-down: `PIO1_29`.
pub const USB_A_EN: &str = "PIO1_29";
/// `EStop` (active low): `PIO1_4`.
pub const ESTOP: &str = "PIO1_4";
/// Encoder push (WAKEUP pin after the D19 schematic change): `PIO0_28`.
pub const ENC_SW: &str = "PIO0_28";
/// Supply of the encoder pull-ups R85 and R86, active high: `PIO0_1` (pin 7).
pub const ENC_PU: &str = "PIO0_1";
