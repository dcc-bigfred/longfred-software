//! WX6 runtime: Soft-AP on the simulated 8852B — station changed to AP,
//! beacon to the firmware, a WPA2 client (real supplicant) associating
//! over the bulk pipes, its MAC ID and keys, data both ways (unicast with
//! its key, broadcast with the group key at a fixed rate).
#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_possible_truncation)]

mod axsim;
mod common;

use core::cell::RefCell;
use core::task::{Context, Waker};
use std::collections::VecDeque;

use axsim::{Files, Io, Out as StartOut};
use common::Sim;
use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_net_driver::{Driver, RxToken, TxToken};
use embassy_time::Timer;
use longfred_80211::net::NetBridge;
use longfred_80211::softap::SoftAp;
use longfred_rtl8852b::ap;
use longfred_rtl8852b::chip;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::runtime::{self, BulkIn, BulkOut, Shared};
use longfred_rtl8852b::trx::DESC_LEN;
use longfred_wpa::Supplicant;
use longfred_wpa::ccmp;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::SuppEvent;
use longfred_wpa::rsn::RSNE_WPA2_PSK_CCMP;

const STA: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
const SSID: &str = "longfred_prog_a1b2c3";
const PASS: &[u8] = b"k3x9q0ab";

#[derive(Default)]
struct Air {
    ap: [u8; 6],
    rx: VecDeque<Vec<u8>>,
    /// Bulk-OUT transfers: (endpoint index, bytes).
    sent: Vec<(usize, Vec<u8>)>,
    ppdu_cnt: u32,
    seq: u16,
}

fn w(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_le_bytes());
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

impl Air {
    /// One transfer: the frame (long RX descriptor, FCS) and the PHY
    /// status of its PPDU; `d3`: extra descriptor dword 3 bits.
    fn deliver_with(&mut self, frame: &[u8], d3: u32) {
        self.ppdu_cnt = (self.ppdu_cnt + 1) & 7;
        let (cnt, rate) = (self.ppdu_cnt, 4u32);
        let mut t = Vec::new();
        w(&mut t, frame.len() as u32 + 4 | 1 << 31);
        w(&mut t, cnt << 4 | rate << 16);
        w(&mut t, 0);
        w(&mut t, AX_RXD_A1_MATCH | d3);
        w(&mut t, if frame[0] & 0x0C == 0x08 { 2 } else { 0 });
        for _ in 0..3 {
            w(&mut t, 0);
        }
        t.extend(frame);
        t.extend([0u8; 4]);
        while t.len() % 8 != 0 {
            t.push(0);
        }
        let mut st = Vec::new();
        w(&mut st, 3 | 0x80 | 1 << 8 | 140 << 24);
        w(&mut st, 160 | 150 << 8);
        w(&mut t, st.len() as u32 | 1 << 24 | 1 << 31);
        w(&mut t, cnt << 4 | rate << 16);
        w(&mut t, 0);
        w(&mut t, AX_RXD_A1_MATCH);
        for _ in 0..4 {
            w(&mut t, 0);
        }
        t.extend(st);
        self.rx.push_back(t);
    }

    /// Management frame `fc` from the client with `body`.
    fn mgmt(&mut self, fc: u8, body: &[u8]) {
        let mut f = vec![fc, 0, 0, 0];
        f.extend(self.ap);
        f.extend(STA);
        f.extend(self.ap);
        f.extend([0, 0]);
        f.extend(body);
        self.deliver_with(&f, 0);
    }

    /// To-DS data from the client, plain or (`pn`) as the hardware leaves
    /// it after decryption: CCMP header, plaintext, MIC.
    fn data(&mut self, pn: Option<u64>, ethertype: [u8; 2], payload: &[u8]) -> Vec<u8> {
        let mut d = vec![0x08, if pn.is_some() { 0x41 } else { 0x01 }, 0, 0];
        d.extend(self.ap);
        d.extend(STA);
        d.extend([0xFF; 6]);
        self.seq += 1;
        d.extend((self.seq << 4).to_le_bytes());
        if let Some(pn) = pn {
            d.extend(ccmp::ccmp_header(pn, 0));
        }
        d.extend([0xAA, 0xAA, 3, 0, 0, 0]);
        d.extend(ethertype);
        d.extend(payload);
        if pn.is_some() {
            d.extend([0xEE; 8]);
        }
        d
    }

    /// Frames sent on the data / management endpoints: (endpoint, TX
    /// descriptor, MPDU).
    fn frames(&self) -> impl Iterator<Item = (usize, &[u8], &[u8])> {
        self.sent.iter().filter(|(ep, _)| *ep != 2).map(|(ep, s)| {
            let len = (word(s, 8) & 0x3FFF) as usize;
            (*ep, &s[..DESC_LEN], &s[DESC_LEN..DESC_LEN + len])
        })
    }

    /// Firmware commands: ((cat, class, func), payload).
    fn h2c(&self) -> impl Iterator<Item = ((u32, u32, u32), &[u8])> {
        self.sent.iter().filter(|(ep, _)| *ep == 2).map(|(_, t)| {
            let h0 = word(t, 24);
            let len = (word(t, 28) & 0x3FFF) as usize - 8;
            (
                (h0 & 3, (h0 >> 2) & 0x3F, (h0 >> 8) & 0xFF),
                &t[32..32 + len],
            )
        })
    }
}

fn eapol_frames(a: &Air) -> Vec<Vec<u8>> {
    a.frames()
        .filter(|(_, _, f)| f[0] == 0x08 && f[30..32] == [0x88, 0x8E])
        .map(|(_, _, f)| f.to_vec())
        .collect()
}

struct In<'a>(&'a RefCell<Air>);
struct Out<'a>(&'a RefCell<Air>);

impl BulkIn for In<'_> {
    type Error = ();
    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
        loop {
            if let Some(t) = self.0.borrow_mut().rx.pop_front() {
                buf[..t.len()].copy_from_slice(&t);
                return Ok(t.len());
            }
            Timer::after_micros(200).await;
        }
    }
}

impl BulkOut for Out<'_> {
    type Error = ();
    async fn send(&mut self, ep: usize, data: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().sent.push((ep, data.to_vec()));
        Ok(())
    }
}

async fn until(air: &RefCell<Air>, mut f: impl FnMut(&Air) -> bool) {
    for _ in 0..5000 {
        if f(&air.borrow()) {
            return;
        }
        Timer::after_millis(1).await;
    }
    panic!("timeout");
}

#[test]
fn soft_ap_with_a_wpa2_client() {
    let (chip_rc, mut files, info) = axsim::boot();
    let mac = info.efuse.mac;
    let mut radio = block_on(chip::start(
        &mut Io(&chip_rc),
        &mut StartOut(&chip_rc),
        &mut files,
        info,
        1,
    ))
    .unwrap();
    block_on(chip::add_station::<_, _, Files>(
        &mut Io(&chip_rc),
        &mut StartOut(&chip_rc),
        &mut radio,
    ))
    .unwrap();
    let air = RefCell::new(Air {
        ap: mac,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
    let pmk = pmk_from_passphrase(PASS, SSID.as_bytes());
    let side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut n = 3u32;
        let mut sap = SoftAp::new::<()>(SSID, 6, Some(pmk), || {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            n
        })
        .unwrap();
        let client = async {
            // the beacon goes to the firmware (FR_EXCHG / BCN_UPD)
            until(&air, |a| a.h2c().any(|(id, _)| id == (1, 5, 5))).await;
            air.borrow_mut().mgmt(0xB0, &[0, 0, 1, 0, 0, 0]);
            until(&air, |a| a.frames().any(|(_, _, f)| f[0] == 0xB0)).await;
            let mut ar = vec![0x01, 0x04, 10, 0, 0, SSID.len() as u8];
            ar.extend(SSID.as_bytes());
            ar.extend([1, 4, 0x82, 0x84, 0x0B, 0x16]);
            ar.extend(RSNE_WPA2_PSK_CCMP);
            air.borrow_mut().mgmt(0x00, &ar);
            let mut sup = Supplicant::new(pmk, mac, STA, &RSNE_WPA2_PSK_CCMP, [0x11; 32]);
            sup.expect_ap_rsne(&RSNE_WPA2_PSK_CCMP);
            let mut done = false;
            for want in 1..=2 {
                until(&air, |a| eapol_frames(a).len() >= want).await;
                let m = eapol_frames(&air.borrow())[want - 1].clone();
                assert_eq!(&m[4..10], &STA, "From-DS to the client");
                let mut out = Frame::new();
                match sup.on_eapol(&m[32..], &mut out).unwrap() {
                    SuppEvent::Completed { .. } => done = true,
                    SuppEvent::Reply => {}
                    SuppEvent::GroupRekey { .. } => panic!(),
                }
                let mut a = air.borrow_mut();
                let d = a.data(None, [0x88, 0x8E], &out);
                a.deliver_with(&d, 0);
            }
            assert!(done);
            // port open after message 4: unencrypted data dropped, the
            // decrypted one goes to the stack
            Timer::after_millis(50).await;
            {
                let mut a = air.borrow_mut();
                let p = a.data(None, [0x08, 0x00], b"plain");
                a.deliver_with(&p, 0);
                let d = a.data(Some(1), [0x08, 0x00], b"dhcp-discover");
                a.deliver_with(&d, AX_RXD_HW_DEC);
            }
            let mut dev = net.device();
            let mut cx = Context::from_waker(Waker::noop());
            let got = loop {
                if let Some((rx, _)) = dev.receive(&mut cx) {
                    break rx.consume(|b: &mut [u8]| b.to_vec());
                }
                Timer::after_millis(1).await;
            };
            assert_eq!(&got[6..12], &STA);
            assert_eq!(&got[14..], b"dhcp-discover");
            // stack → client (unicast) and → all (broadcast)
            for da in [STA, [0xFF; 6]] {
                dev.transmit(&mut cx).unwrap().consume(20, |b| {
                    b[..6].copy_from_slice(&da);
                    b[6..12].copy_from_slice(&mac);
                    b[12..14].copy_from_slice(&[0x08, 0x00]);
                    b[14..].copy_from_slice(b"offer!");
                });
            }
            until(&air, |a| {
                a.frames()
                    .filter(|(_, _, f)| f[0] == 0x08 && f[1] & 0x40 != 0)
                    .count()
                    >= 2
            })
            .await;
        };
        match select(sap.run(&mut radio), client).await {
            Either::Second(()) => {}
            Either::First(e) => panic!("soft-AP ended: {e:?}"),
        }
    };
    let r = block_on(select(
        runtime::serve(
            &shared,
            &mut io,
            &mut files,
            &mut radio,
            &mut bin,
            &mut bout,
            &mut rx_buf,
            &net,
        ),
        side,
    ));
    assert!(matches!(r, Either::Second(())), "serve ended: {r:?}");

    // port 0 an AP sending beacons, BSSID = own address; frames of
    // stations not in the CAM accepted
    assert!(radio.vif.is_ap());
    assert_eq!(radio.vif.bssid, mac);
    {
        let c = chip_rc.borrow();
        let cfg = c.sim.r32(R_AX_PORT_CFG_P0);
        assert_eq!(Sim::f(cfg, B_AX_NET_TYPE_MASK), 3, "AP mode");
        assert_eq!(cfg & B_AX_BCNTX_EN, B_AX_BCNTX_EN);
        let f = c.sim.r32(R_AX_RX_FLTR_OPT);
        assert_eq!(f & (B_AX_A_BC_CAM_MATCH | B_AX_A_UC_CAM_MATCH), 0);
        assert_eq!(f & B_AX_A_A1_MATCH, B_AX_A_A1_MATCH);
    }

    let air = air.into_inner();
    let h2c: Vec<_> = air.h2c().collect();
    // beacon: header with the TIM offset, then the frame
    let (_, b) = h2c.iter().find(|(id, _)| *id == (1, 5, 5)).unwrap();
    assert_eq!(b[12], 0x80, "beacon frame");
    assert_eq!(&b[12 + 16..12 + 22], &mac, "BSSID");
    assert_eq!(word(b, 0) >> 31, 1, "group IE offset valid");
    let tim = (word(b, 0) >> 24 & 0x7F) as usize;
    assert_eq!(b[12 + 24 + tim], 5, "TIM element at the offset");
    // client: MAC ID 1 created, RA, pairwise key in its security CAM
    let roles: Vec<u32> = h2c
        .iter()
        .filter(|(id, _)| *id == (1, 8, 4))
        .map(|(_, p)| word(p, 0))
        .collect();
    assert!(
        roles.contains(&(1 | RTW89_SELF_ROLE_AP_CLIENT << 8 | RTW89_WIFI_ROLE_AP << 13)),
        "{roles:x?}"
    );
    assert!(h2c.iter().any(|(id, p)| *id == (2, 1, 0) && p[1] == 1));
    let sec: Vec<u8> = h2c
        .iter()
        .filter(|(id, _)| *id == (1, 0xA, 1))
        .map(|(_, p)| p[0])
        .collect();
    assert!(sec.contains(&ap::client_sec_cam(1)), "{sec:?}");

    // the association response goes with the client's MAC ID
    let (ep, d, _) = air.frames().find(|(_, _, f)| f[0] == 0x10).unwrap();
    assert_eq!((ep, word(d, 8) >> 24 & 0x7F), (0, 1));
    let enc: Vec<_> = air
        .frames()
        .filter(|(_, _, f)| f[0] == 0x08 && f[1] & 0x40 != 0)
        .collect();
    // unicast: From-DS, CCMP header PN 1, client MAC ID, its key
    let (_, d, f) = enc.iter().find(|(_, _, f)| f[4..10] == STA).unwrap();
    assert_eq!(f[1] & 0x03, 0x02, "From-DS");
    assert_eq!(&f[24..32], &ccmp::ccmp_header(1, 0));
    let i2 = word(d, 32);
    assert_eq!(
        (i2 >> 8 & 1, i2 & 0xFF),
        (1, u32::from(ap::client_sec_cam(1)))
    );
    assert_eq!(word(d, 8) >> 24 & 0x7F, 1);
    // broadcast: group key, AP's MAC ID, fixed CCK 1M
    let (_, d, f) = enc.iter().find(|(_, _, f)| f[4..10] == [0xFF; 6]).unwrap();
    let key_id = f[27] >> 6;
    assert_eq!(word(d, 32) & 0xFF, 1 + u32::from(key_id), "group entry");
    assert_eq!(word(d, 8) >> 24 & 0x7F, 0);
    let i0 = word(d, 24);
    assert_eq!((i0 >> 30 & 1, i0 >> 16 & 0x1FF), (1, 0));
}
