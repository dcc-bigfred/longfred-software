//! Fixed-point display of `f32` values. `core`'s float formatting pulls in
//! ~9 KiB of tables and code; logs and screens only need a few decimals of
//! small values.

use core::fmt;

/// `value` with `places` decimals (rounded half away from zero; values
/// beyond ±2^31 / 10^places saturate).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fixed {
    pub value: f32,
    pub places: u8,
}

impl Fixed {
    #[must_use]
    pub const fn new(value: f32, places: u8) -> Self {
        Self { value, places }
    }
}

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let places = u32::from(self.places.min(6));
        let scale = 10i64.pow(places);
        // Scale and round without `f32::round` (not in `core`).
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "saturating float → int"
        )]
        let scaled = {
            let s = self.value * scale as f32;
            (if s < 0.0 { s - 0.5 } else { s + 0.5 }) as i64
        };
        let sign = if scaled < 0 { "-" } else { "" };
        let a = scaled.unsigned_abs();
        let (int, frac) = (a / scale.unsigned_abs(), a % scale.unsigned_abs());
        if places == 0 {
            write!(f, "{sign}{int}")
        } else {
            write!(f, "{sign}{int}.{frac:0width$}", width = places as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::Fixed;
    use std::format;

    #[test]
    fn decimals_and_rounding() {
        assert_eq!(format!("{}", Fixed::new(3.7625, 4)), "3.7625");
        assert_eq!(format!("{}", Fixed::new(3.76, 1)), "3.8");
        assert_eq!(format!("{}", Fixed::new(0.5, 2)), "0.50");
        assert_eq!(format!("{}", Fixed::new(-1.25, 1)), "-1.3");
        assert_eq!(format!("{}", Fixed::new(-0.04, 1)), "0.0");
        assert_eq!(format!("{}", Fixed::new(12.0, 0)), "12");
    }
}
