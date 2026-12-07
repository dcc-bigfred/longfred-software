//! WX3 station role: port 0 registers, MAC ID tables, the firmware role
//! commands (CMAC table checked against bytes printed by the rtw89
//! `SET_CMC_TBL_*` setters compiled from `fw.h`).
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_rtl8852b::fwdl::{H2cOut, TXWD_BODY_LEN};
use longfred_rtl8852b::h2c::H2c;
use longfred_rtl8852b::h2creg::{RF_AB, RF_B};
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::role::{self, Vif};

/// (cat, class, func, rack, dack, payload).
#[derive(Default)]
struct Cmds(Vec<(u32, u32, u32, bool, bool, Vec<u8>)>);

impl H2cOut for Cmds {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        let h = &frame[TXWD_BODY_LEN..];
        let h0 = u32::from_le_bytes(h[..4].try_into().unwrap());
        let h1 = u32::from_le_bytes(h[4..8].try_into().unwrap());
        let len = (h1 & 0x3FFF) as usize - 8;
        self.0.push((
            h0 & 3,
            (h0 >> 2) & 0x3F,
            (h0 >> 8) & 0xFF,
            h1 & (1 << 14) != 0,
            h1 & (1 << 15) != 0,
            h[8..8 + len].to_vec(),
        ));
        Ok(())
    }
}

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

const MAC: [u8; 6] = [0x00, 0xE0, 0x4C, 0x11, 0x22, 0x33];

#[test]
fn vif_init_of_a_station() {
    let mut sim = Sim::default();
    let mut out = Cmds::default();
    let mut h2c = H2c::new();
    let v = Vif::station(MAC, RF_AB);
    block_on(role::vif_init(&mut sim, &mut out, &mut h2c, &v)).unwrap();

    // port 0: no link, running, beacon space 100, TBTT 2 / 200, early 160
    let cfg = sim.r32(R_AX_PORT_CFG_P0);
    assert_eq!(cfg & B_AX_NET_TYPE_MASK, 0);
    assert_eq!(cfg & B_AX_PORT_FUNC_EN, B_AX_PORT_FUNC_EN);
    assert_eq!(
        cfg & (B_AX_TBTT_PROHIB_EN | B_AX_RX_BSSID_FIT_EN | B_AX_TSF_UDT_EN),
        0
    );
    assert_eq!(
        Sim::f(sim.r32(R_AX_BCN_SPACE_CFG_P0), B_AX_BCN_SPACE_MASK),
        100
    );
    let tbtt = sim.r32(R_AX_TBTT_PROHIB_P0);
    assert_eq!(
        (
            Sim::f(tbtt, B_AX_TBTT_SETUP_MASK),
            Sim::f(tbtt, B_AX_TBTT_HOLD_MASK)
        ),
        (2, 200)
    );
    assert_eq!(
        Sim::f(sim.r32(R_AX_BCNERLYINT_CFG_P0), B_AX_BCNERLY_MASK),
        160
    );
    assert_eq!(
        Sim::f(sim.r32(R_AX_TBTTERLYINT_CFG_P0), B_AX_TBTTERLY_MASK),
        5
    );
    // CMAC table of MAC ID 0 through the indirect window (last word)
    assert_eq!(sim.r32(R_AX_FILTER_MODEL_ADDR), CMAC_TBL_BASE_ADDR);
    assert_eq!(sim.r32(R_AX_INDIR_ACCESS_ENTRY + 28), 0x000B_8109);

    let ids: Vec<(u32, u32, u32)> = out.0.iter().map(|c| (c.0, c.1, c.2)).collect();
    assert_eq!(ids, [(1, 9, 8), (1, 8, 4), (1, 8, 0), (1, 6, 0), (1, 5, 2)]);
    assert!(out.0[0].3 && !out.0[0].4, "MACID pause: rack, no dack");
    assert!(out.0[1..].iter().all(|c| c.4), "the others with dack");
    // MACID pause: mask group 0 bit 0, not paused
    assert_eq!(words(&out.0[0].5), [0, 0, 0, 0, 1, 0, 0, 0]);
    // role maintain: create, client, station
    assert_eq!(words(&out.0[1].5), [RTW89_WIFI_ROLE_STATION << 13]);
    // join info: disconnect, no link, station
    assert_eq!(words(&out.0[2].5), [1 << 8 | RTW89_WIFI_ROLE_STATION << 26]);
    // address CAM: 64-byte entry, valid, own address, BSSID CAM 8 bytes
    let cam = words(&out.0[3].5);
    let hash = MAC.iter().fold(0u8, |h, b| h ^ b) as u32;
    assert_eq!(cam.len(), 15);
    assert_eq!(cam[1], 0x40 << 16);
    assert_eq!(cam[2], 1 | hash << 16);
    assert_eq!(cam[4], 0x114C_E000);
    assert_eq!(cam[5], 0x3322);
    assert_eq!(cam[9], 2 << 16, "security entry mode normal");
    assert_eq!((cam[12], cam[13]), (8 << 16, 0xFD));
    // CMAC table == rtw89 SET_CMC_TBL_* output (RF_AB)
    assert_eq!(
        words(&out.0[4].5),
        [
            0x80,
            0x0020_0000,
            0,
            0,
            0,
            0,
            0x0043_0000,
            0,
            0,
            0x0020_0000,
            0,
            0,
            0,
            0xE00,
            0xFFFF_0000,
            0x0F0C_0000,
            0
        ]
    );
}

#[test]
fn cmac_table_path_b_and_infra_cam() {
    // rtw89 output with antenna_tx = RF_B
    assert_eq!(words(&role::default_cmac_tbl(RF_B))[6], 0x0002_0000);
    let v = Vif {
        bssid: [0x10, 0x20, 0x30, 0x40, 0x50, 0x60],
        net_type: RTW89_NET_TYPE_INFRA as u8,
        aid: 0x1005,
        ..Vif::station(MAC, RF_AB)
    };
    let cam = words(&role::addr_cam(&v, None, None));
    let th = 0x10 ^ 0x20 ^ 0x30 ^ 0x40 ^ 0x50 ^ 0x60u32;
    assert_eq!(cam[2] & 0x6, 2 << 1, "net type infra");
    assert_eq!(cam[2] >> 24, th, "transmitter hash of the BSSID");
    assert_eq!(cam[5] >> 16, 0x2010);
    assert_eq!(cam[9] & 0xFFF, 0x005, "AID 12 bits");
    assert_eq!(cam[13] >> 16, 0x2010);
    assert_eq!(cam[14], 0x6050_4030);
    // scan address replaces the own one
    let scan = [2, 0, 0, 0, 0, 1];
    let c = words(&role::addr_cam(&v, Some(&scan), None));
    assert_eq!((c[4], c[2] >> 16 & 0xFF), (2, 3));
    assert_eq!(
        words(&role::join_info(&v, false)),
        [RTW89_NET_TYPE_INFRA << 24 | RTW89_WIFI_ROLE_STATION << 26]
    );
}

#[test]
fn assoc_tables_and_rate_adaptation() {
    // == rtw89 SET_CMC_TBL_* (assoc, station, CCK 1M floor, no HE)
    assert_eq!(
        words(&role::assoc_cmac_tbl(0)),
        [
            0x80,
            0x0600_0000,
            0,
            0,
            0,
            0,
            0,
            0x0002_0000,
            0,
            0x0600_0000,
            0xF000_0800,
            0x40,
            0,
            0x7,
            0x2000,
            0xC0F2_0000,
            0x3000_0000
        ]
    );
    // all 12 rates, no RSSI yet: CCK + OFDM, OFDM set + CCK 1 / 5.5
    let ra = words(&role::ra_legacy(0xFFF, 0));
    assert_eq!(ra, [3 << 1 | 1 << 20, 0xFF5, 0, 0]);
    // CCK only, 50 dB above floor: level 1, no RSSI mask
    let ra = words(&role::ra_legacy(0x00F, 100));
    assert_eq!(ra[..2], [1 << 1 | 1 << 18 | 1 << 20, 0xF]);
    // strong signal (60 dB): only 24..54 Mb/s
    assert_eq!(words(&role::ra_legacy(0xFFF, 120))[1], 0xF00);
}

#[test]
fn join_associate_and_leave() {
    let mut sim = Sim::default();
    let mut out = Cmds::default();
    let mut h2c = H2c::new();
    let mut v = Vif::station(MAC, RF_AB);
    let ap = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
    block_on(role::set_bssid(&mut out, &mut h2c, &mut v, ap)).unwrap();
    let legacy = role::RaPeer {
        rates: 0xFFF,
        ht: None,
    };
    block_on(role::sta_assoc(&mut out, &mut h2c, &mut v, 7, &legacy, 2)).unwrap();
    let ids: Vec<(u32, u32, u32)> = out.0.iter().map(|c| (c.0, c.1, c.2)).collect();
    assert_eq!(ids, [(1, 6, 0), (1, 5, 2), (1, 8, 0), (1, 6, 0), (2, 1, 0)]);
    assert_eq!(words(&out.0[0].5)[14], 0x6050_4030, "BSSID CAM");
    assert_eq!(
        words(&out.0[2].5),
        [RTW89_NET_TYPE_INFRA << 24 | RTW89_WIFI_ROLE_STATION << 26]
    );
    let cam = words(&out.0[3].5);
    assert_eq!((cam[2] >> 1 & 3, cam[9] & 0xFFF), (2, 7), "INFRA, AID 7");
    assert!(!out.0[4].4, "RA without dack");
    sim.w32(R_AX_BFMEE_RESP_OPTION, 0xFF);
    out.0.clear();
    block_on(role::sta_disconnect(&mut sim, &mut out, &mut h2c, &mut v)).unwrap();
    assert_eq!(
        sim.r32(R_AX_BFMEE_RESP_OPTION),
        0xF8,
        "NDPA (HT/VHT/HE) off"
    );
    assert_eq!(
        words(&out.0[1].5),
        [1 << 8 | RTW89_WIFI_ROLE_STATION << 26],
        "join info: disconnected"
    );
    assert_eq!(v.net_type, 0);
}

/// WX7: our HT capabilities (`rtw89_init_ht_cap` without `MAX_AMSDU`).
#[test]
fn ht_capabilities_by_streams() {
    let one = role::ht_caps(1);
    assert_eq!(one.ht_cap, 0x11E3);
    assert_eq!((one.ampdu, one.ht_mcs, one.ht_mcs2), (3, 0xFF, 0));
    assert_eq!(one.ht_highest, 150);
    let two = role::ht_caps(2);
    assert_eq!((two.ht_mcs2, two.ht_highest), (0xFF, 300));
    assert!(two.vht_cap.is_none());
}

/// WX7: mac80211 keeps the AP's HT intersected with ours.
#[test]
fn ht_peer_intersection() {
    let ours = role::ht_caps(2);
    // AP: LDPC, 20/40, SGI 20, RX STBC 1, greenfield; one stream
    let ap = role::HtPeer::of(0x0133, [0xFF, 0], ours.ht_cap, [0xFF, 0xFF]);
    // greenfield dropped (not ours), RX STBC kept (we send STBC)
    assert_eq!(ap.cap, 0x0123);
    assert_eq!((ap.mcs, ap.rx_nss()), ([0xFF, 0], 1));
    // AP that sends STBC: kept, we receive one stream of it
    let tx = role::HtPeer::of(0x0080, [0xFF, 0xFF], ours.ht_cap, [0xFF, 0]);
    assert_eq!(tx.cap, 0x0080);
    assert_eq!(tx.rx_nss(), 1, "our second stream absent");
}

/// WX7: `rtw89_phy_ra_sta_update` for an HT AP with two streams.
#[test]
fn ra_with_ht_two_streams() {
    let ours = role::ht_caps(2);
    let ht = role::HtPeer::of(0x0123, [0xFF, 0xFF], ours.ht_cap, [0xFF, 0xFF]);
    let p = role::RaPeer {
        rates: 0xFFF,
        ht: Some(ht),
    };
    // association, no RSSI: modes CCK | OFDM | HT, SGI / LDPC / STBC,
    // two streams, all fields; HT 1SS + 2SS, OFDM 6M, CCK 1M / 5.5M
    let ra = words(&role::ra_of(0, &p, 2, 0, true));
    assert_eq!(ra, [0x01F0_000E, 0xFF0F_F015, 0, 0]);
    assert_eq!(Sim::f(ra[0], RTW89_H2C_RA_W0_MODE), 7);
    assert_eq!(Sim::f(ra[0], RTW89_H2C_RA_W0_SS_NUM), 1);
    // one TX path: one stream, no 2SS rates
    let ra = words(&role::ra_of(0, &p, 1, 0, true));
    assert_eq!(Sim::f(ra[0], RTW89_H2C_RA_W0_SS_NUM), 0);
    assert_eq!(ra[1], 0x000F_F015);
    // track update at 60 dB: RSSI mask (level 5), no start level / UPD_ALL
    let ra = words(&role::ra_of(0, &p, 2, 120, false));
    assert_eq!(ra, [0x01E0_000E, 0xFF0F_0000, 0, 0]);
    // legacy wrapper unchanged by the HT path
    assert_eq!(
        role::ra_legacy(0xFFF, 0),
        role::ra_of(
            0,
            &role::RaPeer {
                rates: 0xFFF,
                ht: None
            },
            2,
            0,
            true
        )
    );
}

/// WX7: static BA CAM (`bacam_num` 2) and `rtw89_fw_h2c_ba_cam` (V0).
#[test]
fn ba_cam_entries_and_commands() {
    assert_eq!(
        words(&role::ba_cam_cmd(0, 0, Some((0, 100, 64)))),
        [0x0640_0003, 0]
    );
    assert_eq!(
        words(&role::ba_cam_cmd(3, 1, Some((5, 0xFFF, 256)))),
        [0xFFF4_0357, 0]
    );
    assert_eq!(words(&role::ba_cam_cmd(3, 1, None)), [0x304, 0]);

    let mut cam = role::BaCam::default();
    assert_eq!(cam.acquire(3), Some(0));
    assert_eq!(cam.acquire(6), Some(1));
    assert_eq!(cam.acquire(2), None, "full, not TID 0 / 5");
    assert_eq!(cam.acquire(0), Some(0), "TID 0 takes TID 3's entry");
    assert_eq!(cam.acquire(5), Some(1));
    assert_eq!(cam.acquire(0), Some(0), "held already");
    assert_eq!(cam.release(3), None);
    assert_eq!(cam.tids().collect::<Vec<_>>(), [0, 5]);

    let mut out = Cmds::default();
    let mut h2c = H2c::new();
    let mut cam = role::BaCam::default();
    block_on(role::rx_ba(
        &mut out,
        &mut h2c,
        &mut cam,
        0,
        6,
        Some((10, 8)),
    ))
    .unwrap();
    block_on(role::rx_ba(&mut out, &mut h2c, &mut cam, 0, 6, None)).unwrap();
    // stop without an entry: no command
    block_on(role::rx_ba(&mut out, &mut h2c, &mut cam, 0, 6, None)).unwrap();
    assert_eq!(out.0.len(), 2);
    let c = &out.0[0];
    // (sequence 0 always asks for a receive ACK, `rtw89_h2c_pkt_set_hdr`)
    assert_eq!((c.0, c.1, c.2, c.4), (1, 0xC, 0, true));
    assert!(!out.0[1].3, "no receive ACK asked");
    assert_eq!(words(&c.5), [3 | 6 << 4 | 10 << 20, 0]);
    assert_eq!(words(&out.0[1].5), [0, 0]);
}
