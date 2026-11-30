//! Build script for `LongFred` firmware (linker args and friendly link errors).
//!
//! Host tool, not firmware runtime. Workspace `expect_used` / `panic` / `unwrap_used`
//! denies target on-device code; a missing `OUT_DIR` or a bad
//! `LONGFRED_BATTERY_FACTOR`, `LONGFRED_PACK_MAH` or `LONGFRED_CHARGE_C` must still fail the build loudly.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::env;
use std::fs;
use std::path::Path;

use longfred_build_support as bs;

fn main() {
    linker_be_nice();
    emit_battery_factor();
    emit_charge_consts();
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}

fn env_opt(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name).ok()
}

fn out_file(name: &str) -> std::path::PathBuf {
    Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join(name)
}

fn emit_battery_factor() {
    let raw = env_opt(bs::BATTERY_FACTOR_ENV);
    let value = bs::parse_f32_in(
        bs::BATTERY_FACTOR_ENV,
        raw.as_deref(),
        &bs::BATTERY_FACTOR_RANGE,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let contents = match value {
        Some(value) => format!(
            "/// ADC-to-voltage scaling factor (build-time override).\n\
             pub const BATTERY_CONVERSION_FACTOR: f32 = {value:?}_f32;\n"
        ),
        None => "/// ADC-to-voltage scaling factor (hardware calibration from the pin map).\n\
             ///\n\
             /// Override at build time with `LONGFRED_BATTERY_FACTOR` / Makefile `BATTERY_FACTOR`.\n\
             pub const BATTERY_CONVERSION_FACTOR: f32 = crate::board::pins::BATTERY_CONVERSION_FACTOR;\n"
            .into(),
    };
    fs::write(out_file("battery_factor.rs"), contents).expect("write battery_factor.rs");
}

/// `PACK_MAH` and `CHARGE_C` (0.5..=0.9 C, plan v1b D18) for the charger.
fn emit_charge_consts() {
    let mah = env_opt(bs::PACK_MAH_ENV);
    let rate = env_opt(bs::CHARGE_C_ENV);
    let contents =
        bs::charge_consts_rs(mah.as_deref(), rate.as_deref()).unwrap_or_else(|e| panic!("{e}"));
    fs::write(out_file("pack_mah.rs"), contents).expect("write pack_mah.rs");
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => {
                    eprintln!();
                    eprintln!(
                        "defmt not found - make sure defmt.x is added and use defmt_rtt as _"
                    );
                    eprintln!();
                }
                "_stack_start" => {
                    eprintln!();
                    eprintln!("Is the linker script linkall.x missing?");
                    eprintln!();
                }
                what if what.starts_with("esp_rtos_") => {
                    eprintln!();
                    eprintln!(
                        "esp-radio has no scheduler - initialize esp-rtos or provide external scheduler"
                    );
                    eprintln!();
                }
                _ => (),
            },
            _ => std::process::exit(1),
        }

        std::process::exit(0);
    }

    println!(
        "cargo:rustc-link-arg=--error-handling-script={}",
        std::env::current_exe().unwrap().display()
    );
}
