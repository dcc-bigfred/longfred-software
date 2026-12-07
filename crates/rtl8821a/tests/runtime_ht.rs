//! WR7 runtime: an 802.11ac AP on 5 GHz (VHT 80 MHz, WMM) — channel width,
//! capability elements, `RA_INFO` for VHT, QoS data at 80 MHz, Block Ack
//! reordering and A-MSDU on receive.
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
use longfred_80211::sme::{self, Radio, ScanTable};
use longfred_rtl8821a::efuse::LOG_SIZE;
use longfred_rtl8821a::phy::PhyEfuse;
use longfred_rtl8821a::runtime::{self, BulkIn, BulkOut, Shared, Up};
use longfred_rtl8821a::txpower::{Regd, TxPower};
use sim::Sim;

const STA: [u8; 6] = [0x50, 0x3E, 0xAA, 0x12, 0x34, 0x56];
const AP: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
const PEER: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

#[derive(Default)]
struct Air {
    rx: VecDeque<Vec<u8>>,
    sent: Vec<(usize, Vec<u8>)>,
}

impl Air {
    fn deliver(&mut self, frame: &[u8]) {
        let w0 = (frame.len() + 4) as u32 | 4 << 16 | 1 << 26;
        let mut t = w0.to_le_bytes().to_vec();
        t.extend([0u8; 20]);
        t[12] = 0x2C + 9; // VHT 1SS MCS9
        let mut ps = [0u8; 32];
        ps[0] = 80;
        t.extend(ps);
        t.extend(frame);
        t.extend([0u8; 4]);
        self.rx.push_back(t);
    }

    fn answer(&mut self, f: &[u8]) {
        let hdr = |fc: u8| {
            let mut v = vec![fc, 0, 0, 0];
            v.extend(STA);
            v.extend(AP);
            v.extend(AP);
            v.extend([0, 0]);
            v
        };
        match f[0] {
            0x40 => {
                let mut r = hdr(0x50);
                r.extend([0; 8]);
                r.extend(100u16.to_le_bytes());
                r.extend(1u16.to_le_bytes());
                r.extend([0, 3]);
                r.extend(b"Vht");
                r.extend([1, 8, 0x8C, 0x12, 0x98, 0x24, 0xB0, 0x48, 0x60, 0x6C]);
                // HT capabilities: SGI 20/40, 40 MHz; MCS 0-7.
                let mut ht = vec![45, 26, 0x62, 0x00, 0x17, 0xFF];
                ht.resize(28, 0);
                r.extend(ht);
                // HT operation: primary 36, secondary above, any width.
                let mut op = vec![61, 22, 36, 0x05];
                op.resize(24, 0);
                r.extend(op);
                // VHT capabilities (SGI 80) and operation (80 MHz, center 42).
                r.extend([191, 12, 0x20, 0, 0, 0, 0xFA, 0xFF, 0, 0, 0xFA, 0xFF, 0, 0]);
                r.extend([192, 5, 1, 42, 0, 0xFC, 0xFF]);
                // WMM parameter element.
                r.extend([221, 24, 0x00, 0x50, 0xF2, 0x02, 0x01, 0x01, 0x80]);
                r.extend([0u8; 17]);
                self.deliver(&r);
            }
            0xB0 => {
                let mut r = hdr(0xB0);
                r.extend([0, 0, 2, 0, 0, 0]);
                self.deliver(&r);
            }
            0x00 => {
                let mut r = hdr(0x10);
                r.extend([1, 0, 0, 0, 0x04, 0xC0]);
                self.deliver(&r);
            }
            _ => {}
        }
    }

    /// QoS data from the AP (From-DS, TID 0), plain.
    fn qos(&mut self, seq: u16, amsdu: bool, body: &[u8]) {
        let mut d = vec![0x88, 0x02, 0, 0];
        d.extend(STA);
        d.extend(AP);
        d.extend(PEER);
        d.extend((seq << 4).to_le_bytes());
        d.extend([if amsdu { 0x80 } else { 0 }, 0]);
        d.extend(body);
        self.deliver(&d);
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
        let mut air = self.0.borrow_mut();
        air.sent.push((ep, data.to_vec()));
        let len = u16::from_le_bytes([data[0], data[1]]) as usize;
        air.answer(&data[40..40 + len]);
        Ok(())
    }
}

fn snap(ip: u8) -> Vec<u8> {
    let mut b = vec![0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00];
    b.push(ip);
    b
}

#[test]
fn vht80_qos_ba_and_amsdu() {
    let air = RefCell::new(Air::default());
    let shared = Shared::new();
    let net: NetBridge<8, 4> = NetBridge::new();
    let mut sim = Sim::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let map = [0xFFu8; LOG_SIZE];
    let up = Up {
        mac: STA,
        btcoex: false,
        phy: PhyEfuse::from_map(&map),
        txpwr: TxPower::new(&map, Regd::Etsi),
        bulkout: 3,
        channel: 1,
    };
    let side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[36], b"", &mut t).await.unwrap();
        assert!(t[0].phy.vht_cap.is_some() && t[0].phy.wmm);
        // Open network: connect adds the HT / VHT / WMM elements.
        assert!(
            sme::connect(&mut radio, &t[0], None, [0; 32])
                .await
                .unwrap()
                .is_none()
        );

        // Block Ack on TID 0, then 5, 7, 6 → 5, 6, 7; then an A-MSDU.
        radio.rx_ba(0, Some((5, 8))).await.unwrap();
        {
            let mut a = air.borrow_mut();
            a.qos(5, false, &snap(5));
            a.qos(7, false, &snap(7));
            a.qos(6, false, &snap(6));
            let mut am = Vec::new();
            for ip in [8u8, 9] {
                am.extend([0xFF; 6]);
                am.extend(PEER);
                am.extend(9u16.to_be_bytes());
                am.extend(snap(ip));
                while am.len() % 4 != 0 {
                    am.push(0);
                }
            }
            a.qos(8, true, &am);
        }
        let mut dev = net.device();
        let mut cx = Context::from_waker(Waker::noop());
        let mut got = vec![];
        for _ in 0..500 {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                got.push(rx.consume(|b: &mut [u8]| b[14]));
            }
            if got.len() == 5 {
                break;
            }
            Timer::after_millis(1).await;
        }
        assert_eq!(got, [5, 6, 7, 8, 9]);

        // TX: QoS data at 80 MHz.
        dev.transmit(&mut cx).unwrap().consume(20, |b| {
            b[..6].copy_from_slice(&PEER);
            b[6..12].copy_from_slice(&STA);
            b[12..14].copy_from_slice(&[0x08, 0x00]);
            b[14..].copy_from_slice(b"qosdat");
        });
        loop {
            if air.borrow().sent.iter().any(|(_, s)| s[40] == 0x88) {
                break;
            }
            Timer::after_millis(1).await;
        }
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up),
        side,
    ));
    assert!(matches!(r, Either::Second(())));

    // Tuned to the 80 MHz center channel 42.
    assert_eq!(sim.rf[0x18] & 0xFF, 42);
    assert_eq!((sim.rf[0x18] >> 10) & 3, 0, "RF bandwidth 80 MHz");
    // RA_INFO: rate id ARFR1_AC_1SS (10), 80 MHz, VHT, SGI; mask 6M + VHT 0-9.
    let w0 = sim.r32(0x1D0);
    assert_eq!(w0 & 0xFF, 0x40);
    assert_eq!((w0 >> 16) & 0x1F, 10);
    assert_eq!((w0 >> 24) & 3, 2, "80 MHz");
    assert_eq!((w0 >> 28) & 3, 1, "VHT");
    assert_eq!(w0 >> 23 & 1, 1, "SGI");
    assert_eq!(sim.r32(0x1F0), 0x003F_F010);
    // The association request carried HT, VHT and WMM elements.
    let air = air.into_inner();
    let req = air.sent.iter().find(|(_, s)| s[40] == 0x00).unwrap();
    let ies = &req.1[40 + 28..];
    assert!(ies.windows(2).any(|w| w == [45, 26]));
    assert!(ies.windows(2).any(|w| w == [191, 12]));
    assert!(ies.windows(4).any(|w| w == [0x00, 0x50, 0xF2, 0x02]));
    // QoS data: TID 0, descriptor 80 MHz, VHT 1SS MCS9 as start rate.
    let (_, d) = air.sent.iter().find(|(_, s)| s[40] == 0x88).unwrap();
    assert_eq!(&d[40 + 24..40 + 26], &[0, 0]);
    assert_eq!((d[20] >> 5) & 3, 2, "bw 80");
    assert_eq!(d[16] & 0x7F, 0x35, "VHT 1SS MCS9");
}
