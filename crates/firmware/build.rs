//! Build script for `LongFred` firmware (linker args and friendly link errors).
//!
//! Host tool, not firmware runtime. Workspace `expect_used` / `panic` / `unwrap_used`
//! denies target on-device code; a missing `OUT_DIR` or a bad
//! `LONGFRED_BATTERY_FACTOR` or `LONGFRED_PACK_MAH` must still fail the build loudly.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::env;
use std::fs;
use std::path::Path;

fn main() {
    linker_be_nice();
    emit_battery_factor();
    emit_pack_mah();
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}

fn emit_battery_factor() {
    println!("cargo:rerun-if-env-changed=LONGFRED_BATTERY_FACTOR");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let dest = Path::new(&out_dir).join("battery_factor.rs");
    let contents = match env::var("LONGFRED_BATTERY_FACTOR") {
        Ok(raw) if !raw.is_empty() => {
            let value: f32 = raw.parse().unwrap_or_else(|_| {
                panic!("LONGFRED_BATTERY_FACTOR must be a finite f32, got {raw:?}")
            });
            assert!(
                value.is_finite() && (0.5..=10.0).contains(&value),
                "LONGFRED_BATTERY_FACTOR must be in 0.5..=10.0, got {value}"
            );
            format!(
                "/// ADC-to-voltage scaling factor (build-time override).\n\
                 pub const BATTERY_CONVERSION_FACTOR: f32 = {value}_f32;\n"
            )
        }
        _ => {
            "/// ADC-to-voltage scaling factor (hardware calibration from the pin map).\n\
             ///\n\
             /// Override at build time with `LONGFRED_BATTERY_FACTOR` / Makefile `BATTERY_FACTOR`.\n\
             pub const BATTERY_CONVERSION_FACTOR: f32 = crate::board::pins::BATTERY_CONVERSION_FACTOR;\n"
                .into()
        }
    };
    fs::write(dest, contents).expect("write battery_factor.rs");
}

fn emit_pack_mah() {
    println!("cargo:rerun-if-env-changed=LONGFRED_PACK_MAH");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let dest = Path::new(&out_dir).join("pack_mah.rs");
    let contents = match env::var("LONGFRED_PACK_MAH") {
        Ok(raw) if !raw.is_empty() => {
            let value: u16 = raw.parse().unwrap_or_else(|_| {
                panic!("LONGFRED_PACK_MAH must be an integer number of mAh, got {raw:?}")
            });
            assert!(
                (100..=5000).contains(&value),
                "LONGFRED_PACK_MAH must be in 100..=5000 mAh, got {value}"
            );
            format!(
                "/// Pack capacity in mAh (build-time override).\n\
                 /// Charge current is `round(PACK_MAH * k / 60) * 60` mA, k = 0.5 or 0.9, capped at 960.\n\
                 pub const PACK_MAH: u16 = {value};\n"
            )
        }
        _ => {
            "/// Pack capacity in mAh. Reference cell is the 1200 mAh Akyga pack.\n\
             ///\n\
             /// Override at build time with `LONGFRED_PACK_MAH` / Makefile `PACK_MAH`.\n\
             /// Charge current is `round(PACK_MAH * k / 60) * 60` mA, k = 0.5 or 0.9, capped at 960.\n\
             pub const PACK_MAH: u16 = 1200;\n"
                .into()
        }
    };
    fs::write(dest, contents).expect("write pack_mah.rs");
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
