//! Power configuration: shared values plus build-time constants of this chip crate.

pub use longfred_app::config::power::*;

include!(concat!(env!("OUT_DIR"), "/battery_factor.rs"));
include!(concat!(env!("OUT_DIR"), "/pack_mah.rs"));
