//! Station SME against a fake access point behind [`Radio`].
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::VecDeque;

use embassy_futures::block_on;
use longfred_80211::data::{ethernet_to_data, parse_data, snap_to_ethernet};
use longfred_80211::sme::{
    self, Bss, EapolFrame, JoinError, Key, LinkLoss, MgmtFrame, Radio, Received, ScanTable, StaIn,
    parse_sta,
};
use longfred_wpa::Authenticator;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{self, Akm, CAP_MFPC, CAP_MFPR, Gtk, Igtk};
use longfred_wpa::sae::{self, Sae};

const STA: [u8; 6] = [2, 0, 0, 0, 0, 1];
const AP: [u8; 6] = [0x50, 0x3E, 0xAA, 1, 2, 3];
const AP_CH: u8 = 6;

#[derive(Default)]
struct FakeAp {
    channel: u8,
    scanning: Vec<bool>,
    rx: VecDeque<MgmtFrame>,
    sent: Vec<Vec<u8>>,
    /// Authentication requests to ignore before answering.
    drop_auth: u8,
    auth_status: u16,
    joined: Option<[u8; 6]>,
    associated: Option<u16>,
    left: u32,
    /// RSN element in beacons (protected network).
    rsne: Option<Vec<u8>>,
    igtk: Option<Igtk>,
    auth: Option<Authenticator>,
    eapol: VecDeque<EapolFrame>,
    eapol_sent: Vec<(Vec<u8>, bool)>,
    keys: Vec<Key>,
    port: bool,
    ap_tk: Option<[u8; 16]>,
    protected_sent: Vec<Vec<u8>>,
    ba: Vec<(u8, Option<(u16, u16)>)>,
    /// WPA3 AP: SAE password, H2E, ask once for an anti-clogging token.
    sae: Option<(&'static [u8], bool, bool)>,
    sae_ap: Option<Sae>,
    sae_pmk: Option<[u8; 32]>,
    token_asked: bool,
}

const PASS: &[u8] = b"secret-pw";

fn eth(body: &[u8]) -> EapolFrame {
    let mut e = EapolFrame::new();
    e.extend_from_slice(&STA).unwrap();
    e.extend_from_slice(&AP).unwrap();
    e.extend_from_slice(&[0x88, 0x8E]).unwrap();
    e.extend_from_slice(body).unwrap();
    e
}

fn hdr(fc: u8, da: [u8; 6], sa: [u8; 6]) -> Vec<u8> {
    let mut f = vec![fc, 0, 0, 0];
    f.extend(da);
    f.extend(sa);
    f.extend(sa);
    f.extend([0, 0]);
    f
}

fn beacon_like(fc: u8, da: [u8; 6]) -> MgmtFrame {
    let mut f = hdr(fc, da, AP);
    f.extend([0; 8]);
    f.extend(100u16.to_le_bytes());
    f.extend(0x0401u16.to_le_bytes()); // ESS + short slot
    f.extend([0, 7]);
    f.extend(b"LongNet");
    // 1, 2 basic; 5.5, 11, 6, 9, 12, 18; ext 24, 36, 48, 54
    f.extend([1, 8, 0x82, 0x84, 0x0B, 0x16, 0x0C, 0x12, 0x18, 0x24]);
    f.extend([3, 1, AP_CH]);
    f.extend([50, 4, 0x30, 0x48, 0x60, 0x6C]);
    MgmtFrame::from_slice(&f).unwrap()
}

impl FakeAp {
    fn protected(pmf: bool) -> Self {
        let caps = if pmf { CAP_MFPC } else { 0 };
        let igtk = pmf.then(|| Igtk {
            key_id: 4,
            ipn: [1, 0, 0, 0, 0, 0],
            key: [0x5A; 16],
        });
        Self {
            rsne: Some(rsn::build_rsne(Akm::Psk, caps).to_vec()),
            igtk,
            ..Self::default()
        }
    }

    fn wpa3(password: &'static [u8], h2e: bool, token: bool) -> Self {
        Self {
            rsne: Some(rsn::build_rsne(Akm::Sae, CAP_MFPC | CAP_MFPR).to_vec()),
            igtk: Some(Igtk {
                key_id: 4,
                ipn: [1, 0, 0, 0, 0, 0],
                key: [0x5A; 16],
            }),
            sae: Some((password, h2e, token)),
            ..Self::default()
        }
    }

    fn beacon(&self, fc: u8, da: [u8; 6]) -> MgmtFrame {
        let mut f = beacon_like(fc, da);
        if let Some(r) = &self.rsne {
            f.extend_from_slice(r).unwrap();
            f[34] |= 0x10; // privacy
        }
        if let Some((_, true, _)) = self.sae {
            f.extend_from_slice(&sae::RSNXE_H2E).unwrap();
        }
        f
    }

    /// The AP side of SAE (hostapd's order: commit answers commit, confirm
    /// answers a valid confirm, a bad one is ignored).
    fn sae_frame(&mut self, f: &[u8]) -> Option<MgmtFrame> {
        let (pw, h2e, token) = self.sae?;
        let seq = u16::from_le_bytes([f[26], f[27]]);
        let status = u16::from_le_bytes([f[28], f[29]]);
        let body = &f[30..];
        let reply = |seq: u16, status: u16, b: &[u8]| {
            let mut r = hdr(0xB0, STA, AP);
            r.extend([3, 0]);
            r.extend(seq.to_le_bytes());
            r.extend(status.to_le_bytes());
            r.extend(b);
            MgmtFrame::from_slice(&r).unwrap()
        };
        if seq == 1 {
            assert_eq!(status, if h2e { 126 } else { 0 });
            if token && !self.token_asked {
                self.token_asked = true;
                let mut b = vec![19, 0];
                if h2e {
                    b.extend([255, 33, 93]);
                }
                b.extend([0xC5; 32]);
                return Some(reply(1, 76, &b));
            }
            // The token came back: H&P after the group, H2E in a container.
            let commit = if token && h2e {
                assert_eq!(&body[sae::COMMIT_LEN..sae::COMMIT_LEN + 3], &[255, 33, 93]);
                body[..sae::COMMIT_LEN].to_vec()
            } else if token {
                assert_eq!(&body[2..34], &[0xC5; 32]);
                [&body[..2], &body[34..]].concat()
            } else {
                body.to_vec()
            };
            let pwe = if h2e {
                sae::pwe_from_pt(&sae::pt(b"LongNet", pw, None), &AP, &STA)
            } else {
                sae::pwe_hunting_and_pecking(pw, &AP, &STA).unwrap()
            };
            let mut n = 3u8;
            let mut ex = Sae::new(&pwe, h2e, || {
                n = n.wrapping_mul(13).wrapping_add(5);
                [n; 32]
            })
            .unwrap();
            ex.process_commit(&commit).unwrap();
            let mut c: heapless::Vec<u8, 128> = heapless::Vec::new();
            ex.write_commit(None, &mut c).unwrap();
            self.sae_ap = Some(ex);
            return Some(reply(1, status, &c));
        }
        let ex = self.sae_ap.as_mut()?;
        ex.check_confirm(body).ok()?;
        self.sae_pmk = ex.pmk().map(|(p, _)| p);
        let c = ex.write_confirm().unwrap();
        Some(reply(2, 0, &c))
    }
}

impl Radio for FakeAp {
    type Error = ();

    fn mac(&self) -> [u8; 6] {
        STA
    }

    async fn set_channel(&mut self, ch: u8) -> Result<(), ()> {
        self.channel = ch;
        Ok(())
    }

    async fn scan_mode(&mut self, on: bool) -> Result<(), ()> {
        self.scanning.push(on);
        Ok(())
    }

    async fn tx_mgmt(&mut self, f: &[u8]) -> Result<(), ()> {
        self.sent.push(f.to_vec());
        if self.channel != AP_CH {
            return Ok(());
        }
        let resp = |fc: u8, body: &[u8]| {
            let mut r = hdr(fc, STA, AP);
            r.extend(body);
            MgmtFrame::from_slice(&r).unwrap()
        };
        match f[0] {
            0x40 => {
                let b = self.beacon(0x50, STA);
                self.rx.push_back(b);
            }
            0xB0 if self.drop_auth > 0 => self.drop_auth -= 1,
            0xB0 if f[24] == 3 => {
                if let Some(r) = self.sae_frame(f) {
                    self.rx.push_back(r);
                }
            }
            0xB0 => {
                let mut b = vec![0, 0, 2, 0];
                b.extend(self.auth_status.to_le_bytes());
                self.rx.push_back(resp(0xB0, &b));
            }
            0x00 => {
                self.rx
                    .push_back(resp(0x10, &[0x01, 0x04, 0, 0, 0x05, 0xC0, 1, 1, 0x82]));
                if let Some(r) = &self.rsne {
                    // The station's RSNE must be ours (same AKM / caps here).
                    let h2e = matches!(self.sae, Some((_, true, _)));
                    let rsnxe: &[u8] = if h2e { &sae::RSNXE_H2E } else { &[] };
                    assert!(
                        f.ends_with(&[&r[..], rsnxe, &longfred_80211::roam::STA_CAPS[..]].concat()),
                        "own RSNE, (RSNXE,) then the 11k/v capabilities"
                    );
                    let pmk = match self.sae {
                        Some(_) => self.sae_pmk.expect("SAE before association"),
                        None => pmk_from_passphrase(PASS, b"LongNet"),
                    };
                    let mut gk = heapless::Vec::new();
                    gk.extend_from_slice(&[0x33; 16]).unwrap();
                    let gtk = Gtk { index: 1, key: gk };
                    let mut a = Authenticator::new(pmk, AP, STA, r, gtk, [0x44; 32]);
                    if let Some(i) = self.igtk.clone() {
                        a = a.with_igtk(i);
                    }
                    if h2e {
                        // hostapd: own RSNXE in message 3, the station's in 2.
                        a = a.with_rsnxe(&sae::RSNXE_H2E, &sae::RSNXE_H2E);
                    }
                    let mut m1 = Frame::new();
                    a.start(&mut m1).unwrap();
                    self.eapol.push_back(eth(&m1));
                    self.auth = Some(a);
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn tx_mgmt_protected(&mut self, f: &[u8]) -> Result<(), ()> {
        self.protected_sent.push(f.to_vec());
        Ok(())
    }

    async fn tx_eapol(&mut self, e: &[u8], protect: bool) -> Result<(), ()> {
        self.eapol_sent.push((e.to_vec(), protect));
        assert_eq!(&e[..6], &AP);
        let Some(a) = self.auth.as_mut() else {
            return Ok(());
        };
        let mut out = Frame::new();
        match a.on_eapol(&e[14..], &mut out) {
            Ok(AuthEvent::Send) => self.eapol.push_back(eth(&out)),
            Ok(AuthEvent::Completed { tk }) => self.ap_tk = Some(tk),
            Err(_) => {}
        }
        Ok(())
    }

    async fn rx_eapol(&mut self) -> Result<EapolFrame, ()> {
        match self.eapol.pop_front() {
            Some(e) => Ok(e),
            None => core::future::pending().await,
        }
    }

    async fn rx(&mut self) -> Result<Received, ()> {
        if let Some(e) = self.eapol.pop_front() {
            return Ok(Received::Eapol(e));
        }
        match self.rx.pop_front() {
            Some(f) => Ok(Received::Mgmt(f, -48)),
            None => core::future::pending().await,
        }
    }

    async fn set_key(&mut self, k: &Key) -> Result<(), ()> {
        self.keys.push(*k);
        Ok(())
    }

    async fn port_open(&mut self) -> Result<(), ()> {
        self.port = true;
        Ok(())
    }

    async fn rx_ba(&mut self, tid: u8, start: Option<(u16, u16)>) -> Result<(), ()> {
        self.ba.push((tid, start));
        Ok(())
    }

    async fn rx_mgmt(&mut self) -> Result<(MgmtFrame, i8), ()> {
        match self.rx.pop_front() {
            Some(f) => Ok((f, -48)),
            None => core::future::pending().await,
        }
    }

    async fn join(&mut self, bss: &Bss) -> Result<(), ()> {
        self.channel = bss.channel;
        self.joined = Some(bss.bssid);
        Ok(())
    }

    async fn associated(&mut self, _bss: &Bss, aid: u16) -> Result<(), ()> {
        self.associated = Some(aid);
        Ok(())
    }

    async fn leave(&mut self) -> Result<(), ()> {
        self.left += 1;
        self.associated = None;
        Ok(())
    }
}

fn scanned(ap: &mut FakeAp) -> Bss {
    let mut t = ScanTable::new();
    block_on(sme::scan(ap, &[1, AP_CH], b"", &mut t)).unwrap();
    assert_eq!(t.len(), 1);
    t[0].clone()
}

#[test]
fn scan_finds_the_ap_with_rates() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    assert_eq!(
        (b.ssid.as_str(), b.bssid, b.channel, b.rssi),
        ("LongNet", AP, AP_CH, -48)
    );
    assert_eq!(b.rates, 0x0FFF);
    assert_eq!(b.basic, 0x0003);
    assert!(b.is_open());
    assert_eq!(ap.scanning, [true, false]);
    // One wildcard probe request per channel.
    let probes: Vec<_> = ap.sent.iter().filter(|f| f[0] == 0x40).collect();
    assert_eq!(probes.len(), 2);
    assert_eq!(&probes[0][24..26], &[0, 0]);
}

#[test]
fn join_open_network() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    ap.drop_auth = 1; // first authentication lost: retried
    let aid = block_on(sme::join(&mut ap, &b, &[])).unwrap();
    assert_eq!(aid, 5);
    assert_eq!(ap.associated, Some(5));
    assert_eq!(ap.joined, Some(AP));
    let auths = ap.sent.iter().filter(|f| f[0] == 0xB0).count();
    assert_eq!(auths, 2);
    let req = ap.sent.iter().find(|f| f[0] == 0x00).unwrap();
    assert_eq!(&req[4..10], &AP);
    assert_eq!(u16::from_le_bytes([req[24], req[25]]), 0x0401);
    // SSID, rates with the BSS's basic flags, extended rates.
    assert_eq!(
        &req[28..37],
        &[0, 7, b'L', b'o', b'n', b'g', b'N', b'e', b't']
    );
    assert_eq!(&req[37..41], &[1, 8, 0x82, 0x84]);
    assert_eq!(&req[47..49], &[50, 4]);
}

#[test]
fn join_refused_leaves() {
    let mut ap = FakeAp {
        auth_status: 17,
        ..FakeAp::default()
    };
    let b = scanned(&mut ap);
    assert_eq!(
        block_on(sme::join(&mut ap, &b, &[])),
        Err(JoinError::Auth(17))
    );
    assert_eq!(ap.left, 1);
}

#[test]
fn join_times_out() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    ap.drop_auth = 3;
    assert_eq!(
        block_on(sme::join(&mut ap, &b, &[])),
        Err(JoinError::Timeout)
    );
}

#[test]
fn supervision_tracks_beacons_until_deauth() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    ap.rx.push_back(beacon_like(0x80, [0xFF; 6]));
    let mut d = hdr(0xC0, STA, AP);
    d.extend(7u16.to_le_bytes());
    ap.rx.push_back(MgmtFrame::from_slice(&d).unwrap());
    let mut link = sme::LinkState::new(0);
    assert_eq!(
        block_on(sme::supervise(&mut ap, &b, &mut link, None)),
        LinkLoss::Kicked(7)
    );
    assert_eq!(link.rssi, -48);
    assert_eq!(ap.left, 1);
    assert!(matches!(parse_sta(&d), StaIn::Leave { reason: 7, .. }));
}

#[test]
fn ethernet_round_trip_through_80211() {
    let mut eth = vec![];
    eth.extend([0xAA; 6]); // DA
    eth.extend(STA); // SA
    eth.extend([0x08, 0x00]);
    eth.extend(b"payload");
    let mut f = [0u8; 128];
    let n = ethernet_to_data(&eth, &AP, 0x123, &mut f).unwrap();
    assert_eq!(&f[..2], &[0x08, 0x01], "data, To-DS");
    assert_eq!(&f[4..10], &AP);
    // As the AP would forward it back (From-DS): DA = A1, SA = A3.
    let mut back = f[..n].to_vec();
    back[1] = 0x02;
    back[4..10].copy_from_slice(&STA);
    back[10..16].copy_from_slice(&AP);
    back[16..22].copy_from_slice(&[0xAA; 6]);
    let d = parse_data(&back, 0).unwrap();
    assert_eq!(d.seq, 0x123);
    let mut out = [0u8; 64];
    let m = snap_to_ethernet(&d.da, &d.sa, d.body, &mut out).unwrap();
    assert_eq!(&out[12..m], &eth[12..]);
}

#[test]
fn cancelled_supervision_keeps_the_beacon_clock() {
    use embassy_futures::select::select;
    use embassy_time::{Duration, Timer};
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    let mut link = sme::LinkState::new(-50);
    let t0 = link.last_beacon;
    // No beacon: a cancelled round must not restart the loss timer.
    for _ in 0..3 {
        let _ = block_on(select(
            sme::supervise(&mut ap, &b, &mut link, None),
            Timer::after(Duration::from_millis(5)),
        ));
    }
    assert_eq!(link.last_beacon, t0);
    assert_eq!(ap.left, 0);
}

fn scanned_protected(ap: &mut FakeAp) -> Bss {
    let b = scanned(ap);
    assert!(!b.is_open());
    b
}

#[test]
fn wpa2_connect_installs_keys_after_message_4() {
    let mut ap = FakeAp::protected(false);
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let rsn = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32])).unwrap();
    let rsn = rsn.unwrap();
    assert!(!rsn.pmf);
    // Messages 2 and 4 went out unprotected; then keys, then the port.
    assert_eq!(ap.eapol_sent.len(), 2);
    assert!(ap.eapol_sent.iter().all(|(_, p)| !p));
    let tk = ap.ap_tk.expect("AP completed");
    assert_eq!(
        ap.keys,
        [
            Key::Pairwise(tk),
            Key::Group {
                index: 1,
                key: [0x33; 16]
            }
        ]
    );
    assert!(ap.port);
}

#[test]
fn wrong_passphrase_times_out_and_leaves() {
    let mut ap = FakeAp::protected(false);
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(b"wrong-pass", b"LongNet");
    let r = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]));
    assert!(matches!(r, Err(sme::ConnectError::Handshake)));
    assert!(ap.keys.is_empty());
    assert!(!ap.port);
    assert_eq!(ap.left, 1);
    // Deauthenticated on the way out.
    assert!(ap.sent.iter().any(|f| f[0] == 0xC0));
}

#[test]
fn pmf_rejects_forged_deauth_and_answers_sa_query() {
    let mut ap = FakeAp::protected(true);
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let mut rsn = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    assert!(rsn.pmf);
    let deauth = |da: [u8; 6], prot: bool| {
        let mut d = hdr(0xC0, da, AP);
        if prot {
            d[1] |= 0x40;
        }
        d.extend(2u16.to_le_bytes());
        d
    };
    // Forged: unprotected unicast and unsigned broadcast deauth are ignored.
    ap.rx
        .push_back(MgmtFrame::from_slice(&deauth(STA, false)).unwrap());
    ap.rx
        .push_back(MgmtFrame::from_slice(&deauth([0xFF; 6], false)).unwrap());
    // SA Query request (protected) → protected response with the same id.
    let mut q = hdr(0xD0, STA, AP);
    q[1] |= 0x40;
    q.extend([8, 0, 0xAB, 0xCD]);
    ap.rx.push_back(MgmtFrame::from_slice(&q).unwrap());
    // A broadcast deauth with a valid BIP MIC ends the link.
    let mut signed = [0u8; 64];
    let n =
        longfred_wpa::bip::sign(&[0x5A; 16], 4, 2, &deauth([0xFF; 6], false), &mut signed).unwrap();
    ap.rx
        .push_back(MgmtFrame::from_slice(&signed[..n]).unwrap());
    let mut link = sme::LinkState::new(-40);
    assert_eq!(
        block_on(sme::supervise(&mut ap, &b, &mut link, Some(&mut rsn))),
        LinkLoss::Kicked(2)
    );
    assert_eq!(ap.protected_sent.len(), 1);
    assert_eq!(&ap.protected_sent[0][24..], &[8, 1, 0xAB, 0xCD]);
    // A replayed BIP frame (same IPN) would now be ignored.
    assert!(longfred_wpa::bip::verify(&[0x5A; 16], &signed[..n]).is_ok());
}

#[test]
fn addba_is_accepted_and_delba_stops() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    // ADDBA request: token 5, TID 3 (params bits 2-5), timeout 0, SSN 0x123.
    let params: u16 = 1 << 1 | 3 << 2 | 64 << 6;
    let mut req = hdr(0xD0, STA, AP);
    req.extend([3, 0, 5]);
    req.extend(params.to_le_bytes());
    req.extend(0u16.to_le_bytes());
    req.extend((0x123u16 << 4).to_le_bytes());
    ap.rx.push_back(MgmtFrame::from_slice(&req).unwrap());
    // DELBA for TID 3 (params bits 12-15), then deauthentication.
    let mut del = hdr(0xD0, STA, AP);
    del.extend([3, 2]);
    del.extend((3u16 << 12).to_le_bytes());
    del.extend(1u16.to_le_bytes());
    ap.rx.push_back(MgmtFrame::from_slice(&del).unwrap());
    let mut d = hdr(0xC0, STA, AP);
    d.extend(3u16.to_le_bytes());
    ap.rx.push_back(MgmtFrame::from_slice(&d).unwrap());
    let mut link = sme::LinkState::new(0);
    assert_eq!(
        block_on(sme::supervise(&mut ap, &b, &mut link, None)),
        LinkLoss::Kicked(3)
    );
    assert_eq!(ap.ba, [(3, Some((0x123, sme::BA_BUFFER))), (3, None)]);
    let resp = ap
        .sent
        .iter()
        .find(|f| f[0] == 0xD0 && f[24..26] == [3, 1])
        .unwrap();
    assert_eq!((resp[26], resp[27], resp[28]), (5, 0, 0), "token, success");
    let p = u16::from_le_bytes([resp[29], resp[30]]);
    assert_eq!(((p >> 2) & 0xF, p >> 6, p & 1), (3, sme::BA_BUFFER, 0));
}

fn sae_random() -> impl FnMut() -> [u8; 32] {
    let mut n = 9u8;
    move || {
        n = n.wrapping_mul(29).wrapping_add(11);
        let mut r = [n; 32];
        r[0] = 0x21;
        r
    }
}

#[test]
fn wpa3_sae_hunting_and_pecking_and_h2e_with_token() {
    for (h2e, token) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut ap = FakeAp::wpa3(b"wpa3-secret", h2e, token);
        let b = scanned_protected(&mut ap);
        assert_eq!(b.h2e, h2e);
        let rsn = block_on(sme::connect_sae(
            &mut ap,
            &b,
            b"wpa3-secret",
            &mut sae_random(),
            [0x11; 32],
        ))
        .unwrap();
        assert!(rsn.pmf, "PMF with SAE");
        let tk = ap.ap_tk.expect("4-way with the SAE PMK");
        assert_eq!(ap.keys[0], Key::Pairwise(tk));
        assert!(ap.port);
        // Commit (twice with a token), confirm, association.
        let auths: Vec<_> = ap.sent.iter().filter(|f| f[0] == 0xB0).collect();
        assert_eq!(auths.len(), if token { 3 } else { 2 });
        assert!(auths.iter().all(|f| f[24] == 3));
    }
}

#[test]
fn wpa3_wrong_password_gets_no_confirm() {
    let mut ap = FakeAp::wpa3(b"wpa3-secret", false, false);
    let b = scanned_protected(&mut ap);
    let r = block_on(sme::connect_sae(
        &mut ap,
        &b,
        b"not-the-one",
        &mut sae_random(),
        [0x11; 32],
    ));
    assert!(matches!(r, Err(sme::ConnectError::Handshake)));
    assert!(ap.keys.is_empty());
    assert_eq!(ap.left, 1);
    assert!(ap.associated.is_none());
}
