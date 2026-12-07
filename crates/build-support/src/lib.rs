//! Build-script helpers shared by the firmware crates (host only).
//!
//! Each `LONGFRED_*` override is parsed and range-checked here so every chip
//! crate rejects the same bad values with the same message. Plan v1b §6.7, D18.

use std::fmt::Write as _;
use std::ops::RangeInclusive;

/// Battery ADC scale override (`raw * factor` = millivolts).
pub const BATTERY_FACTOR_ENV: &str = "LONGFRED_BATTERY_FACTOR";
/// Accepted battery factors.
pub const BATTERY_FACTOR_RANGE: RangeInclusive<f32> = 0.5..=10.0;
/// Pack capacity override in mAh.
pub const PACK_MAH_ENV: &str = "LONGFRED_PACK_MAH";
/// Accepted pack capacities.
pub const PACK_MAH_RANGE: RangeInclusive<u16> = 100..=5000;
/// Default pack capacity (reference 1200 mAh Akyga pack).
pub const PACK_MAH_DEFAULT: u16 = 1200;
/// Charge rate override in C (charge current = rate × capacity).
pub const CHARGE_C_ENV: &str = "LONGFRED_CHARGE_C";
/// Accepted charge rates (D18: 0.5C default, 0.9C only on explicit request).
pub const CHARGE_C_RANGE: RangeInclusive<f32> = 0.5..=0.9;
/// Default charge rate.
pub const CHARGE_C_DEFAULT: f32 = 0.5;

/// Parse an optional `f32` override. Empty or missing → `Ok(None)`.
///
/// # Errors
/// Not a finite number, or outside `range`.
pub fn parse_f32_in(
    name: &str,
    raw: Option<&str>,
    range: &RangeInclusive<f32>,
) -> Result<Option<f32>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let value: f32 = raw
        .parse()
        .map_err(|_| format!("{name} must be a number, got {raw:?}"))?;
    if !value.is_finite() || !range.contains(&value) {
        return Err(format!(
            "{name} must be in {}..={}, got {value}",
            range.start(),
            range.end()
        ));
    }
    Ok(Some(value))
}

/// Parse an optional `u16` override. Empty or missing → `Ok(None)`.
///
/// # Errors
/// Not an integer, or outside `range`.
pub fn parse_u16_in(
    name: &str,
    raw: Option<&str>,
    range: &RangeInclusive<u16>,
) -> Result<Option<u16>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let value: u16 = raw
        .parse()
        .map_err(|_| format!("{name} must be an integer, got {raw:?}"))?;
    if !range.contains(&value) {
        return Err(format!(
            "{name} must be in {}..={}, got {value}",
            range.start(),
            range.end()
        ));
    }
    Ok(Some(value))
}

/// Rust source for `PACK_MAH` and `CHARGE_C` (included by the firmware's
/// power config).
///
/// # Errors
/// Invalid override values (the build must fail).
pub fn charge_consts_rs(pack_mah: Option<&str>, charge_c: Option<&str>) -> Result<String, String> {
    let mah = parse_u16_in(PACK_MAH_ENV, pack_mah, &PACK_MAH_RANGE)?;
    let rate = parse_f32_in(CHARGE_C_ENV, charge_c, &CHARGE_C_RANGE)?;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "/// Pack capacity in mAh ({}). Override: `{PACK_MAH_ENV}` / Makefile `PACK_MAH`.",
        if mah.is_some() {
            "build-time override"
        } else {
            "default"
        }
    );
    let _ = writeln!(
        s,
        "pub const PACK_MAH: u16 = {};",
        mah.unwrap_or(PACK_MAH_DEFAULT)
    );
    let _ = writeln!(
        s,
        "/// Charge rate in C ({}). Override: `{CHARGE_C_ENV}` / Makefile `CHARGE_C` (0.5..=0.9).",
        if rate.is_some() {
            "build-time override"
        } else {
            "default"
        }
    );
    let _ = writeln!(
        s,
        "pub const CHARGE_C: f32 = {:?}_f32;",
        rate.unwrap_or(CHARGE_C_DEFAULT)
    );
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_empty_means_default() {
        assert_eq!(parse_f32_in("X", None, &CHARGE_C_RANGE), Ok(None));
        assert_eq!(parse_f32_in("X", Some("  "), &CHARGE_C_RANGE), Ok(None));
        assert_eq!(parse_u16_in("X", Some(""), &PACK_MAH_RANGE), Ok(None));
    }

    #[test]
    fn charge_c_is_limited_to_half_to_point_nine() {
        assert_eq!(
            parse_f32_in(CHARGE_C_ENV, Some("0.9"), &CHARGE_C_RANGE),
            Ok(Some(0.9))
        );
        assert_eq!(
            parse_f32_in(CHARGE_C_ENV, Some("0.5"), &CHARGE_C_RANGE),
            Ok(Some(0.5))
        );
        for bad in ["0.49", "0.95", "1", "-0.5", "NaN", "inf", "fast"] {
            assert!(
                parse_f32_in(CHARGE_C_ENV, Some(bad), &CHARGE_C_RANGE).is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn pack_mah_range() {
        assert_eq!(
            parse_u16_in(PACK_MAH_ENV, Some("1100"), &PACK_MAH_RANGE),
            Ok(Some(1100))
        );
        assert!(parse_u16_in(PACK_MAH_ENV, Some("99"), &PACK_MAH_RANGE).is_err());
        assert!(parse_u16_in(PACK_MAH_ENV, Some("5001"), &PACK_MAH_RANGE).is_err());
        assert!(parse_u16_in(PACK_MAH_ENV, Some("1.2"), &PACK_MAH_RANGE).is_err());
    }

    #[test]
    fn generated_source() {
        let s = charge_consts_rs(None, None).unwrap_or_default();
        assert!(s.contains("pub const PACK_MAH: u16 = 1200;"));
        assert!(s.contains("pub const CHARGE_C: f32 = 0.5_f32;"));
        let s = charge_consts_rs(Some("1100"), Some("0.9")).unwrap_or_default();
        assert!(s.contains("pub const PACK_MAH: u16 = 1100;"));
        assert!(s.contains("pub const CHARGE_C: f32 = 0.9_f32;"));
        assert!(charge_consts_rs(None, Some("1.0")).is_err());
    }
}
