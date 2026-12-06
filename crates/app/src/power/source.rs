//! What powers the board, chosen at build time (plan v1a D52).
//!
//! The battery task of the chip crate reads the cell voltage and asks its
//! [`PowerSource`] for the percent curve and whether USB power is present.
//! Each image links one implementation only: a Li-Po image has no AAA code
//! and an AAA image has no charger driver.

use super::charger;
use super::state::BatteryCurve;

/// Battery behind the voltage divider.
pub trait PowerSource {
    /// Voltage → percent.
    const CURVE: BatteryCurve;

    /// USB power present: the UI shows the charging icon and a low cell does
    /// not put the handset to sleep.
    fn charging(&self) -> bool;
}

/// Li-Po charged by the SGM41511 (LongFred v1a / v1b): VREG 4.112 V, USB
/// presence from the charger status ([`charger::CHARGER`]).
pub struct ChargerLipo;

impl PowerSource for ChargerLipo {
    const CURVE: BatteryCurve = BatteryCurve::LIPO_VREG_4V112;

    fn charging(&self) -> bool {
        charger::usb_present()
    }
}

/// 3×AAA on LongFred v1a (JP6 / JP7 on AAA): never charged; the charger is
/// not powered from the cells and its driver is not in the image.
pub struct AaaCells;

impl PowerSource for AaaCells {
    const CURVE: BatteryCurve = BatteryCurve::AAA3;

    fn charging(&self) -> bool {
        false
    }
}
