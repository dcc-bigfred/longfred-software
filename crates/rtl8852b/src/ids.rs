//! USB IDs of RTL8852BU / RTL8832BU adapters (rtw89 `rtw8852bu.c`).

/// TP-Link Archer TX20U Nano (the reference adapter, plan v1b D32).
pub const ARCHER_TX20U_NANO: (u16, u16) = (0x35BC, 0x0108);

/// (VID, PID) pairs.
pub const DEVICES: [(u16, u16); 15] = [
    (0x0BDA, 0xB832), // Realtek
    (0x0BDA, 0xB83A),
    (0x0BDA, 0xB852),
    (0x0BDA, 0xB85A),
    (0x0BDA, 0xA85B),
    (0x0586, 0x3428), // ZyXEL
    (0x0B05, 0x1A62), // ASUS
    (0x0B05, 0x1CB6),
    (0x0DB0, 0x6931), // MSI
    (0x0DB0, 0xF0C8),
    (0x2001, 0x3327), // D-Link
    (0x3574, 0x6121),
    (0x35BC, 0x0100), // TP-Link
    (0x35BC, 0x0108), // TP-Link Archer TX20U Nano
    (0x7392, 0x6822), // Edimax
];

/// `true` for an RTL8852BU / RTL8832BU adapter.
#[must_use]
pub fn is_rtl8852b(vid: u16, pid: u16) -> bool {
    DEVICES.contains(&(vid, pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archer_tx20u_nano_is_listed() {
        assert!(is_rtl8852b(ARCHER_TX20U_NANO.0, ARCHER_TX20U_NANO.1));
        assert!(
            !is_rtl8852b(0x2357, 0x011E),
            "RTL8811AU is the other driver"
        );
    }
}
