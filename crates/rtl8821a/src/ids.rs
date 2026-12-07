//! USB IDs of RTL8811AU / RTL8821AU adapters, as in rtw88 `rtw8821au.c`
//! (`rtw_8821au_id_table`). No mass-storage mode is listed for this family
//! [DO WERYFIKACJI z T2U Nano].

/// TP-Link Archer T2U Nano (the reference adapter, plan v1b D26).
pub const ARCHER_T2U_NANO: (u16, u16) = (0x2357, 0x011E);

/// (VID, PID) pairs.
pub const DEVICES: [(u16, u16); 26] = [
    (0x0BDA, 0x0811), // Realtek
    (0x0BDA, 0x0820),
    (0x0BDA, 0x0821),
    (0x0BDA, 0x8822),
    (0x0BDA, 0x0823),
    (0x0BDA, 0xA811),
    (0x0411, 0x0242), // Buffalo
    (0x0411, 0x029B),
    (0x04BB, 0x0953), // I-O DATA
    (0x056E, 0x4007), // ELECOM
    (0x056E, 0x400E),
    (0x056E, 0x400F),
    (0x0846, 0x9052), // Netgear
    (0x0E66, 0x0023), // Hawking
    (0x2001, 0x3314), // D-Link
    (0x2001, 0x3318),
    (0x2019, 0xAB32), // Planex
    (0x20F4, 0x804B), // TRENDnet
    (0x2357, 0x011E), // TP-Link (Archer T2U Nano)
    (0x2357, 0x011F),
    (0x2357, 0x0120),
    (0x3823, 0x6249), // Obihai
    (0x7392, 0xA811), // Edimax
    (0x7392, 0xA812),
    (0x7392, 0xA813),
    (0x7392, 0xB611),
];

/// `true` for an RTL8811AU / RTL8821AU adapter.
#[must_use]
pub fn is_rtl8821a(vid: u16, pid: u16) -> bool {
    DEVICES.contains(&(vid, pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archer_t2u_nano_is_listed() {
        assert!(is_rtl8821a(ARCHER_T2U_NANO.0, ARCHER_T2U_NANO.1));
        assert!(!is_rtl8821a(0xA69C, 0x88DD), "AIC8800DW is not ours");
    }
}
