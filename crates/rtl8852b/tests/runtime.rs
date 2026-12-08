//! WX3 runtime against the simulated 8852B, fake bulk pipes and a fake
//! open access point: scan (signal from the PPDU status), join and
//! association (H2C on the command pipe), data both ways.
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
use longfred_80211::keys::{StaKeys, sta_key, unprotect};
use longfred_80211::net::NetBridge;
use longfred_80211::sme::{self, Key, Radio as _, ScanTable};
use longfred_rtl8852b::chip;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::runtime::{self, BulkIn, BulkOut, Shared};
use longfred_rtl8852b::trx::DESC_LEN;

const AP: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
/// HT capabilities (LDPC, 20/40, short GI 20, RX STBC 1; MCS 0–15) and
/// the WMM information element of an HT AP.
const HT_IES: [u8; 37] = [
    45, 26, 0x23, 0x01, 0x17, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 221, 7, 0x00, 0x50, 0xF2, 0x02, 0x00, 0x01, 0x00,
];
const PEER: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

#[derive(Default)]
struct Air {
    sta: [u8; 6],
    /// Bulk-IN transfers waiting.
    rx: VecDeque<Vec<u8>>,
    /// Bulk-OUT transfers sent: (endpoint index, bytes).
    sent: Vec<(usize, Vec<u8>)>,
    ppdu_cnt: u32,
    /// The AP does HT (two streams) and WMM.
    ht: bool,
}

fn w(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_le_bytes());
}

impl Air {
    /// One transfer: the frame (long RX descriptor, FCS) and the PHY
    /// status of its PPDU (RSSI A 160 → −30 dBm), OFDM 6 Mb/s.
    fn deliver(&mut self, frame: &[u8]) {
        self.deliver_with(frame, 0);
    }

    /// [`Air::deliver`] with extra descriptor dword 3 bits (`AX_RXD_HW_DEC`).
    fn deliver_with(&mut self, frame: &[u8], d3: u32) {
        self.ppdu_cnt = (self.ppdu_cnt + 1) & 7;
        let (cnt, rate) = (self.ppdu_cnt, 4u32);
        let mut t = Vec::new();
        let len = frame.len() as u32 + 4;
        // WIFI packet, long descriptor
        w(&mut t, len | 1 << 31);
        w(&mut t, cnt << 4 | rate << 16);
        w(&mut t, 0);
        w(&mut t, AX_RXD_A1_MATCH | d3);
        let ty = if frame[0] & 0x0C == 0x08 { 2 } else { 0 };
        w(&mut t, ty);
        w(&mut t, 0);
        w(&mut t, 0);
        w(&mut t, 0);
        t.extend(frame);
        t.extend([0u8; 4]);
        while t.len() % 8 != 0 {
            t.push(0);
        }
        // PPDU status: header only (IE map 3: header RSSI)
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

    /// The AP's answer to a frame the station sent.
    fn answer(&mut self, f: &[u8]) {
        let sta = self.sta;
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
                let mut r = hdr(0x50, sta);
                r.extend([0; 8]);
                r.extend(100u16.to_le_bytes());
                r.extend(1u16.to_le_bytes());
                r.extend([0, 4]);
                r.extend(b"Yard");
                r.extend([1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, 6]);
                if self.ht {
                    r.extend(HT_IES);
                }
                self.deliver(&r);
            }
            0xB0 => {
                let mut r = hdr(0xB0, sta);
                r.extend([0, 0, 2, 0, 0, 0]);
                self.deliver(&r);
            }
            0x00 => {
                let mut r = hdr(0x10, sta);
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
        if ep != 2 {
            let len = (u32::from_le_bytes(data[8..12].try_into().unwrap()) & 0x3FFF) as usize;
            air.answer(&data[DESC_LEN..DESC_LEN + len]);
        }
        Ok(())
    }
}

/// `(category, class, function)` of an H2C transfer.
fn h2c_id(t: &[u8]) -> (u32, u32, u32) {
    let h0 = u32::from_le_bytes(t[24..28].try_into().unwrap());
    (h0 & 3, (h0 >> 2) & 0x3F, (h0 >> 8) & 0xFF)
}

#[test]
fn scan_join_and_data() {
    let (chip_rc, mut files, info) = axsim::boot();
    let sta = info.efuse.mac;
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
        sta,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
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
        d.extend(sta);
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
        assert_eq!(&eth[..6], &sta);
        assert_eq!(&eth[6..12], &PEER);
        assert_eq!(&eth[12..], b"\x08\x00ping");

        // Station → AP: Ethernet in, 802.11 To-DS out on the BE endpoint.
        let tx = dev.transmit(&mut cx).unwrap();
        tx.consume(20, |b| {
            b[..6].copy_from_slice(&PEER);
            b[6..12].copy_from_slice(&sta);
            b[12..14].copy_from_slice(&[0x08, 0x06]);
            b[14..].copy_from_slice(b"arp-pk");
        });
        loop {
            if air
                .borrow()
                .sent
                .iter()
                .any(|(ep, s)| *ep != 2 && s[DESC_LEN] == 0x08)
            {
                break;
            }
            Timer::after_millis(1).await;
        }
        // one track round while linked (DIG, CFO, EDCCA on the simulator)
        Timer::after_millis(2100).await;
        radio.set_channel(6).await.unwrap();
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
        sme_side,
    ));
    assert!(matches!(r, Either::Second(())), "serve ended: {r:?}");

    // Association: port 0 INFRA, BSSID / AID in the vif, scan filter off.
    assert_eq!((radio.vif.bssid, radio.vif.aid), (AP, 7));
    {
        let c = chip_rc.borrow();
        assert_eq!(
            Sim::f(c.sim.r32(R_AX_PORT_CFG_P0), B_AX_NET_TYPE_MASK),
            2,
            "INFRA"
        );
        let f = c.sim.r32(R_AX_RX_FLTR_OPT);
        assert_eq!(
            f & (B_AX_A_BCN_CHK_EN | B_AX_A_BC | B_AX_A_A1_MATCH),
            B_AX_A_BCN_CHK_EN | B_AX_A_BC | B_AX_A_A1_MATCH,
            "beacons of other BSSs filtered again"
        );
    }

    let air = air.into_inner();
    // Firmware commands on the H2C pipe: BSSID CAM, join info, rate
    // adaptation.
    let h2c: Vec<_> = air
        .sent
        .iter()
        .filter(|(ep, _)| *ep == 2)
        .map(|(_, t)| h2c_id(t))
        .collect();
    assert!(h2c.contains(&(1, 6, 0)), "address CAM: {h2c:?}");
    assert!(h2c.contains(&(1, 8, 0)), "join info: {h2c:?}");
    assert!(h2c.contains(&(2, 1, 0)), "RA MAC ID config: {h2c:?}");

    let mgmt: Vec<_> = air
        .sent
        .iter()
        .filter(|(ep, s)| *ep != 2 && s[DESC_LEN] & 0x0C == 0)
        .collect();
    assert!(mgmt.iter().all(|(ep, _)| *ep == 0), "B0MG endpoint");
    // fixed rate (USE_RATE), CCK 1M: the lowest basic rate
    let auth = mgmt.iter().find(|(_, s)| s[DESC_LEN] == 0xB0).unwrap();
    let i0 = u32::from_le_bytes(auth.1[24..28].try_into().unwrap());
    assert_eq!((i0 >> 30 & 1, (i0 >> 16) & 0x1FF), (1, 0));

    let data = air
        .sent
        .iter()
        .find(|(ep, s)| *ep != 2 && s[DESC_LEN] == 0x08)
        .unwrap();
    assert_eq!(data.0, 3, "BE: ACH0 endpoint");
    let f = &data.1[DESC_LEN..];
    assert_eq!(f[1], 0x01, "To-DS");
    assert_eq!(&f[4..10], &AP);
    assert_eq!(&f[16..22], &PEER);
    assert_eq!(&f[24..32], &[0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x06]);
}

/// Boot, start, station role: the radio and the simulator.
fn started() -> (RefCell<axsim::Chip>, Files, chip::Radio, [u8; 6]) {
    let (chip_rc, mut files, info) = axsim::boot();
    let sta = info.efuse.mac;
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
    (chip_rc, files, radio, sta)
}

const TK: [u8; 16] = [0x5A; 16];
const GTK: [u8; 16] = [0xC3; 16];

/// From-DS data from the AP to `da` as the hardware delivers it after
/// decryption (CCMP header, plaintext, MIC), or plain when `pn` is `None`.
fn ap_data(da: [u8; 6], pn: Option<u64>, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x08, if pn.is_some() { 0x42 } else { 0x02 }, 0, 0];
    d.extend(da);
    d.extend(AP);
    d.extend(PEER);
    d.extend([0x20, 0]);
    if let Some(pn) = pn {
        d.extend(longfred_wpa::ccmp::ccmp_header(pn, 0));
    }
    d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
    d.extend(payload);
    if pn.is_some() {
        d.extend([0xEE; 8]);
    }
    d
}

#[test]
fn keys_and_protected_frames() {
    let (chip_rc, mut files, mut radio, sta) = started();
    let air = RefCell::new(Air {
        sta,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
    let sme_side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        sme::join(&mut radio, &t[0], &[]).await.unwrap();
        // what the 4-way handshake ends with
        radio.set_key(&Key::Pairwise(TK)).await.unwrap();
        radio
            .set_key(&Key::Group {
                index: 1,
                key: GTK,
                rsc: 0,
            })
            .await
            .unwrap();
        let eth: Vec<u8> = [&AP[..], &sta[..], &[0x88, 0x8E], b"eapol-4"].concat();
        radio.tx_eapol(&eth, true).await.unwrap();
        radio.port_open().await.unwrap();
        // robust management frame (SA Query request), CCMP in software
        let mut q = vec![0xD0, 0, 0, 0];
        q.extend(AP);
        q.extend(sta);
        q.extend(AP);
        q.extend([0x30, 0, 8, 0, 0x12, 0x34]);
        radio.tx_mgmt_protected(&q).await.unwrap();

        // unencrypted data once keyed: dropped; then a decrypted one
        air.borrow_mut().deliver(&ap_data(sta, None, b"plain"));
        air.borrow_mut()
            .deliver_with(&ap_data(sta, Some(1), b"secret"), AX_RXD_HW_DEC);
        let mut dev = net.device();
        let mut cx = Context::from_waker(Waker::noop());
        let got = loop {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                break rx.consume(|b: &mut [u8]| b.to_vec());
            }
            Timer::after_millis(1).await;
        };
        assert_eq!(&got[12..], b"\x08\x00secret");
        // replayed: dropped, the next PN passes
        air.borrow_mut()
            .deliver_with(&ap_data(sta, Some(1), b"again"), AX_RXD_HW_DEC);
        air.borrow_mut()
            .deliver_with(&ap_data(sta, Some(2), b"next"), AX_RXD_HW_DEC);
        let got = loop {
            if let Some((rx, _)) = dev.receive(&mut cx) {
                break rx.consume(|b: &mut [u8]| b.to_vec());
            }
            Timer::after_millis(1).await;
        };
        assert_eq!(&got[12..], b"\x08\x00next");

        // network data out: encrypted by the hardware
        let tx = dev.transmit(&mut cx).unwrap();
        tx.consume(20, |b| {
            b[..6].copy_from_slice(&PEER);
            b[6..12].copy_from_slice(&sta);
            b[12..14].copy_from_slice(&[0x08, 0x06]);
            b[14..].copy_from_slice(b"arp-pk");
        });
        loop {
            let n = air
                .borrow()
                .sent
                .iter()
                .filter(|(ep, s)| *ep == 3 && s[DESC_LEN] & 0x0C == 0x08)
                .count();
            if n >= 1 {
                break;
            }
            Timer::after_millis(1).await;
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
        sme_side,
    ));
    assert!(matches!(r, Either::Second(())), "serve ended: {r:?}");

    // address CAM: pairwise in slot 0 (security CAM 0), group index 1 in
    // slot 2 (security CAM 2)
    assert_eq!(radio.vif.sec.valid, 0b101);
    assert_eq!((radio.vif.sec.ent[0], radio.vif.sec.ent[2]), (0, 2));
    assert_eq!(radio.vif.sec.keyid[2], 1);

    let air = air.into_inner();
    let h2c: Vec<_> = air.sent.iter().filter(|(ep, _)| *ep == 2).collect();
    let sec: Vec<_> = h2c
        .iter()
        .filter(|(_, t)| h2c_id(t) == (1, 0xA, 1))
        .collect();
    assert_eq!(sec.len(), 2, "two keys into the security CAM");
    // payload after the 24-byte WD body and the 8-byte H2C header
    let p = &sec[0].1[32..56];
    assert_eq!(u32::from_le_bytes(p[..4].try_into().unwrap()), 20 << 16);
    assert_eq!(p[4] & 0xF, 6, "CCMP-128");
    assert_eq!(&p[8..24], &TK);
    assert_eq!(sec[1].1[32], 2, "group key 1 into entry 2");
    // the address CAM sent after the last key carries both slots
    let last_cam = h2c
        .iter()
        .rev()
        .find(|(_, t)| h2c_id(t) == (1, 6, 0))
        .unwrap();
    let w = |i: usize| u32::from_le_bytes(last_cam.1[32 + 4 * i..36 + 4 * i].try_into().unwrap());
    assert_eq!(w(10) & 0xFF, 0b101, "valid slots");
    assert_eq!((w(10) >> 8 & 0xFF, w(10) >> 24), (0, 2));
    assert_eq!(w(9) >> 22 & 3, 1, "key ID of slot 2");

    let enc = |s: &&(usize, Vec<u8>)| {
        let i2 = u32::from_le_bytes(s.1[32..36].try_into().unwrap());
        (i2 >> 9 & 0xF, i2 >> 8 & 1, i2 & 0xFF)
    };
    // EAPOL 4/4: protected, CCMP header with PN 1, hardware encryption
    let eapol = air
        .sent
        .iter()
        .find(|(ep, s)| *ep != 2 && s[DESC_LEN] & 0x0C == 0x08 && s[DESC_LEN + 1] & 0x40 != 0)
        .unwrap();
    let f = &eapol.1[DESC_LEN..];
    let h = longfred_wpa::ccmp::header_len(f).unwrap();
    assert_eq!(longfred_wpa::ccmp::pn_of(f), Some((1, 0)));
    assert_eq!(&f[h + 8..h + 16], &[0xAA, 0xAA, 3, 0, 0, 0, 0x88, 0x8E]);
    assert_eq!(enc(&eapol), (6, 1, 0));
    let w0 = u32::from_le_bytes(eapol.1[..4].try_into().unwrap());
    assert_eq!(
        (w0 >> 11 & 0x1F) as usize * 2,
        h,
        "header length without CCMP"
    );
    // network data: next PN
    let data = air
        .sent
        .iter()
        .rev()
        .find(|(ep, s)| *ep == 3 && s[DESC_LEN] & 0x0C == 0x08)
        .unwrap();
    assert_eq!(
        longfred_wpa::ccmp::pn_of(&data.1[DESC_LEN..]).map(|p| p.0),
        Some(3)
    );
    assert_eq!(enc(&data), (6, 1, 0));

    // SA Query: software CCMP (PN 2), decrypts with the pairwise key, no
    // hardware encryption
    let q = air
        .sent
        .iter()
        .find(|(ep, s)| *ep == 0 && s[DESC_LEN] == 0xD0)
        .unwrap();
    assert_eq!(enc(&q).1, 0);
    let f = &q.1[DESC_LEN..];
    let mut keys = StaKeys::default();
    keys.install(&Key::Pairwise(TK));
    let mut out = [0u8; 256];
    // as the AP sees it: addressed to the AP
    let (key, last) = sta_key(f, &mut keys, AP).unwrap();
    let n = unprotect(f, false, key, last, &mut out).unwrap();
    assert_eq!(&out[24..n], &[8, 0, 0x12, 0x34]);
}

const AP2: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x02];

/// Network data out: an ARP-sized frame to the peer.
fn send_data<D: Driver>(dev: &mut D, sta: [u8; 6]) {
    let mut cx = Context::from_waker(Waker::noop());
    let tx = dev.transmit(&mut cx).unwrap();
    tx.consume(20, |b| {
        b[..6].copy_from_slice(&PEER);
        b[6..12].copy_from_slice(&sta);
        b[12..14].copy_from_slice(&[0x08, 0x06]);
        b[14..].copy_from_slice(b"arp-pk");
    });
}

/// Data frames on the BE endpoint from transfer `from` on.
fn data_sent(air: &RefCell<Air>, from: usize) -> Vec<Vec<u8>> {
    air.borrow().sent[from..]
        .iter()
        .filter(|(ep, s)| *ep == 3 && s[DESC_LEN] & 0x0C == 0x08)
        .map(|(_, s)| s[DESC_LEN..].to_vec())
        .collect()
}

/// WX5 roaming at the radio: a scan away from the AP (Null with PM on
/// its channel first, data held while away), back (Null without PM, data
/// flows), then the radio side of a roam (leave → join → associated →
/// keys → port) to a second AP on another channel.
#[test]
fn roaming_scan_holds_data_and_moves_to_a_new_ap() {
    let (chip_rc, mut files, mut radio, sta) = started();
    let air = RefCell::new(Air {
        sta,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
    let sme_side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        let ap1 = t[0].clone();
        sme::join(&mut radio, &ap1, &[]).await.unwrap();
        radio.set_key(&Key::Pairwise(TK)).await.unwrap();
        radio.port_open().await.unwrap();
        let mut dev = net.device();

        // Away: Null with PM to the AP, probes on channel 1.
        let mut link = sme::LinkState::new(-75);
        let mark = air.borrow().sent.len();
        sme::scan_away(&mut radio, &ap1, &[1], b"", &mut t)
            .await
            .unwrap();
        {
            let a = air.borrow();
            let (ep, f) = a.sent[mark..].iter().find(|(ep, _)| *ep != 2).unwrap();
            assert_eq!(*ep, 0, "management queue, before the probes");
            assert_eq!(&f[DESC_LEN..DESC_LEN + 2], &[0x48, 0x11], "Null, To-DS, PM");
            assert_eq!(&f[DESC_LEN + 4..DESC_LEN + 10], &AP);
        }
        // Still on channel 1, scan over: data waits.
        let held = air.borrow().sent.len();
        send_data(&mut dev, sta);
        Timer::after_millis(30).await;
        assert!(data_sent(&air, held).is_empty(), "data held off-channel");

        // Back: awake, the held frame goes out to the AP.
        sme::return_to(&mut radio, &ap1, &mut link).await.unwrap();
        let awake = |a: &Air| {
            a.sent[held..]
                .iter()
                .any(|(ep, s)| *ep == 0 && s[DESC_LEN..DESC_LEN + 2] == [0x48, 0x01])
        };
        let d = loop {
            let d = data_sent(&air, held);
            if !d.is_empty() && awake(&air.borrow()) {
                break d;
            }
            Timer::after_millis(1).await;
        };
        assert_eq!(&d[0][4..10], &AP);

        // Roam (what `ft_roam` does at the radio around its frames).
        let mut ap2 = ap1.clone();
        ap2.bssid = AP2;
        ap2.channel = 1;
        radio.leave().await.unwrap();
        radio.join(&ap2).await.unwrap();
        radio.associated(&ap2, 9).await.unwrap();
        radio.set_key(&Key::Pairwise([0x6B; 16])).await.unwrap();
        radio.port_open().await.unwrap();
        let moved = air.borrow().sent.len();
        send_data(&mut dev, sta);
        loop {
            let d = data_sent(&air, moved);
            if let Some(f) = d.first() {
                assert_eq!(&f[4..10], &AP2, "to the new AP");
                assert_eq!(
                    longfred_wpa::ccmp::pn_of(f).map(|p| p.0),
                    Some(1),
                    "new key, PN from 1"
                );
                break;
            }
            Timer::after_millis(1).await;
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
        sme_side,
    ));
    assert!(matches!(r, Either::Second(())), "serve ended: {r:?}");
    assert_eq!((radio.vif.bssid, radio.vif.aid), (AP2, 9));
}

/// Payload of an H2C transfer.
fn h2c_payload(t: &[u8]) -> Vec<u8> {
    let h1 = u32::from_le_bytes(t[28..32].try_into().unwrap());
    let len = (h1 & 0x3FFF) as usize - 8;
    t[32..32 + len].to_vec()
}

/// `QoS` data from the AP on TID 0 with sequence number `seq`.
fn qos_data(sta: [u8; 6], seq: u16, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x88, 0x02, 0, 0];
    d.extend(sta);
    d.extend(AP);
    d.extend(PEER);
    d.extend((seq << 4).to_le_bytes());
    d.extend([0, 0]);
    d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
    d.extend(payload);
    d
}

/// The next Ethernet frame the stack gets.
async fn next_eth<D: Driver>(dev: &mut D) -> Vec<u8> {
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Some((rx, _)) = dev.receive(&mut cx) {
            break rx.consume(|b: &mut [u8]| b.to_vec());
        }
        Timer::after_millis(1).await;
    }
}

/// WX7: an HT AP with two streams: rate adaptation in HT mode, general
/// packets, a Block Ack session (BA CAM, frames reordered, a gap skipped
/// after the timeout), leisure power save entered at the track and left
/// for the next command, everything undone at disconnection.
#[test]
fn ht_block_ack_and_power_save() {
    let (chip_rc, mut files, mut radio, sta) = started();
    radio.info.phycap.tx_nss = 2;
    radio.info.phycap.rx_nss = 2;
    let air = RefCell::new(Air {
        sta,
        ht: true,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<4, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
    // H2C transfers so far
    let h2cs = || -> Vec<((u32, u32, u32), Vec<u8>)> {
        air.borrow()
            .sent
            .iter()
            .filter(|(ep, _)| *ep == 2)
            .map(|(_, t)| (h2c_id(t), h2c_payload(t)))
            .collect()
    };
    let sme_side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let caps = radio.phy_caps().unwrap();
        assert_eq!((caps.ht_mcs2, caps.ht_highest), (0xFF, 300));
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        assert!(t[0].phy.wmm && t[0].phy.ht_cap.is_some());
        let aid = sme::join(&mut radio, &t[0], &[]).await.unwrap();
        radio.port_open().await.unwrap();
        let assoc = h2cs();

        // Block Ack session on TID 0 from SSN 100 (the window starts at
        // the session's first frame, `rxq`), frames out of order
        radio.rx_ba(0, Some((100, 8))).await.unwrap();
        let mut dev = net.device();
        air.borrow_mut().deliver(&qos_data(sta, 100, b"a"));
        air.borrow_mut().deliver(&qos_data(sta, 102, b"c"));
        air.borrow_mut().deliver(&qos_data(sta, 101, b"b"));
        assert_eq!(&next_eth(&mut dev).await[14..], b"a");
        assert_eq!(&next_eth(&mut dev).await[14..], b"b");
        assert_eq!(&next_eth(&mut dev).await[14..], b"c");
        // 103 lost: 104 waits for the 50 ms timer
        air.borrow_mut().deliver(&qos_data(sta, 104, b"d"));
        Timer::after_millis(20).await;
        let mut cx = Context::from_waker(Waker::noop());
        assert!(dev.receive(&mut cx).is_none(), "held for the gap");
        assert_eq!(&next_eth(&mut dev).await[14..], b"d");

        // power save allowed: entered at the next track, quiet link
        radio.power_save(true).await.unwrap();
        Timer::after_millis(2100).await;
        let in_ps = h2cs().len();
        // any command leaves it first
        radio.power_save(false).await.unwrap();
        let left = h2cs().len();
        radio.leave().await.unwrap();
        (aid, assoc, in_ps, left)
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
        sme_side,
    ));
    let Either::Second((aid, assoc, in_ps, left)) = r else {
        panic!("serve ended: {r:?}");
    };
    let all = h2cs();

    // association: RA with CCK | OFDM | HT, SGI 20 / LDPC / STBC, two
    // streams, all fields; 1SS + 2SS MCS, OFDM 6M, CCK 1M / 5.5M (rates of
    // the probe response: CCK only, so no OFDM)
    let (_, ra) = assoc.iter().rev().find(|(id, _)| *id == (2, 1, 0)).unwrap();
    let w0 = u32::from_le_bytes(ra[..4].try_into().unwrap());
    let mask = u32::from_le_bytes(ra[4..8].try_into().unwrap());
    assert_eq!(Sim::f(w0, RTW89_H2C_RA_W0_MODE), 5, "CCK | HT");
    assert_eq!(Sim::f(w0, RTW89_H2C_RA_W0_SS_NUM), 1);
    assert_eq!(
        w0 & (RTW89_H2C_RA_W0_SGI | RTW89_H2C_RA_W0_LDPC | RTW89_H2C_RA_W0_STBC),
        RTW89_H2C_RA_W0_SGI | RTW89_H2C_RA_W0_LDPC | RTW89_H2C_RA_W0_STBC
    );
    assert_eq!(mask, 0xFF0F_F005);

    // general packets: PS-Poll, Null, QoS Null (WMM), then their IDs
    let ofld: Vec<_> = assoc.iter().filter(|(id, _)| *id == (1, 9, 1)).collect();
    assert_eq!(ofld.len(), 3);
    assert_eq!(ofld[0].1[..6], [0, 0, 16, 0, 0xA4, 0x00]);
    assert_eq!(ofld[0].1[6..8], (aid | 0xC000).to_le_bytes());
    assert_eq!(ofld[1].1[..6], [1, 0, 24, 0, 0x48, 0x01]);
    assert_eq!(ofld[2].1[..6], [2, 0, 26, 0, 0xC8, 0x01]);
    let (_, g) = assoc.iter().find(|(id, _)| *id == (1, 0, 1)).unwrap();
    assert_eq!(g[..6], [0, 0xFF, 0, 1, 2, 0xFF]);

    // BA CAM entry 0: valid, init request, TID 0, MAC ID 0, SSN 100
    let ba: Vec<_> = all.iter().filter(|(id, _)| *id == (1, 0xC, 0)).collect();
    assert_eq!(ba.len(), 2, "start, stop at disconnection");
    assert_eq!(ba[0].1[..4], (3 | 100u32 << 20).to_le_bytes());
    assert_eq!(ba[1].1[..4], [0; 4]);

    // LPS: legacy mode entered before `in_ps`, active again by `left`
    let lps: Vec<_> = all
        .iter()
        .enumerate()
        .filter(|(_, (id, _))| *id == (1, 2, 0))
        .collect();
    assert_eq!(lps.len(), 2, "{lps:?}");
    assert!(lps[0].0 < in_ps && lps[1].0 < left);
    assert_eq!(lps[0].1.1, [0, 1, 0x11, 1, 0, 0, 0, 0]);
    assert_eq!(lps[1].1.1, [0, 0, 0x11, 1, 0, 6, 0, 0]);
    // the scoreboard: WL active again (`WL_ON`)
    let sb = chip_rc.borrow().sim.r32(R_AX_SCOREBOARD);
    assert_eq!(sb & B_MAC_AX_SB_DRV_MASK, 0x4003);

    // disconnection: the three templates deleted
    let del: Vec<_> = all[left..]
        .iter()
        .filter(|(id, p)| *id == (1, 9, 1) && p[1] == 1)
        .map(|(_, p)| p[0])
        .collect();
    assert_eq!(del, [0, 1, 2]);
}

/// `QoS` data (TID 0) from the AP as the hardware delivers it after
/// decryption (CCMP header with `pn`, plaintext, MIC).
fn qos_decrypted(sta: [u8; 6], seq: u16, pn: u64, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x88, 0x42, 0, 0];
    d.extend(sta);
    d.extend(AP);
    d.extend(PEER);
    d.extend((seq << 4).to_le_bytes());
    d.extend([0, 0]);
    d.extend(longfred_wpa::ccmp::ccmp_header(pn, 0));
    d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
    d.extend(payload);
    d.extend([0xEE; 8]);
    d
}

/// W2: once the pairwise key is in, plaintext EAPOL (an injected message
/// 1) does not reach the SME, an encrypted one does. W4: with a Block Ack
/// session a subframe retransmitted after later ones (lower PN) is
/// delivered in order, replays are not.
#[test]
fn keyed_eapol_must_be_encrypted_and_ba_replay_check_after_reordering() {
    use embassy_time::{Duration, with_timeout};
    let (chip_rc, mut files, mut radio, _) = started();
    // A unicast address (the blank simulated eFuse gives FF:..., which
    // makes every frame to the station look group-addressed).
    let sta = [0x02, 0x52, 0x52, 0x00, 0x00, 0x01];
    radio.vif.mac = sta;
    let air = RefCell::new(Air {
        sta,
        ht: true,
        ..Air::default()
    });
    let shared = Shared::new();
    let net: NetBridge<8, 4> = NetBridge::new();
    let (mut bin, mut bout) = (In(&air), Out(&air));
    let mut rx_buf = vec![0u8; 4096];
    let mut io = Io(&chip_rc);
    let sme_side = async {
        let mut radio = loop {
            if let Some(r) = shared.radio() {
                break r;
            }
            Timer::after_millis(1).await;
        };
        let mut t = ScanTable::new();
        sme::scan(&mut radio, &[6], b"", &mut t).await.unwrap();
        // EAPOL before any key (the first 4-way handshake): passes
        let eapol = |prot: bool, pn: u64| {
            let mut d = vec![0x08, if prot { 0x42 } else { 0x02 }, 0, 0];
            d.extend(sta);
            d.extend(AP);
            d.extend(AP);
            d.extend([0x30, 0]);
            if prot {
                d.extend(longfred_wpa::ccmp::ccmp_header(pn, 0));
            }
            d.extend([0xAA, 0xAA, 3, 0, 0, 0, 0x88, 0x8E, 2, 3, 0, 0x5F]);
            if prot {
                d.extend([0xEE; 8]);
            }
            d
        };
        sme::join(&mut radio, &t[0], &[]).await.unwrap();
        air.borrow_mut().deliver(&eapol(false, 0));
        let r = with_timeout(Duration::from_millis(500), radio.rx_eapol()).await;
        assert!(matches!(r, Ok(Ok(_))), "plaintext EAPOL before the keys");
        radio.set_key(&Key::Pairwise(TK)).await.unwrap();
        radio.port_open().await.unwrap();
        // keyed: plaintext EAPOL dropped, encrypted passes
        air.borrow_mut().deliver(&eapol(false, 0));
        let r = with_timeout(Duration::from_millis(100), radio.rx_eapol()).await;
        assert!(r.is_err(), "plaintext EAPOL reached the SME");
        air.borrow_mut()
            .deliver_with(&eapol(true, 1), AX_RXD_HW_DEC);
        let r = with_timeout(Duration::from_millis(500), radio.rx_eapol()).await;
        assert!(matches!(r, Ok(Ok(_))), "encrypted EAPOL lost");

        radio.rx_ba(0, Some((50, 8))).await.unwrap();
        {
            let mut a = air.borrow_mut();
            for (seq, pn, ip) in [(50, 10, 50u8), (52, 12, 52), (51, 11, 51)] {
                a.deliver_with(&qos_decrypted(sta, seq, pn, &[ip]), AX_RXD_HW_DEC);
            }
            a.deliver_with(&qos_decrypted(sta, 51, 11, &[151]), AX_RXD_HW_DEC);
            a.deliver_with(&qos_decrypted(sta, 53, 12, &[153]), AX_RXD_HW_DEC);
            a.deliver_with(&qos_decrypted(sta, 54, 14, &[54]), AX_RXD_HW_DEC);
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
        sme_side,
    ));
    let Either::Second(got) = r else {
        panic!("serve ended: {r:?}");
    };
    assert_eq!(got, [50, 51, 52, 54]);
}
