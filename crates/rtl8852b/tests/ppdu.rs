//! WX3 PPDU status: header, IE00 / IE01, RPL → RSSI conversion, CFO, MAC
//! info offset, the station RSSI average, RX descriptor fields.
#![allow(clippy::unwrap_used)]

use longfred_rtl8852b::ppdu::{EwmaRssi, RxDesc, StaRx, parse_ppdu_status};

fn w(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_le_bytes());
}

/// PHY header (IE map, RSSI avg / A / B) + one IE01 (32 bytes) or IE00
/// (16 bytes).
fn phy(ie_map: u32, avg: u32, a: u32, b: u32, ie: &[u32]) -> Vec<u8> {
    let len = 8 + ie.len() * 4;
    let mut v = Vec::new();
    w(&mut v, ie_map | 0x80 | ((len as u32 / 8) << 8) | avg << 24);
    w(&mut v, a | b << 8);
    for &x in ie {
        w(&mut v, x);
    }
    v
}

fn ofdm_ie(rpl: u32, cfo: i16) -> [u32; 8] {
    let mut ie = [0u32; 8];
    ie[0] = 1 | rpl << 8;
    ie[1] = ((cfo as u16 as u32) & 0xFFF) << 8;
    ie
}

fn desc(a1: bool, rate: u32, ppdu_cnt: u32) -> RxDesc {
    RxDesc {
        pkt_type: 1,
        addr1_match: a1,
        data_rate: rate as u16,
        ppdu_cnt: ppdu_cnt as u8,
        ..RxDesc::default()
    }
}

#[test]
fn ofdm_to_us_rssi_and_cfo() {
    let st = phy(12, 100, 96, 104, &ofdm_ie(110, -20));
    let p = parse_ppdu_status(&desc(true, 4, 3), &st).unwrap();
    assert!(p.valid);
    // RPL 110 − RSSI avg 100: +10 on both paths
    assert_eq!((p.rssi_avg, p.rssi), (110, [106, 114]));
    assert_eq!(p.cfo, Some(-20));
    assert_eq!(p.signal_dbm(), 57 - 110);
    assert!(p.for_station(0) && !p.for_station(1));
    // CCK rate: no CFO, no RPL from IE01
    let p = parse_ppdu_status(&desc(true, 1, 3), &st).unwrap();
    assert_eq!(p.cfo, None);
}

#[test]
fn cck_rpl_and_bad_headers() {
    // IE00 (16 bytes): RPL 9 bits at [15:7] = 200 → 100
    let st = phy(11, 90, 90, 80, &[200 << 7, 0, 0, 0]);
    let p = parse_ppdu_status(&desc(true, 0, 1), &st).unwrap();
    assert_eq!((p.rssi_avg, p.rssi), (100, [100, 90]));
    // IE map below RTW89_CCK_PKT: header RSSI kept, not parsed
    let st = phy(3, 90, 90, 80, &[200 << 7, 0, 0, 0]);
    let p = parse_ppdu_status(&desc(true, 0, 1), &st).unwrap();
    assert!(!p.valid);
    assert_eq!(p.rssi_avg, 90);
    // not valid / length mismatch / IE past the end
    let mut st = phy(11, 90, 90, 80, &[0; 4]);
    st[0] &= !0x80;
    assert!(parse_ppdu_status(&desc(true, 0, 1), &st).is_none());
    let mut st = phy(11, 90, 90, 80, &[0; 4]);
    st.extend([0; 8]);
    assert!(parse_ppdu_status(&desc(true, 0, 1), &st).is_none());
    let st = phy(12, 90, 90, 80, &[1, 0]);
    assert!(!parse_ppdu_status(&desc(true, 4, 1), &st).unwrap().valid);
}

#[test]
fn mac_info_then_phy_status() {
    // rxinfo: 1 user (padded to 2), no RX counters, no PLCP; user: MAC ID
    // valid, data
    let mut p = Vec::new();
    w(&mut p, 1);
    w(&mut p, 0);
    w(&mut p, 0x1 | 0x2);
    w(&mut p, 0);
    p.extend(phy(12, 100, 100, 100, &ofdm_ie(104, 8)));
    let d = RxDesc {
        mac_info_valid: true,
        ..desc(true, 4, 2)
    };
    let s = parse_ppdu_status(&d, &p).unwrap();
    assert!(s.has_data && !s.has_bcn);
    assert_eq!((s.rssi_avg, s.cfo), (104, Some(8)));
    // five users: more than ppdu_max_usr
    p[0] = 5;
    assert!(parse_ppdu_status(&d, &p).is_none());
}

#[test]
fn rssi_average_and_descriptor() {
    let mut e = EwmaRssi::default();
    e.add(100);
    assert_eq!(e.read(), 100);
    e.add(116); // (100·15 + 116) / 16
    assert_eq!(e.read(), 101);
    let mut sta = StaRx::default();
    let st = phy(12, 100, 96, 104, &ofdm_ie(110, 0));
    sta.update(&parse_ppdu_status(&desc(true, 4, 0), &st).unwrap());
    assert_eq!((sta.avg_rssi.read(), sta.rssi[1].read()), (110, 114));
    // long descriptor: management frame, MAC ID 0, PPDU 5, A1 match
    let mut d = [0u8; 32];
    d[..4].copy_from_slice(&(1u32 << 31).to_le_bytes());
    d[4..8].copy_from_slice(&(5u32 << 4 | 4 << 16).to_le_bytes());
    d[12..16].copy_from_slice(&1u32.to_le_bytes());
    d[20..24].copy_from_slice(&(3u32 << 16).to_le_bytes());
    let r = RxDesc::parse(&d);
    assert!(r.long && r.addr1_match && r.wants_ppdu());
    assert_eq!(
        (r.ppdu_cnt, r.data_rate, r.frame_type, r.mac_id),
        (5, 4, 0, 3)
    );
    d[16] = 1; // control frame: no PPDU status wait
    assert!(!RxDesc::parse(&d).wants_ppdu());
}
