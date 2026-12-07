//! WR6 runtime: Soft-AP on the simulated chip — beacon to the reserved
//! page, AP port, a WPA2 client (real supplicant) associating over the
//! bulk pipes, its keys in the CAM, data both ways.
#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_possible_truncation)]

mod sim;

use core::cell::RefCell;
use core::task::{Context, Waker};
use std::collections::VecDeque;

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_net_driver::{Driver, RxToken, TxToken};
use embassy_time::Timer;
use longfred_80211::net::NetBridge;
use longfred_80211::softap::SoftAp;
use longfred_rtl8821a::efuse::LOG_SIZE;
use longfred_rtl8821a::phy::PhyEfuse;
use longfred_rtl8821a::runtime::{self, BulkIn, BulkOut, Shared, Up};
use longfred_rtl8821a::txpower::{Regd, TxPower};
use longfred_wpa::Supplicant;
use longfred_wpa::ccmp;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::SuppEvent;
use longfred_wpa::rsn::RSNE_WPA2_PSK_CCMP;
use sim::Sim;

const AP: [u8; 6] = [0x50, 0x3E, 0xAA, 0x12, 0x34, 0x56];
const STA: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
const SSID: &str = "longfred_prog_a1b2c3";
const PASS: &[u8] = b"k3x9q0ab";

#[derive(Default)]
struct Air {
    rx: VecDeque<Vec<u8>>,
    sent: Vec<(usize, Vec<u8>)>,
    seq: u16,
}

impl Air {
    fn deliver_with(&mut self, frame: &[u8], extra: u32) {
        let w0 = (frame.len() + 4) as u32 | 4 << 16 | 1 << 26 | extra;
        let mut t = w0.to_le_bytes().to_vec();
        t.extend([0u8; 20]);
        t[12] = 0x0B;
        let mut ps = [0u8; 32];
        ps[0] = 80;
        t.extend(ps);
        t.extend(frame);
        t.extend([0u8; 4]);
        self.rx.push_back(t);
    }

    /// Frame from the client: management `fc` with `body`.
    fn mgmt(&mut self, fc: u8, body: &[u8]) {
        let mut f = vec![fc, 0, 0, 0];
        f.extend(AP);
        f.extend(STA);
        f.extend(AP);
        f.extend([0, 0]);
        f.extend(body);
        self.deliver_with(&f, 0);
    }

    /// To-DS data frame from the client (plaintext MPDU).
    fn data(&mut self, ethertype: [u8; 2], payload: &[u8]) -> Vec<u8> {
        let mut d = vec![0x08, 0x01, 0, 0];
        d.extend(AP);
        d.extend(STA);
        d.extend([0xFF; 6]);
        self.seq += 1;
        d.extend((self.seq << 4).to_le_bytes());
        d.extend([0xAA, 0xAA, 3, 0, 0, 0]);
        d.extend(ethertype);
        d.extend(payload);
        d
    }

    /// Frames the AP sent: `(endpoint, descriptor word 1, MPDU)`.
    fn frames(&self) -> impl Iterator<Item = (usize, u32, &[u8])> {
        self.sent.iter().map(|(ep, s)| {
            let len = u16::from_le_bytes([s[0], s[1]]) as usize;
            (
                *ep,
                u32::from_le_bytes(s[4..8].try_into().unwrap()),
                &s[40..40 + len],
            )
        })
    }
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
    for _ in 0..3000 {
        if f(&air.borrow()) {
            return;
        }
        Timer::after_millis(1).await;
    }
    panic!("timeout");
}

fn eapol_frames(a: &Air) -> Vec<Vec<u8>> {
    a.frames()
        .filter(|(_, _, f)| f[0] == 0x08 && f[30..32] == [0x88, 0x8E])
        .map(|(_, _, f)| f.to_vec())
        .collect()
}

#[test]
fn soft_ap_with_a_wpa2_client() {
    let air = RefCell::new(Air::default());
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let mut sim = Sim::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let map = [0xFFu8; LOG_SIZE];
    let up = Up {
        mac: AP,
        btcoex: false,
        phy: PhyEfuse::from_map(&map),
        txpwr: TxPower::new(&map, Regd::Etsi),
        bulkout: 3,
        channel: 1,
    };
    let pmk = pmk_from_passphrase(PASS, SSID.as_bytes());
    let side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut n = 3u32;
        let mut ap = SoftAp::new::<()>(SSID, 6, Some(pmk), || {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            n
        })
        .unwrap();
        let client = async {
            // Beacon through the beacon queue (qsel 16).
            until(&air, |a| {
                a.frames()
                    .any(|(_, w1, f)| (w1 >> 8) & 0x1F == 16 && f[0] == 0x80)
            })
            .await;
            air.borrow_mut().mgmt(0xB0, &[0, 0, 1, 0, 0, 0]);
            until(&air, |a| a.frames().any(|(_, _, f)| f[0] == 0xB0)).await;
            let mut ar = vec![0x01, 0x04, 10, 0, 0, SSID.len() as u8];
            ar.extend(SSID.as_bytes());
            ar.extend([1, 4, 0x82, 0x84, 0x0B, 0x16]);
            ar.extend(RSNE_WPA2_PSK_CCMP);
            air.borrow_mut().mgmt(0x00, &ar);
            let mut sup = Supplicant::new(pmk, AP, STA, &RSNE_WPA2_PSK_CCMP, [0x11; 32]);
            sup.expect_ap_rsne(&RSNE_WPA2_PSK_CCMP);
            let mut tk = None;
            for want in 1..=2 {
                until(&air, |a| eapol_frames(a).len() >= want).await;
                let m = eapol_frames(&air.borrow())[want - 1].clone();
                assert_eq!(&m[4..10], &STA, "From-DS to the client");
                let mut out = Frame::new();
                match sup.on_eapol(&m[32..], &mut out).unwrap() {
                    SuppEvent::Completed { tk: t, .. } => tk = Some(t),
                    SuppEvent::Reply => {}
                    SuppEvent::GroupRekey { .. } => panic!(),
                }
                let mut a = air.borrow_mut();
                let d = a.data([0x88, 0x8E], &out);
                a.deliver_with(&d, 0);
            }
            let tk = tk.unwrap();
            // Wait for the port: data from the client (software CCMP on RX).
            Timer::after_millis(50).await;
            {
                let mut a = air.borrow_mut();
                let plain = a.data([0x08, 0x00], b"dhcp-discover");
                let mut enc = [0u8; 128];
                let n = ccmp::encrypt(&tk, &plain, 1, 0, &mut enc).unwrap();
                a.deliver_with(&enc[..n], 4 << 20 | 1 << 27);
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
            // Stack → client: From-DS, CCMP header (key 0), hardware encrypts.
            dev.transmit(&mut cx).unwrap().consume(20, |b| {
                b[..6].copy_from_slice(&STA);
                b[6..12].copy_from_slice(&AP);
                b[12..14].copy_from_slice(&[0x08, 0x00]);
                b[14..].copy_from_slice(b"offer!");
            });
            until(&air, |a| {
                a.frames().any(|(_, _, f)| f[0] == 0x08 && f[1] & 0x40 != 0)
            })
            .await;
            tk
        };
        match select(ap.run(&mut radio), client).await {
            Either::Second(tk) => tk,
            Either::First(e) => panic!("soft-AP ended: {e:?}"),
        }
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up),
        side,
    ));
    let Either::Second(tk) = r else {
        panic!("serve ended")
    };

    // AP port: BSSID = own address, network type AP, beacon queue on.
    assert_eq!(&sim.regs[0x618..0x61E], &AP);
    assert_eq!((sim.r32(0x100) >> 16) & 3, 3);
    assert_eq!(sim.r32(0x420) & (1 << 22), 1 << 22);
    // Client pairwise key in CAM entry 4 (mac_id 1), group key in entry 1.
    let w0 = sim.cam[&(4 << 3)];
    assert_eq!(w0 >> 16, u32::from(STA[0]) | u32::from(STA[1]) << 8);
    assert_eq!(
        sim.cam[&(4 << 3 | 2)],
        u32::from_le_bytes(tk[..4].try_into().unwrap())
    );
    assert_eq!(sim.cam[&(1 << 3)] & 0x40, 0x40, "group entry");
    let air = air.into_inner();
    let (ep, w1, f) = air
        .frames()
        .find(|(_, _, f)| f[0] == 0x08 && f[1] & 0x40 != 0)
        .unwrap();
    assert_eq!(f[1] & 0x03, 0x02, "From-DS");
    assert_eq!(&f[24..32], &ccmp::ccmp_header(1, 0));
    assert_eq!((w1 >> 22) & 3, 3, "sec_type CCMP");
    assert_eq!(w1 & 0xFF, 1, "mac_id of the client");
    assert_eq!(ep, 2, "BE queue");
}
