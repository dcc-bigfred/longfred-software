//! HT / VHT for a station (what mac80211 negotiates for a `SoftMAC` chip):
//! the AP's capability and operation elements, the operating channel
//! (`ieee80211_chandef_ht_oper` / `vht_oper` with our policy: 20 MHz on
//! 2.4 GHz, up to 80 MHz on 5 GHz), our capability elements and WMM.

use crate::mgmt::find_ie;

/// HT / VHT seen in a beacon or probe response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhyInfo {
    /// WMM parameter / information element present (quality of service).
    pub wmm: bool,
    /// HT capability information (`None` = no HT).
    pub ht_cap: Option<u16>,
    /// RX MCS bitmap byte 0 (MCS 0–7) and byte 1 (MCS 8–15).
    pub ht_mcs: u8,
    pub ht_mcs2: u8,
    /// HT operation: secondary channel offset (1 above, 3 below) and
    /// "STA channel width" (any width allowed).
    pub ht_sec: u8,
    pub ht_any_width: bool,
    /// VHT capability information (`None` = no VHT).
    pub vht_cap: Option<u32>,
    /// VHT RX MCS map.
    pub vht_map: u16,
    /// VHT operation: channel width (1 = 80 MHz) and center segment 0.
    pub vht_width: u8,
    pub vht_seg0: u8,
}

const WMM_OUI: [u8; 4] = [0x00, 0x50, 0xF2, 0x02];

/// Parse the HT / VHT / WMM elements of a beacon body.
#[must_use]
pub fn parse(ies: &[u8]) -> PhyInfo {
    let mut p = PhyInfo::default();
    if let Some(h) = find_ie(ies, 45).filter(|h| h.len() >= 4) {
        p.ht_cap = Some(u16::from_le_bytes([h[0], h[1]]));
        p.ht_mcs = h[3];
        p.ht_mcs2 = h.get(4).copied().unwrap_or(0);
    }
    if let Some(o) = find_ie(ies, 61).filter(|o| o.len() >= 2) {
        p.ht_sec = o[1] & 3;
        p.ht_any_width = o[1] & 4 != 0;
    }
    if let Some(v) = find_ie(ies, 191).filter(|v| v.len() >= 6) {
        p.vht_cap = Some(u32::from_le_bytes([v[0], v[1], v[2], v[3]]));
        p.vht_map = u16::from_le_bytes([v[4], v[5]]);
    }
    if let Some(o) = find_ie(ies, 192).filter(|o| o.len() >= 2) {
        p.vht_width = o[0];
        p.vht_seg0 = o[1];
    }
    let mut rest = ies;
    while rest.len() >= 2 {
        let n = 2 + usize::from(rest[1]);
        if rest[0] == 221 && rest.get(2..6) == Some(&WMM_OUI[..]) {
            p.wmm = true;
        }
        rest = rest.get(n..).unwrap_or(&[]);
    }
    p
}

/// Channel width in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    /// Legacy (no HT).
    NoHt,
    W20,
    W40,
    W80,
}

/// Operating channel: primary, center of the whole width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChanDef {
    pub primary: u8,
    pub center: u8,
    pub width: Width,
}

/// Station capabilities of a chip (constants of its driver).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhyCaps {
    /// HT capability information (40 MHz bits included; removed on 2.4 GHz).
    pub ht_cap: u16,
    /// A-MPDU parameters (max length exponent, density).
    pub ampdu: u8,
    /// RX MCS bitmap byte 0 (one stream) and byte 1 (second stream).
    pub ht_mcs: u8,
    pub ht_mcs2: u8,
    /// HT RX highest rate (Mb/s).
    pub ht_highest: u16,
    /// VHT capability information (`None` = no VHT).
    pub vht_cap: Option<u32>,
    pub vht_map: u16,
    pub vht_highest: u16,
}

/// HT cap bits removed on 2.4 GHz (we stay at 20 MHz there): supported
/// width 20/40, DSSS/CCK in 40 MHz, short GI 40.
const HT_40_BITS: u16 = 1 << 1 | 1 << 12 | 1 << 6;

/// Operating channel with `bss` (`primary` from its DS / HT element):
/// HT only with WMM, 20 MHz on 2.4 GHz, 40 MHz from the HT operation,
/// 80 MHz from the VHT operation when both sides do VHT.
#[must_use]
pub fn chandef(p: &PhyInfo, primary: u8, ours: Option<&PhyCaps>) -> ChanDef {
    let def = |width, center| ChanDef {
        primary,
        center,
        width,
    };
    let Some(caps) = ours else {
        return def(Width::NoHt, primary);
    };
    if p.ht_cap.is_none() || !p.wmm {
        return def(Width::NoHt, primary);
    }
    if primary <= 14 || caps.ht_cap & 1 << 1 == 0 {
        return def(Width::W20, primary);
    }
    let c40 = match (p.ht_sec, p.ht_any_width) {
        (1, true) => Some(primary + 2),
        (3, true) => Some(primary - 2),
        _ => None,
    };
    let Some(c40) = c40 else {
        return def(Width::W20, primary);
    };
    if p.vht_cap.is_some()
        && caps.vht_cap.is_some()
        && p.vht_width == 1
        && primary.abs_diff(p.vht_seg0) <= 6
    {
        return def(Width::W80, p.vht_seg0);
    }
    def(Width::W40, c40)
}

/// HT capabilities, VHT capabilities and the WMM information element for
/// a (re)association request to a BSS with `p` on `chan` (appended to
/// `out`; nothing without HT/WMM).
pub fn sta_elems<const N: usize>(
    caps: &PhyCaps,
    p: &PhyInfo,
    chan: &ChanDef,
    out: &mut heapless::Vec<u8, N>,
) {
    if chan.width == Width::NoHt {
        return;
    }
    let mut ht = caps.ht_cap;
    if chan.primary <= 14 {
        ht &= !HT_40_BITS;
    }
    let mut e = [0u8; 28];
    e[0] = 45;
    e[1] = 26;
    e[2..4].copy_from_slice(&ht.to_le_bytes());
    e[4] = caps.ampdu;
    e[5] = caps.ht_mcs;
    e[6] = caps.ht_mcs2;
    e[15..17].copy_from_slice(&caps.ht_highest.to_le_bytes());
    e[17] = 0x01; // TX MCS set defined
    let _ = out.extend_from_slice(&e);
    if let (Some(v), Some(_), false) = (caps.vht_cap, p.vht_cap, chan.primary <= 14) {
        let mut e = [0u8; 14];
        e[0] = 191;
        e[1] = 12;
        e[2..6].copy_from_slice(&v.to_le_bytes());
        e[6..8].copy_from_slice(&caps.vht_map.to_le_bytes());
        e[8..10].copy_from_slice(&caps.vht_highest.to_le_bytes());
        e[10..12].copy_from_slice(&caps.vht_map.to_le_bytes());
        e[12..14].copy_from_slice(&caps.vht_highest.to_le_bytes());
        let _ = out.extend_from_slice(&e);
    }
    // WMM information element (version 1, no U-APSD).
    let _ = out.extend_from_slice(&[221, 7, 0x00, 0x50, 0xF2, 0x02, 0x00, 0x01, 0x00]);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    use super::*;

    const CAPS: PhyCaps = PhyCaps {
        ht_cap: 0x1162,
        ampdu: 0x1F,
        ht_mcs: 0xFF,
        ht_mcs2: 0,
        ht_highest: 150,
        vht_cap: Some(0x0380_0120),
        vht_map: 0xFFFE,
        vht_highest: 390,
    };

    fn ap(sec: u8, vht_width: u8, seg0: u8) -> PhyInfo {
        PhyInfo {
            wmm: true,
            ht_cap: Some(0x016E),
            ht_mcs: 0xFF,
            ht_mcs2: 0,
            ht_sec: sec,
            ht_any_width: true,
            vht_cap: Some(0x0F80_0032),
            vht_map: 0xFFFA,
            vht_width,
            vht_seg0: seg0,
        }
    }

    #[test]
    fn channel_width_policy() {
        // 5 GHz, primary 36, VHT 80 centered on 42.
        let c = chandef(&ap(1, 1, 42), 36, Some(&CAPS));
        assert_eq!((c.width, c.center), (Width::W80, 42));
        // HT 40 below.
        assert_eq!(chandef(&ap(3, 0, 0), 40, Some(&CAPS)).center, 38);
        // 2.4 GHz: 20 MHz; no WMM: legacy; no caps: legacy.
        assert_eq!(chandef(&ap(1, 0, 0), 6, Some(&CAPS)).width, Width::W20);
        let mut no_wmm = ap(1, 1, 42);
        no_wmm.wmm = false;
        assert_eq!(chandef(&no_wmm, 36, Some(&CAPS)).width, Width::NoHt);
        assert_eq!(chandef(&ap(1, 1, 42), 36, None).width, Width::NoHt);
    }

    #[test]
    fn elements_for_2g_and_5g() {
        let mut v: heapless::Vec<u8, 64> = heapless::Vec::new();
        let c = chandef(&ap(0, 0, 0), 6, Some(&CAPS));
        sta_elems(&CAPS, &ap(0, 0, 0), &c, &mut v);
        // HT (no 40 MHz bits) + WMM, no VHT on 2.4 GHz.
        assert_eq!((v[0], v[1]), (45, 26));
        assert_eq!(u16::from_le_bytes([v[2], v[3]]) & HT_40_BITS, 0);
        assert_eq!(v[28], 221);
        v.clear();
        let c = chandef(&ap(1, 1, 42), 36, Some(&CAPS));
        sta_elems(&CAPS, &ap(1, 1, 42), &c, &mut v);
        assert_eq!(u16::from_le_bytes([v[2], v[3]]), 0x1162);
        assert_eq!((v[28], v[29]), (191, 12));
        let parsed = parse(&v);
        assert_eq!(
            (parsed.ht_cap, parsed.vht_map, parsed.wmm),
            (Some(0x1162), 0xFFFE, true)
        );
    }
}
