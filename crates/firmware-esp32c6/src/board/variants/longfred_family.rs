//! LongFred v1 descriptor; the control surface is shared with v1b
//! ([`longfred_app::board::surfaces::LongFredSurface`]).

pub use longfred_app::board::surfaces::LongFredSurface;

use crate::board::descriptor::{LAYOUT_128X32, VariantDescriptor};

/// Custom PCB (longfred-hardware/longfred-v1): OLED 0.91" 128×32, MCP map from 004.
pub const V1: VariantDescriptor = VariantDescriptor {
    id: "longfred-v1",
    name: "LongFred v1",
    mcu: "esp32c6",
    display: Some(LAYOUT_128X32),
    has_expanders: true,
    has_encoder: true,
    has_keypad: false,
    has_pot: false,
    auto_pair_when_unconfigured: false,
};
