//! USB identities (driver `aicwf_usb.h`, `aic_compat_8800d80.h`).

/// AIC vendor id.
pub const VID_AIC: u16 = 0xA69C;
/// Second AIC vendor id (D80X2 family).
pub const VID_AIC_V2: u16 = 0x368B;

/// Chip family behind a VID/PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// AIC8800DC / DW — firmware in ROM, host sends patches (TX1U Nano = DW).
    DcDw,
    /// AIC8800D80 / D81 / D40 / D41 — host sends the full `fmacfw`.
    D80,
}

/// Wi-Fi-mode identities we drive. Everything else is rejected (§9.1).
#[must_use]
pub const fn family(vid: u16, pid: u16) -> Option<Family> {
    match (vid, pid) {
        (VID_AIC, 0x88DC | 0x88DD) => Some(Family::DcDw),
        (VID_AIC, 0x8D80 | 0x8D81 | 0x8D40 | 0x8D41) => Some(Family::D80),
        _ => None,
    }
}

/// Mass-storage ("driver CD") identity that must be ejected first.
/// [DO WERYFIKACJI z TX1U: `lsusb` przed eject.]
#[must_use]
pub const fn is_msc_mode(vid: u16, pid: u16) -> bool {
    vid == VID_AIC && pid == 0x5721
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list() {
        assert_eq!(family(0xA69C, 0x88DD), Some(Family::DcDw));
        assert_eq!(family(0xA69C, 0x8D80), Some(Family::D80));
        assert_eq!(family(0x0BDA, 0x8179), None);
        assert!(is_msc_mode(0xA69C, 0x5721));
        assert_eq!(family(0xA69C, 0x5721), None);
    }
}
