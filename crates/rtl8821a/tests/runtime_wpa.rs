//! WR4 runtime: WPA2-PSK against the simulated chip and a fake AP running
//! the real authenticator over the bulk pipes — EAPOL routing, keys in the
//! CAM, hardware CCMP on TX, RX decrypted by hardware or in software,
//! replay protection, port control.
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
use longfred_80211::sme::{self, ScanTable};
use longfred_rtl8821a::efuse::LOG_SIZE;
use longfred_rtl8821a::phy::PhyEfuse;
use longfred_rtl8821a::runtime::{self, BulkIn, BulkOut, Shared, Up};
use longfred_rtl8821a::txpower::{Regd, TxPower};
use longfred_wpa::Authenticator;
use longfred_wpa::ccmp;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{self, Akm, Gtk};
use sim::Sim;

const STA: [u8; 6] = [0x50, 0x3E, 0xAA, 0x12, 0x34, 0x56];
const AP: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
const PEER: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
const PASS: &[u8] = b"track-power";

#[derive(Default)]
struct Air {
    rx: VecDeque<Vec<u8>>,
    sent: Vec<(usize, Vec<u8>)>,
    auth: Option<Authenticator>,
    tk: Option<[u8; 16]>,
    seq: u16,
}

fn hdr(fc: u8, da: [u8; 6]) -> Vec<u8> {
    let mut v = vec![fc, 0, 0, 0];
    v.extend(da);
    v.extend(AP);
    v.extend(AP);
    v.extend([0, 0]);
    v
}

impl Air {
    /// RX descriptor (+ `extra` bits of word 0), phy status, frame, FCS.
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

    fn deliver(&mut self, frame: &[u8]) {
        self.deliver_with(frame, 0);
    }

    /// From-DS data frame from `sa` with an LLC/SNAP body.
    fn data(&mut self, sa: [u8; 6], ethertype: [u8; 2], payload: &[u8]) -> Vec<u8> {
        let mut d = vec![0x08, 0x02, 0, 0];
        d.extend(STA);
        d.extend(AP);
        d.extend(sa);
        self.seq += 1;
        d.extend((self.seq << 4).to_le_bytes());
        d.extend([0xAA, 0xAA, 3, 0, 0, 0]);
        d.extend(ethertype);
        d.extend(payload);
        d
    }

    fn rsne() -> Vec<u8> {
        rsn::build_rsne(Akm::Psk, 0).to_vec()
    }

    fn answer(&mut self, f: &[u8]) {
        match f[0] {
            0x40 => {
                let mut r = hdr(0x50, STA);
                r.extend([0; 8]);
                r.extend(100u16.to_le_bytes());
                r.extend(0x11u16.to_le_bytes()); // ESS + privacy
                r.extend([0, 4]);
                r.extend(b"Yard");
                r.extend([1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, 6]);
                r.extend(Self::rsne());
                self.deliver(&r);
            }
            0xB0 => {
                let mut r = hdr(0xB0, STA);
                r.extend([0, 0, 2, 0, 0, 0]);
                self.deliver(&r);
            }
            // Association request (not the zeroed reserved-page download).
            0x00 if f[4..10] == AP => {
                let mut r = hdr(0x10, STA);
                r.extend([0x11, 0, 0, 0, 0x03, 0xC0]);
                self.deliver(&r);
                let pmk = pmk_from_passphrase(PASS, b"Yard");
                let mut gk = heapless::Vec::new();
                gk.extend_from_slice(&[0x33; 16]).unwrap();
                let mut a = Authenticator::new(
                    pmk,
                    AP,
                    STA,
                    &Self::rsne(),
                    Gtk {
                        index: 1,
                        key: gk,
                        rsc: 0,
                    },
                    [0x44; 32],
                );
                let mut m1 = Frame::new();
                a.start(&mut m1).unwrap();
                let d = self.data(AP, [0x88, 0x8E], &m1);
                self.deliver(&d);
                self.auth = Some(a);
            }
            0x08 if f[1] & 0x40 == 0 && f[30..32] == [0x88, 0x8E] => {
                let mut out = Frame::new();
                match self.auth.as_mut().unwrap().on_eapol(&f[32..], &mut out) {
                    Ok(AuthEvent::Send) => {
                        let d = self.data(AP, [0x88, 0x8E], &out);
                        self.deliver(&d);
                    }
                    Ok(AuthEvent::Completed { tk }) => self.tk = Some(tk),
                    Err(e) => panic!("authenticator: {e:?}"),
                }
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
fn wpa2_keys_ccmp_and_port() {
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
        assert!(!t[0].is_open());
        let pmk = pmk_from_passphrase(PASS, b"Yard");
        let rsn = sme::connect(&mut radio, &t[0], Some(pmk), [0x11; 32])
            .await
            .unwrap();
        assert!(rsn.is_some());

        // Station → AP: CCMP header from the host, hardware encrypts.
        let mut dev = net.device();
        let mut cx = Context::from_waker(Waker::noop());
        dev.transmit(&mut cx).unwrap().consume(20, |b| {
            b[..6].copy_from_slice(&PEER);
            b[6..12].copy_from_slice(&STA);
            b[12..14].copy_from_slice(&[0x08, 0x00]);
            b[14..].copy_from_slice(b"ip-pkt");
        });
        loop {
            if air
                .borrow()
                .sent
                .iter()
                .any(|(_, s)| s[40] == 0x08 && s[41] & 0x40 != 0)
            {
                break;
            }
            Timer::after_millis(1).await;
        }

        // AP → station: one frame the hardware decrypted (header and MIC
        // still there), one it left encrypted (software CCMP), then a
        // replay of the second (dropped).
        let tk = air.borrow().tk.unwrap();
        let mut a = air.borrow_mut();
        let mut hw = a.data(PEER, [0x08, 0x00], b"hw-dec");
        hw[1] |= 0x40;
        let mut f = hw[..24].to_vec();
        f.extend(ccmp::ccmp_header(1, 0));
        f.extend(&hw[24..]);
        f.extend([0xEE; 8]);
        a.deliver_with(&f, 4 << 20);
        let plain = a.data(PEER, [0x08, 0x00], b"sw-dec");
        let mut enc = [0u8; 128];
        let n = ccmp::encrypt(&tk, &plain, 2, 0, &mut enc).unwrap();
        a.deliver_with(&enc[..n], 4 << 20 | 1 << 27);
        a.deliver_with(&enc[..n], 4 << 20 | 1 << 27);
        // Unencrypted data is not accepted once keys are in.
        let open = a.data(PEER, [0x08, 0x00], b"plain!");
        a.deliver(&open);
        drop(a);
        let mut got = vec![];
        for _ in 0..200 {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                got.push(rx.consume(|b: &mut [u8]| b[14..].to_vec()));
            }
            Timer::after_millis(1).await;
        }
        got
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up()),
        sme_side,
    ));
    let Either::Second(got) = r else {
        panic!("serve ended")
    };
    assert_eq!(got, [b"hw-dec".to_vec(), b"sw-dec".to_vec()]);

    // CAM: pairwise (entry 4, key ID 0, AES, valid, AP address), group (entry 1).
    let tk = air.borrow().tk.unwrap();
    let w0 = sim.cam[&(4 << 3)];
    assert_eq!(w0 & 0xFFFF, 4 << 2 | 1 << 15);
    assert_eq!(w0 >> 16, u32::from(AP[0]) | u32::from(AP[1]) << 8);
    assert_eq!(
        sim.cam[&(4 << 3 | 2)],
        u32::from_le_bytes(tk[..4].try_into().unwrap())
    );
    assert_eq!(sim.cam[&(1 << 3)] & 0xFFFF, 1 | 4 << 2 | 1 << 6 | 1 << 15);
    assert_eq!(sim.cam[&(1 << 3 | 2)], 0x3333_3333);
    // Security engine on, default key search.
    assert_eq!(sim.regs[0x680] & 0xCF, 0xCF);

    let air = air.into_inner();
    // EAPOL (messages 2 and 4) unencrypted, VO queue at the lowest rate.
    let eapol: Vec<_> = air
        .sent
        .iter()
        .filter(|(_, s)| s[40] == 0x08 && s[70..72] == [0x88, 0x8E])
        .collect();
    assert_eq!(eapol.len(), 2);
    assert!(
        eapol
            .iter()
            .all(|(_, s)| s[41] & 0x40 == 0 && s[5] & 0x1F == 7 && s[16] == 0)
    );
    // Data: protected, CCMP header with PN 1, sec_type 3 in the descriptor.
    let (_, d) = air
        .sent
        .iter()
        .find(|(_, s)| s[40] == 0x08 && s[41] & 0x40 != 0)
        .unwrap();
    assert_eq!(&d[64..72], &ccmp::ccmp_header(1, 0));
    assert_eq!((d[6] >> 6) & 3, 3);
}

/// QoS data (TID 0) from the AP as the hardware delivers it after
/// decryption: header, CCMP header with `pn`, plaintext, MIC.
fn qos_decrypted(seq: u16, pn: u64, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x88, 0x42, 0, 0];
    d.extend(STA);
    d.extend(AP);
    d.extend(PEER);
    d.extend((seq << 4).to_le_bytes());
    d.extend([0, 0]);
    d.extend(ccmp::ccmp_header(pn, 0));
    d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
    d.extend(payload);
    d.extend([0xEE; 8]);
    d
}

/// W2: once the pairwise key is in, a plaintext EAPOL frame (an injected
/// message 1) does not reach the SME; an encrypted one does. W4: with a
/// Block Ack session, a subframe retransmitted after later ones (lower PN)
/// is delivered in order; a replay is not.
#[test]
fn keyed_eapol_must_be_encrypted_and_ba_replay_check_after_reordering() {
    use embassy_time::{Duration, with_timeout};
    use longfred_80211::sme::Radio;
    let air = RefCell::new(Air::default());
    let shared = Shared::new();
    let net: NetBridge<8, 4> = NetBridge::new();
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
        let pmk = pmk_from_passphrase(PASS, b"Yard");
        assert!(
            sme::connect(&mut radio, &t[0], Some(pmk), [0x11; 32])
                .await
                .unwrap()
                .is_some()
        );
        // Plaintext EAPOL-Key frame from the AP's address: dropped.
        let forged = air.borrow_mut().data(AP, [0x88, 0x8E], &[2, 3, 0, 0x5F]);
        air.borrow_mut().deliver(&forged);
        let r = with_timeout(Duration::from_millis(100), radio.rx_eapol()).await;
        assert!(r.is_err(), "plaintext EAPOL reached the SME");
        // Encrypted (hardware-decrypted) EAPOL: passes.
        let mut e = air.borrow_mut().data(AP, [0x88, 0x8E], &[2, 3, 0, 0x5F]);
        e[1] |= 0x40;
        let mut f = e[..24].to_vec();
        f.extend(ccmp::ccmp_header(1, 0));
        f.extend(&e[24..]);
        f.extend([0xEE; 8]);
        air.borrow_mut().deliver_with(&f, 4 << 20);
        let r = with_timeout(Duration::from_millis(500), radio.rx_eapol()).await;
        assert!(matches!(r, Ok(Ok(_))), "encrypted EAPOL lost");

        radio.rx_ba(0, Some((50, 8))).await.unwrap();
        {
            let mut a = air.borrow_mut();
            for (seq, pn, ip) in [(50, 10, 50u8), (52, 12, 52), (51, 11, 51)] {
                a.deliver_with(&qos_decrypted(seq, pn, &[ip]), 4 << 20);
            }
            // Replays: delivered frame again (old sequence number) and an
            // in-window sequence number with a used PN.
            a.deliver_with(&qos_decrypted(51, 11, &[151]), 4 << 20);
            a.deliver_with(&qos_decrypted(53, 12, &[153]), 4 << 20);
            a.deliver_with(&qos_decrypted(54, 14, &[54]), 4 << 20);
        }
        let mut dev = net.device();
        let mut cx = Context::from_waker(Waker::noop());
        let mut got = vec![];
        for _ in 0..300 {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                got.push(rx.consume(|b: &mut [u8]| b[14]));
            }
            Timer::after_millis(1).await;
        }
        got
    };
    let r = block_on(select(
        runtime::serve(&shared, &mut sim, &mut bin, &mut bout, &net, up()),
        sme_side,
    ));
    let Either::Second(got) = r else {
        panic!("serve ended")
    };
    assert_eq!(got, [50, 51, 52, 54]);
}
