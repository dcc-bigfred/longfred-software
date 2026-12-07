//! WR3 runtime against the simulated chip, fake bulk pipes and a fake
//! open access point: scan, join (registers, H2C), data both ways.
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
    /// Bulk-IN transfers waiting.
    rx: VecDeque<Vec<u8>>,
    /// Bulk-OUT transfers sent: (endpoint, bytes).
    sent: Vec<(usize, Vec<u8>)>,
}

impl Air {
    /// One received packet: RX descriptor, phy status (−30 dBm), frame, FCS.
    fn deliver(&mut self, frame: &[u8]) {
        let len = frame.len() + 4;
        let w0 = len as u32 | 4 << 16 | 1 << 26;
        let mut t = w0.to_le_bytes().to_vec();
        t.extend([0u8; 20]);
        t[12] = 0x0B; // 54 Mb/s
        let mut ps = [0u8; 32];
        ps[0] = 80;
        t.extend(ps);
        t.extend(frame);
        t.extend([0u8; 4]);
        self.rx.push_back(t);
    }

    /// The AP's answer to a frame the station sent.
    fn answer(&mut self, f: &[u8]) {
        let hdr = |fc: u8, da: [u8; 6]| {
            let mut v = vec![fc, 0, 0, 0];
            v.extend(da);
            v.extend(AP);
            v.extend(AP);
            v.extend([0, 0]);
            v
        };
        match f[0] {
            0x40 => {
                let mut r = hdr(0x50, STA);
                r.extend([0; 8]);
                r.extend(100u16.to_le_bytes());
                r.extend(1u16.to_le_bytes());
                r.extend([0, 4]);
                r.extend(b"Yard");
                r.extend([1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, 6]);
                self.deliver(&r);
            }
            0xB0 => {
                let mut r = hdr(0xB0, STA);
                r.extend([0, 0, 2, 0, 0, 0]);
                self.deliver(&r);
            }
            0x00 => {
                let mut r = hdr(0x10, STA);
                r.extend([1, 0, 0, 0, 0x07, 0xC0]);
                self.deliver(&r);
            }
            _ => {}
        }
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

fn up() -> Up {
    let map = [0xFFu8; LOG_SIZE];
    Up {
        mac: STA,
        btcoex: false,
        phy: PhyEfuse::from_map(&map),
        txpwr: TxPower::new(&map, Regd::Etsi),
        bulkout: 3,
        channel: 1,
    }
}

#[test]
fn scan_join_and_data() {
    let air = RefCell::new(Air::default());
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let mut sim = Sim::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let sme_side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(
            (t[0].ssid.as_str(), t[0].channel, t[0].rssi),
            ("Yard", 6, -30)
        );
        let aid = sme::join(&mut radio, &t[0], &[]).await.unwrap();
        assert_eq!(aid, 7);
        radio.port_open().await.unwrap();

        // AP → station: From-DS data, LLC/SNAP IPv4.
        let mut d = vec![0x08, 0x02, 0, 0];
        d.extend(STA);
        d.extend(AP);
        d.extend(PEER);
        d.extend([0x10, 0]);
        d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
        d.extend(b"ping");
        air.borrow_mut().deliver(&d);
        let mut dev = net.device();
        let mut cx = Context::from_waker(Waker::noop());
        let eth = loop {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                break rx.consume(|b: &mut [u8]| b.to_vec());
            }
            Timer::after_millis(1).await;
        };
        assert_eq!(&eth[..6], &STA);
        assert_eq!(&eth[6..12], &PEER);
        assert_eq!(&eth[12..], b"\x08\x00ping");

        // Station → AP: Ethernet in, 802.11 To-DS out on the BE endpoint.
        let tx = dev.transmit(&mut cx).unwrap();
        tx.consume(20, |b| {
            b[..6].copy_from_slice(&PEER);
            b[6..12].copy_from_slice(&STA);
            b[12..14].copy_from_slice(&[0x08, 0x06]);
            b[14..].copy_from_slice(b"arp-pk");
        });
        loop {
            if air.borrow().sent.iter().any(|(_, s)| s[40] == 0x08) {
                break;
            }
            Timer::after_millis(1).await;
        }
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up()),
        sme_side,
    ));
    assert!(matches!(r, Either::Second(())), "serve ended: {r:?}");

    // Registers of the association (port 0) and the firmware commands.
    assert_eq!(&sim.regs[0x618..0x61E], &AP, "BSSID");
    assert_eq!(&sim.regs[0x610..0x616], &STA, "own address");
    assert_eq!((sim.r32(0x100) >> 16) & 3, 2, "managed, linked");
    assert_eq!(sim.r32(0x6A8) & 0x7FF, 7, "AID");
    // RA_INFO in box 0: the AP offers CCK only → rate id B_20M (8), mask
    // 1–11 Mb/s; media status in box 1.
    assert_eq!(sim.regs[0x1D0], 0x40);
    assert_eq!(sim.regs[0x1D2] & 0x1F, 8);
    assert_eq!(sim.r32(0x1F0), 0x0000_000F);
    assert_eq!(&sim.regs[0x1D4..0x1D8], &[0x01, 0x01, 0x00, 0x00]);
    assert_eq!(
        sim.r32(0x608) & (1 << 7),
        1 << 7,
        "beacons of other BSSs filtered again"
    );

    let air = air.into_inner();
    let data = air.sent.iter().find(|(_, s)| s[40] == 0x08).unwrap();
    assert_eq!(data.0, 2, "BE queue on the LOW endpoint (3 bulk OUT)");
    let f = &data.1[40..];
    assert_eq!(f[1], 0x01, "To-DS");
    assert_eq!(&f[4..10], &AP);
    assert_eq!(&f[16..22], &PEER);
    assert_eq!(&f[24..32], &[0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x06]);
    let mgmt = air.sent.iter().find(|(_, s)| s[40] == 0xB0).unwrap();
    assert_eq!(mgmt.0, 0, "management on the HIGH endpoint");
}

#[test]
fn leisure_power_save_only_when_allowed() {
    let air = RefCell::new(Air::default());
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let mut sim = Sim::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let lps_on = longfred_rtl8821a::h2c::set_pwr_mode(true);
    let lps_off = longfred_rtl8821a::h2c::set_pwr_mode(false);
    let side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        sme::join(&mut radio, &t[0], &[]).await.unwrap();
        radio.port_open().await.unwrap();
        // Not allowed: a quiet watchdog round leaves the dongle awake.
        Timer::after_millis(2200).await;
        radio.power_save(true).await.unwrap();
        Timer::after_millis(2200).await;
        radio.power_save(false).await.unwrap();
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up()),
        side,
    ));
    assert!(matches!(r, Either::Second(())));

    // Reserved pages after association: dummy, then PS-Poll on page 1 (AID 7).
    let air = air.into_inner();
    let (ep, d) = air
        .sent
        .iter()
        .find(|(_, s)| (s[5] & 0x1F) == 0x10)
        .expect("reserved-page download through the beacon queue");
    assert_eq!(*ep, 0, "HIGH endpoint");
    let page1 = 40 + 216;
    assert_eq!(&d[page1 + 40..page1 + 44], &[0xA4, 0, 7, 0xC0]);
    assert!(sim.h2c.contains(&[0x00, 0, 1, 3, 2, 0, 0, 0]), "RSVD_PAGE");
    // LPS only after power save was allowed, left on request.
    let on = sim
        .h2c
        .iter()
        .position(|c| *c == lps_on)
        .expect("LPS entered");
    let off = sim
        .h2c
        .iter()
        .rposition(|c| *c == lps_off)
        .expect("LPS left");
    assert!(on < off);
    assert_eq!(sim.h2c.iter().filter(|c| **c == lps_on).count(), 1);
}
