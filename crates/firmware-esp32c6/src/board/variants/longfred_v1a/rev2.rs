//! LongFred v1a rev2: corrected J6 footprint (common on GND, 2026-12-05).

use longfred_app::input::tca9555::PinMap;

pub const ID: &str = "longfred-v1a-rev2";
pub const NAME: &str = "LongFred v1a rev2";
pub static EXPANDER_MAP: &[PinMap] = &longfred_app::board::surfaces::LONGFRED_V1A_REV2_TCA9555;
