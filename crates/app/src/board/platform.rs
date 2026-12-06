//! Board facts registered at boot by the chip crate.
//!
//! Shared code (domain, UI adapter, provisioning) asks this registry instead of
//! the compile-time board feature selection, so it can live in a crate that does
//! not know which board it runs on (plan v1b §3.1, ARCHITECTURE §1.6).

use core::cell::Cell;

use critical_section::Mutex;

use super::descriptor::VariantDescriptor;

/// What the shared code needs to know about the board.
#[derive(Clone, Copy, Debug)]
pub struct Platform {
    /// Capabilities of the board.
    pub variant: &'static VariantDescriptor,
    /// Battery ADC scale (`raw * factor` = millivolts), incl. build-time override.
    pub battery_factor: f32,
}

/// Used until the chip crate registers its platform (host tests, early boot).
const UNREGISTERED: VariantDescriptor = VariantDescriptor {
    id: "unregistered",
    name: "unregistered",
    mcu: "unknown",
    display: None,
    has_expanders: false,
    has_encoder: false,
    has_keypad: false,
    has_pot: false,
    auto_pair_when_unconfigured: false,
    encoder_detent_steps: crate::input::quadrature::DETENT_STEPS,
};

static PLATFORM: Mutex<Cell<Option<Platform>>> = Mutex::new(Cell::new(None));

/// Register the board. Call once in `main`, before spawning shared tasks.
pub fn register(platform: Platform) {
    critical_section::with(|cs| PLATFORM.borrow(cs).set(Some(platform)));
}

/// Registered platform, if any.
#[must_use]
pub fn get() -> Option<Platform> {
    critical_section::with(|cs| PLATFORM.borrow(cs).get())
}

/// Capabilities of the running board.
#[must_use]
pub fn variant() -> &'static VariantDescriptor {
    get().map_or(&UNREGISTERED, |p| p.variant)
}

/// Battery ADC scale of the running board.
#[must_use]
pub fn battery_factor() -> f32 {
    get().map_or(1.0, |p| p.battery_factor)
}
