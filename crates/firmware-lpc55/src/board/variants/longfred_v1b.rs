//! LongFred v1b capabilities (plan v1b §6.5).

use longfred_app::board::descriptor::{LAYOUT_128X64, VariantDescriptor};

/// Registered with `board::platform` at boot.
pub const DESCRIPTOR: VariantDescriptor = VariantDescriptor {
    id: "longfred-v1b",
    name: "LongFred v1b",
    mcu: "lpc55s69",
    display: Some(LAYOUT_128X64),
    has_expanders: true,
    has_encoder: true,
    has_keypad: false,
    has_pot: false,
    auto_pair_when_unconfigured: false,
    // EC11 with detents = pulses assumed; [DO WERYFIKACJI] plan v1a O-A10.
    encoder_detent_steps: longfred_app::input::quadrature::DETENT_STEPS,
};
