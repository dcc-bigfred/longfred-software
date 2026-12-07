//! Hardware variant selection (compile-time features).
//!
//! Cargo features `variant-*` are named only in this module. A board feature
//! enables capability features (`Cargo.toml`), which gate the drivers; the
//! rest of the firmware reads [`ACTIVE`], the board constants re-exported by
//! [`crate::board::pins`] and [`surface`].

#[cfg(all(feature = "variant-longfred-v1a", feature = "variant-markwtech"))]
compile_error!("enable only one hardware variant feature");

#[cfg(not(any(feature = "variant-longfred-v1a", feature = "variant-markwtech")))]
compile_error!("select a hardware variant feature");

// 3×AAA exists only on LongFred v1a (J13, JP6 / JP7).
#[cfg(all(feature = "variant-markwtech", feature = "power-aaa"))]
compile_error!("`power-aaa` is a LongFred v1a option");

#[cfg(feature = "variant-longfred-v1a")]
mod longfred_v1a;
#[cfg(feature = "variant-longfred-v1a")]
pub use longfred_v1a::*;

#[cfg(feature = "variant-markwtech")]
pub mod markwtech;
#[cfg(feature = "variant-markwtech")]
pub use markwtech::*;

use crate::board::descriptor::VariantDescriptor;

/// Descriptor of the board selected by the Cargo feature.
pub const ACTIVE: VariantDescriptor = DESCRIPTOR;

/// Active build variant descriptor.
#[must_use]
pub const fn active() -> &'static VariantDescriptor {
    &ACTIVE
}

/// Alias for [`active`].
#[must_use]
pub const fn active_variant() -> &'static VariantDescriptor {
    active()
}

/// Raw-event bridge with this board's [`surface`] (see [`crate::board::bridge::run`]).
#[embassy_executor::task]
pub async fn bridge_task() {
    crate::board::bridge::run(surface()).await;
}
