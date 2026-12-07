//! WX6 Soft-AP role: `change_interface` + `start_ap`, a client added and
//! removed, keys (CMAC tables checked against bytes printed by the rtw89
//! `SET_CMC_TBL_*` setters compiled from `fw.h` for an AP vif and its
//! client with MAC ID 3).
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_80211::softap::ApKey;
use longfred_rtl8852b::ap::{self, Client};
use longfred_rtl8852b::fwdl::{H2cOut, TXWD_BODY_LEN};
use longfred_rtl8852b::h2c::H2c;
use longfred_rtl8852b::h2creg::RF_AB;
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

impl Cmds {
    fn ids(&self) -> Vec<(u32, u32, u32)> {
        self.0.iter().map(|c| (c.0, c.1, c.2)).collect()
    }
    fn w(&self, i: usize) -> Vec<u32> {
        words(&self.0[i].5)
    }
}

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

const MAC: [u8; 6] = [0x00, 0xE0, 0x4C, 0x11, 0x22, 0x33];
const STA: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

/// rtw89 `assoc_cmac_tbl` of the AP vif (MAC ID 0, no station).
const ASSOC_AP: [u32; 17] = [
    0x80,
    0x0600_0000,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0x0600_0000,
    0xF000_0800,
    0x40,
    0,
    0x1007,
    0,
    0xC0F2_0000,
    0x3000_0000,
];

const ROLE_CL: (u32, u32, u32) = (1, 8, 4);
const JOIN: (u32, u32, u32) = (1, 8, 0);
const CAM: (u32, u32, u32) = (1, 6, 0);
const CMAC: (u32, u32, u32) = (1, 5, 2);
const PAUSE: (u32, u32, u32) = (1, 9, 8);

fn started() -> (Sim, Cmds, H2c, Vif) {
    let mut sim = Sim::default();
    let mut out = Cmds::default();
    let mut h2c = H2c::new();
    let mut v = Vif::station(MAC, RF_AB);
    block_on(role::vif_init(&mut sim, &mut out, &mut h2c, &v)).unwrap();
    out.0.clear();
    block_on(ap::start(&mut sim, &mut out, &mut h2c, &mut v, 100, 2)).unwrap();
    (sim, out, h2c, v)
}

#[test]
fn station_becomes_an_access_point() {
    let (sim, out, _, v) = started();
    assert!(v.is_ap());
    assert_eq!(v.bssid, MAC);
    assert_eq!(
        out.ids(),
        [
            // vif deinit
            ROLE_CL, CAM, // vif init as AP
            PAUSE, ROLE_CL, JOIN, CAM, CMAC, // start_ap
            CMAC, ROLE_CL, JOIN, CAM
        ]
    );
    // station role removed, its CAM entry and BSSID CAM invalid
    assert_eq!(
        out.w(0),
        [RTW89_ROLE_REMOVE << 10 | RTW89_WIFI_ROLE_STATION << 13]
    );
    let gone = out.w(1);
    assert_eq!((gone[2] & 1, gone[13] & 1), (0, 0));
    // AP role created, then type change
    let ap_role = RTW89_SELF_ROLE_AP << 8 | RTW89_WIFI_ROLE_AP << 13;
    assert_eq!(out.w(3), [ap_role]);
    assert_eq!(out.w(8), [ap_role | RTW89_ROLE_TYPE_CHANGE << 10]);
    // join info: AP mode, disconnected (no station yet)
    let join = out.w(9)[0];
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_NET_TYPE), 3);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_OP), 1);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_SELF_ROLE), 1);
    // CAM: valid, AP net type, transmitter = BSSID = own address
    let cam = out.w(10);
    let hash = u32::from(MAC.iter().fold(0u8, |h, b| h ^ b));
    assert_eq!(cam[2], 1 | 3 << 1 | hash << 16 | hash << 24);
    assert_eq!(cam[9] & 0xFFF, 0, "no AID");
    assert_eq!(cam[14], 0x3322_114C);
    // default CMAC of the AP: DCM cleared (rtw89 w13 0x1e00)
    assert_eq!(out.w(6)[13], 0x1E00);
    assert_eq!(out.w(7), ASSOC_AP);
    // port 0: AP, beacons sent, DTIM 2, interval 100
    let cfg = sim.r32(R_AX_PORT_CFG_P0);
    assert_eq!(Sim::f(cfg, B_AX_NET_TYPE_MASK), 3);
    assert_eq!(cfg & B_AX_BCNTX_EN, B_AX_BCNTX_EN);
    assert_eq!(cfg & B_AX_PORT_FUNC_EN, B_AX_PORT_FUNC_EN);
    assert_eq!(
        Sim::f(sim.r32(R_AX_DTIM_CTRL_P0 & !3) >> 16, B_AX_DTIM_NUM_MASK),
        2
    );
    assert_eq!(
        Sim::f(sim.r32(R_AX_BCN_SPACE_CFG_P0), B_AX_BCN_SPACE_MASK),
        100
    );
}

#[test]
fn client_added_keyed_and_removed() {
    let (_, mut out, mut h2c, mut v) = started();
    out.0.clear();
    let mut c = Client {
        mac: STA,
        mac_id: 3,
        aid: 1,
        ..Client::default()
    };
    block_on(ap::client_add(&mut out, &mut h2c, &v, &c, 0xFFF)).unwrap();
    assert_eq!(
        out.ids(),
        [PAUSE, ROLE_CL, CMAC, CMAC, JOIN, CAM, (2, 1, 0)]
    );
    assert_eq!(out.w(0), [0, 0, 0, 0, 1 << 3, 0, 0, 0]);
    assert_eq!(
        out.w(1),
        [3 | RTW89_SELF_ROLE_AP_CLIENT << 8 | RTW89_WIFI_ROLE_AP << 13]
    );
    // == rtw89 default / assoc tables of client 3
    assert_eq!(
        out.w(2),
        [
            0x83,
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
            0x1E00,
            0xFFFF_0000,
            0x0F0C_0000,
            0
        ]
    );
    let mut assoc = ASSOC_AP;
    assoc[0] = 0x83;
    assoc[14] = 0x2000;
    assert_eq!(out.w(3), assoc);
    let join = out.w(4)[0];
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_MACID), 3);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_OP), 0);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_NET_TYPE), 3);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_SELF_ROLE), 2);
    let cam = out.w(5);
    let th = u32::from(STA.iter().fold(0u8, |h, b| h ^ b));
    assert_eq!(Sim::f(cam[1], ADDR_CAM_W1_IDX), 3);
    assert_eq!(cam[2] & 1, 1);
    assert_eq!(cam[2] >> 24, th, "transmitter: the client");
    assert_eq!(Sim::f(cam[8], ADDR_CAM_W8_MACID), 3);
    assert_eq!(cam[9] & 0xFFF, 1, "AID");
    assert_eq!(cam[14], 0x3322_114C, "BSSID CAM of the AP");
    assert_eq!(Sim::f(out.w(6)[0], RTW89_H2C_RA_W0_MACID), 3);

    // keys: group 1 on the AP's entry, pairwise on the client's
    out.0.clear();
    let g = ApKey::Group {
        index: 1,
        key: [7; 16],
    };
    let i = block_on(ap::set_key(&mut out, &mut h2c, &mut v, None, &g)).unwrap();
    assert_eq!(i, 2);
    let p = ApKey::Pairwise {
        mac: STA,
        tk: [9; 16],
    };
    let i = block_on(ap::set_key(&mut out, &mut h2c, &mut v, Some(&mut c), &p)).unwrap();
    assert_eq!(i, ap::client_sec_cam(3));
    assert_eq!(out.ids(), [(1, 10, 1), CAM, (1, 10, 1), CAM]);
    assert_eq!(out.w(0)[0] & 0xFF, 2);
    let own = out.w(1);
    assert_eq!(Sim::f(own[8], ADDR_CAM_W8_MACID), 0);
    assert_eq!(Sim::f(own[10], ADDR_CAM_W10_SEC_ENT_VALID), 1 << 2);
    assert_eq!(Sim::f(own[10], ADDR_CAM_W10_SEC_ENT2), 2);
    let cl = out.w(3);
    assert_eq!(Sim::f(cl[1], ADDR_CAM_W1_IDX), 3);
    assert_eq!(Sim::f(cl[10], ADDR_CAM_W10_SEC_ENT_VALID), 1);
    assert_eq!(Sim::f(cl[10], ADDR_CAM_W10_SEC_ENT0), 7);

    out.0.clear();
    block_on(ap::client_remove(&mut out, &mut h2c, &v, &c)).unwrap();
    assert_eq!(out.ids(), [CMAC, JOIN, CAM, ROLE_CL]);
    let join = out.w(1)[0];
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_OP), 1);
    assert_eq!(Sim::f(join, RTW89_H2C_JOININFO_W0_NET_TYPE), 0, "no link");
    let cam = out.w(2);
    assert_eq!((cam[2] & 1, cam[10]), (0, 0));
    assert_eq!(
        out.w(3),
        [3 | RTW89_SELF_ROLE_AP_CLIENT << 8 | RTW89_ROLE_REMOVE << 10 | RTW89_WIFI_ROLE_AP << 13]
    );
}
