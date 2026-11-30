//! Hardware variant selection. Cargo features `variant-*` are named only in
//! this module (`scripts/check-variant-cfgs.sh`).

#[cfg(not(feature = "variant-longfred-v1b"))]
compile_error!("select the variant-longfred-v1b feature");

#[cfg(feature = "variant-longfred-v1b")]
mod longfred_v1b;

#[cfg(feature = "variant-longfred-v1b")]
pub use longfred_v1b::DESCRIPTOR;
