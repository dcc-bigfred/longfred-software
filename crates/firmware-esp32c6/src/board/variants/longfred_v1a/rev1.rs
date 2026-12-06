//! LongFred v1a rev1: first JLC batch (order 13649432A, Nov 2026). The J6
//! joystick footprint was mirrored (pin k on pad 7 − k): the common sits on
//! U6.P11, which the expander driver reads as a switch common.

use longfred_app::input::tca9555::PinMap;

pub const ID: &str = "longfred-v1a-rev1";
pub const NAME: &str = "LongFred v1a rev1";
pub static EXPANDER_MAP: &[PinMap] = &longfred_app::board::surfaces::LONGFRED_V1A_REV1_TCA9555;
