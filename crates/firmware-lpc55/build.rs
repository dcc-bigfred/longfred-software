//! Build script for `LongFred` v1b: linker script location and validated
//! `LONGFRED_*` overrides (battery factor, pack capacity, charge rate).
//!
//! Host tool: a bad override must fail the build loudly.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::env;
use std::fs;
use std::path::PathBuf;

use longfred_build_support as bs;

/// Default battery ADC factor: divider R7 442 k / R8 160 k (plan v1b §6.6).
const BATTERY_FACTOR_DEFAULT: f32 = (442.0 + 160.0) / 160.0;

fn env_opt(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name).ok()
}

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::copy("memory.x", out.join("memory.x")).expect("copy memory.x");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");

    let raw = env_opt(bs::BATTERY_FACTOR_ENV);
    let factor = bs::parse_f32_in(
        bs::BATTERY_FACTOR_ENV,
        raw.as_deref(),
        &bs::BATTERY_FACTOR_RANGE,
    )
    .unwrap_or_else(|e| panic!("{e}"))
    .unwrap_or(BATTERY_FACTOR_DEFAULT);
    // Factor converts volts at the ADC pin to cell volts; ADC raw → mV is applied in the driver.
    let mut s = format!(
        "/// Battery divider factor (cell / ADC pin). Override: `LONGFRED_BATTERY_FACTOR`.\n\
         pub const BATTERY_DIVIDER: f32 = {factor:?}_f32;\n"
    );
    let mah = env_opt(bs::PACK_MAH_ENV);
    let rate = env_opt(bs::CHARGE_C_ENV);
    s.push_str(
        &bs::charge_consts_rs(mah.as_deref(), rate.as_deref()).unwrap_or_else(|e| panic!("{e}")),
    );
    fs::write(out.join("power_consts.rs"), s).expect("write power_consts.rs");
}
