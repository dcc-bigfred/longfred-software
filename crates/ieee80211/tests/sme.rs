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
    /// Answer our SA Query requests (PMF).
    answer_sa_query: bool,
    /// `set_key` takes this long (USB round trips of a real dongle).
    slow_keys_ms: u64,
    /// Deauthenticate (reason 15) after a message 2 with a bad MIC.
    deauth_on_bad_mic: bool,
    /// PMKSA of the last SAE (PMKID, PMK): an association with that PMKID
    /// after Open System authentication skips SAE; another PMKID is
    /// refused with status 53.
    pmksa: Option<([u8; 16], [u8; 32])>,
}

/// Element `id` (with its header) of an element list.
fn find_ie_hdr(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        if ies[0] == id {
            return ies.get(..n);
        }
        ies = ies.get(n..)?;
    }
    None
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
        self.pmksa = ex.pmk().map(|(p, id)| (id, p));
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
                // PMKSA caching: the station's RSNE names a PMKID.
                let req_rsne = find_ie_hdr(&f[28..], 48).map(<[u8]>::to_vec);
                let pmkid = req_rsne
                    .as_deref()
                    .and_then(rsn::RsnInfo::parse)
                    .and_then(|i| i.pmkids.first().copied());
                let cached = match (pmkid, self.pmksa) {
                    (None, _) => None,
                    (Some(id), Some((known, pmk))) if id == known => Some(pmk),
                    (Some(_), _) => {
                        // hostapd: "invalid PMKID".
                        self.rx.push_back(resp(0x10, &[0x01, 0x04, 53, 0, 0, 0]));
                        return Ok(());
                    }
                };
                self.rx
                    .push_back(resp(0x10, &[0x01, 0x04, 0, 0, 0x05, 0xC0, 1, 1, 0x82]));
                if let Some(r) = &self.rsne {
                    // The station's RSNE must be ours (same AKM / caps here).
                    let h2e = matches!(self.sae, Some((_, true, _)));
                    let rsnxe: &[u8] = if h2e { &sae::RSNXE_H2E } else { &[] };
                    if cached.is_none() {
                        assert!(
                            f.ends_with(
                                &[&r[..], rsnxe, &longfred_80211::roam::STA_CAPS[..]].concat()
                            ),
                            "own RSNE, (RSNXE,) then the 11k/v capabilities"
                        );
                    }
                    let pmk = match (cached, self.sae) {
                        (Some(pmk), _) => pmk,
                        (None, Some(_)) => self.sae_pmk.expect("SAE before association"),
                        (None, None) => pmk_from_passphrase(PASS, b"LongNet"),
                    };
                    let mut gk = heapless::Vec::new();
                    gk.extend_from_slice(&[0x33; 16]).unwrap();
                    let gtk = Gtk {
                        index: 1,
                        key: gk,
                        rsc: 0,
                    };
                    let mut a = Authenticator::new(pmk, AP, STA, r, gtk, [0x44; 32]);
                    if cached.is_some()
                        && let Some(sr) = &req_rsne
                    {
                        a = a.with_sta_rsne(sr);
                    }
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
        if self.answer_sa_query && f.get(24..26) == Some(&[8, 0]) {
            let mut r = hdr(0xD0, STA, AP);
            r[1] |= 0x40;
            r.extend([8, 1, f[26], f[27]]);
            self.rx.push_back(MgmtFrame::from_slice(&r).unwrap());
        }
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
            Err(longfred_wpa::fourway::HandshakeError::Mic) if self.deauth_on_bad_mic => {
                let mut d = hdr(0xC0, STA, AP);
                d.extend(15u16.to_le_bytes());
                self.rx.push_back(MgmtFrame::from_slice(&d).unwrap());
            }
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
        if self.slow_keys_ms > 0 {
            embassy_time::Timer::after_millis(self.slow_keys_ms).await;
        }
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
                key: [0x33; 16],
                rsc: 0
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
    // The unprotected unicast deauthentication started an SA Query of
    // ours (R3; the broadcast one came while it ran); then the answer to
    // the AP's.
    assert_eq!(ap.protected_sent.len(), 2);
    assert_eq!(&ap.protected_sent[0][24..26], &[8, 0]);
    assert_eq!(&ap.protected_sent[1][24..], &[8, 1, 0xAB, 0xCD]);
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

fn pmf_link(ap: &mut FakeAp) -> (Bss, sme::Rsn) {
    let b = scanned_protected(ap);
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let rsn = block_on(sme::connect(ap, &b, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    assert!(rsn.pmf);
    (b, rsn)
}

fn unprotected_deauth() -> MgmtFrame {
    let mut d = hdr(0xC0, STA, AP);
    d.extend(7u16.to_le_bytes());
    MgmtFrame::from_slice(&d).unwrap()
}

/// R3: under PMF an unprotected deauthentication makes the station ask the
/// AP (protected SA Query); an answer keeps the link, and a second one
/// within the rate limit sends nothing.
#[test]
fn pmf_sa_query_answered_keeps_the_link() {
    use embassy_time::Timer;
    let mut ap = FakeAp {
        answer_sa_query: true,
        ..FakeAp::protected(true)
    };
    let (b, mut rsn) = pmf_link(&mut ap);
    ap.rx.push_back(unprotected_deauth());
    let mut link = sme::LinkState::new(-40);
    let r = block_on(sme::supervise_until(
        &mut ap,
        &b,
        &mut link,
        Some(&mut rsn),
        Timer::after_millis(1500),
    ));
    assert_eq!(r, None, "link kept");
    assert!(!link.sa_query_pending());
    assert_eq!(ap.protected_sent.len(), 1);
    assert_eq!(&ap.protected_sent[0][24..26], &[8, 0]);
    assert_eq!(ap.left, 0);
    // Rate limit: another forged deauthentication right after: no query.
    ap.rx.push_back(unprotected_deauth());
    let r = block_on(sme::supervise_until(
        &mut ap,
        &b,
        &mut link,
        Some(&mut rsn),
        Timer::after_millis(300),
    ));
    assert_eq!(r, None);
    assert_eq!(ap.protected_sent.len(), 1);
}

/// R3: no answer to the SA Query in about a second ends the link (the AP
/// restarted and forgot us); requests are retried meanwhile.
#[test]
fn pmf_sa_query_unanswered_ends_the_link() {
    let mut ap = FakeAp::protected(true);
    let (b, mut rsn) = pmf_link(&mut ap);
    ap.rx.push_back(unprotected_deauth());
    let mut link = sme::LinkState::new(-40);
    let t0 = embassy_time::Instant::now();
    assert_eq!(
        block_on(sme::supervise(&mut ap, &b, &mut link, Some(&mut rsn))),
        LinkLoss::SaQueryTimeout(7)
    );
    let ms = t0.elapsed().as_millis();
    assert!((900..2000).contains(&ms), "{ms} ms");
    let queries = ap
        .protected_sent
        .iter()
        .filter(|f| f[24..26] == [8, 0])
        .count();
    assert!((3..=6).contains(&queries), "{queries} requests");
    assert_eq!(ap.left, 1);
}

/// F1: the caller's tick only races the wait for the next frame: a group
/// rekey whose key installation is still running when the tick comes is
/// finished (group message 2 out and the GTK in, with its RSC).
#[test]
fn supervise_until_finishes_a_rekey_in_progress() {
    use embassy_time::Timer;
    let mut ap = FakeAp::protected(false);
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let mut rsn = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    let mut gk = heapless::Vec::new();
    gk.extend_from_slice(&[0x66; 16]).unwrap();
    let new = Gtk {
        index: 2,
        key: gk,
        rsc: 77,
    };
    let mut g1 = Frame::new();
    ap.auth
        .as_mut()
        .unwrap()
        .group_rekey(&new, &mut g1)
        .unwrap();
    ap.eapol.push_back(eth(&g1));
    ap.slow_keys_ms = 50;
    let sent = ap.eapol_sent.len();
    let mut link = sme::LinkState::new(-40);
    let r = block_on(sme::supervise_until(
        &mut ap,
        &b,
        &mut link,
        Some(&mut rsn),
        Timer::after_millis(5),
    ));
    assert_eq!(r, None);
    assert_eq!(ap.eapol_sent.len(), sent + 1, "group message 2");
    assert!(ap.eapol_sent.last().unwrap().1, "protected");
    assert_eq!(
        ap.keys.last(),
        Some(&Key::Group {
            index: 2,
            key: [0x66; 16],
            rsc: 77
        })
    );
}

/// W7: a PTK rekey started by the AP (new message 1 under the keys in
/// use) installs the new TK after message 4.
#[test]
fn ptk_rekey_installs_the_new_tk() {
    use embassy_time::Timer;
    let mut ap = FakeAp::protected(false);
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let mut rsn = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    let old = ap.ap_tk.unwrap();
    let a = ap.auth.as_mut().unwrap();
    a.renew_anonce([0x99; 32]);
    let mut m1 = Frame::new();
    a.start(&mut m1).unwrap();
    ap.eapol.push_back(eth(&m1));
    let mut link = sme::LinkState::new(-40);
    let r = block_on(sme::supervise_until(
        &mut ap,
        &b,
        &mut link,
        Some(&mut rsn),
        Timer::after_millis(50),
    ));
    assert_eq!(r, None);
    let new = ap.ap_tk.unwrap();
    assert_ne!(new, old, "the AP completed the rekey");
    assert!(ap.keys.contains(&Key::Pairwise(new)), "new TK installed");
    // Messages 2 and 4 of the rekey went out under the old keys.
    let n = ap.eapol_sent.len();
    assert!(ap.eapol_sent[n - 2..].iter().all(|(_, p)| *p));
}

/// W1: credentials never go to an open BSS (an open twin of the network);
/// without them an RSN network is no candidate either.
#[test]
fn credentials_never_go_to_an_open_bss() {
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    assert!(b.security_fits(false) && !b.security_fits(true));
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let r = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]));
    assert!(matches!(r, Err(sme::ConnectError::Unsupported)));
    assert!(ap.sent.iter().all(|f| f[0] != 0xB0), "no authentication");
    let mut prot = FakeAp::protected(false);
    let p = scanned_protected(&mut prot);
    assert!(p.security_fits(true) && !p.security_fits(false));
}

/// S6: a deauthentication from the AP during the 4-way handshake (wrong
/// passphrase) ends it at once instead of after the handshake timeout.
#[test]
fn deauth_during_the_handshake_ends_it_at_once() {
    let mut ap = FakeAp {
        deauth_on_bad_mic: true,
        ..FakeAp::protected(false)
    };
    let b = scanned_protected(&mut ap);
    let pmk = pmk_from_passphrase(b"wrong-pass", b"LongNet");
    let t0 = embassy_time::Instant::now();
    let r = block_on(sme::connect(&mut ap, &b, Some(pmk), [0x11; 32]));
    assert!(matches!(r, Err(sme::ConnectError::Kicked(15))));
    assert!(t0.elapsed().as_millis() < 1000);
    assert!(ap.keys.is_empty());
}

/// W1: candidates of a network: no open twin with a passphrase, no RSN
/// AP without one. W5 (owner's decision): a WPA2-only AP stays a candidate
/// next to a WPA3 AP of the same SSID, chosen by signal; each is joined
/// with what it offers.
#[test]
fn candidates_follow_the_credentials_wpa2_and_wpa3_alike() {
    let mut open = FakeAp::default();
    let mut twin = scanned(&mut open);
    twin.bssid = [2, 0, 0, 0, 0, 0x77];
    twin.rssi = -30;
    let mut wpa2 = scanned_protected(&mut FakeAp::protected(true));
    wpa2.rssi = -40;
    let mut wpa3 = scanned_protected(&mut FakeAp::wpa3(b"wpa3-secret", false, false));
    wpa3.bssid = [2, 0, 0, 0, 0, 0x33];
    wpa3.rssi = -60;
    let table = [twin.clone(), wpa2.clone(), wpa3.clone()];
    let c = sme::Candidates {
        ssid: "LongNet",
        with_password: true,
    };
    assert!(wpa3.wpa3() && !wpa2.wpa3());
    assert_eq!(c.best(&table, None, i8::MIN), Some(wpa2.clone()));
    let order: heapless::Vec<usize, 4> = c.ranked(&table, |_| false);
    assert_eq!(order.as_slice(), &[1, 2], "WPA2 (stronger), then WPA3");
    assert_eq!(
        c.best(&table, Some(wpa2.bssid), i8::MIN),
        Some(wpa3.clone())
    );
    let open_only = sme::Candidates {
        ssid: "LongNet",
        with_password: false,
    };
    assert_eq!(open_only.best(&table, None, i8::MIN), Some(twin));
}

/// W5 (owner's decision): after a WPA3 association with one AP of the
/// SSID, a WPA2-only AP of the same SSID is still joined (with WPA2-PSK).
#[test]
fn wpa2_only_ap_joinable_after_a_wpa3_ap_of_the_ssid() {
    let mut ap3 = FakeAp::wpa3(b"secret-pw", false, false);
    let b3 = scanned_protected(&mut ap3);
    block_on(sme::connect_sae(
        &mut ap3,
        &b3,
        b"secret-pw",
        &mut sae_random(),
        [0x11; 32],
    ))
    .unwrap();
    let mut ap2 = FakeAp::protected(true);
    let b2 = scanned_protected(&mut ap2);
    let c = sme::Candidates {
        ssid: "LongNet",
        with_password: true,
    };
    assert!(c.fits(&b2), "still a candidate");
    let pmk = pmk_from_passphrase(PASS, b"LongNet");
    let rsn = block_on(sme::connect(&mut ap2, &b2, Some(pmk), [0x12; 32]))
        .unwrap()
        .unwrap();
    assert!(!rsn.sae() && rsn.pmf);
    assert!(ap2.port);
}

/// S4: after one SAE the next association with that AP uses the PMKSA
/// (Open System authentication, the PMKID in the RSNE, no SAE frames, the
/// 4-way with the cached PMK); an AP that lost it refuses with status 53
/// and a full SAE follows in the same connect. The password element is
/// computed once per AP.
#[test]
fn wpa3_pmksa_caching_skips_sae_and_falls_back() {
    let mut cache = sme::SaeCache::new();
    let mut ap = FakeAp::wpa3(b"wpa3-secret", true, false);
    let b = scanned_protected(&mut ap);
    let mut rnd = sae_random();
    let auth = sme::Auth::Sae(b"wpa3-secret", &mut rnd, Some(&mut cache));
    block_on(sme::connect_auth(&mut ap, &b, auth, [0x11; 32])).unwrap();
    assert!(cache.has_pmksa(&AP));
    let sae_frames = |a: &FakeAp| a.sent.iter().filter(|f| f[0] == 0xB0 && f[24] == 3).count();
    assert_eq!(sae_frames(&ap), 2);

    // Reconnect to the same AP, which kept the PMKSA.
    let mut again = FakeAp::wpa3(b"wpa3-secret", true, false);
    again.pmksa = ap.pmksa;
    let mut rnd = sae_random();
    let auth = sme::Auth::Sae(b"wpa3-secret", &mut rnd, Some(&mut cache));
    let rsn = block_on(sme::connect_auth(&mut again, &b, auth, [0x12; 32]))
        .unwrap()
        .unwrap();
    assert_eq!(sae_frames(&again), 0, "no SAE");
    let open_auth = again.sent.iter().filter(|f| f[0] == 0xB0).count();
    assert_eq!(open_auth, 1, "Open System authentication");
    let tk = again.ap_tk.expect("4-way with the cached PMK");
    assert_eq!(again.keys[0], Key::Pairwise(tk));
    assert!(again.port && rsn.pmf && rsn.sae());

    // The AP restarted and forgot it: status 53, then SAE at once.
    let mut fresh = FakeAp::wpa3(b"wpa3-secret", true, false);
    let mut rnd = sae_random();
    let auth = sme::Auth::Sae(b"wpa3-secret", &mut rnd, Some(&mut cache));
    block_on(sme::connect_auth(&mut fresh, &b, auth, [0x13; 32])).unwrap();
    let assocs = fresh.sent.iter().filter(|f| f[0] == 0x00).count();
    assert_eq!(assocs, 2, "refused with the PMKID, then after SAE");
    assert_eq!(sae_frames(&fresh), 2);
    assert!(fresh.ap_tk.is_some() && fresh.port);
    assert!(cache.has_pmksa(&AP), "the new PMKSA");
}

/// S4: the cached password element is the one computed directly (H2E via
/// the cached PT, and hunting-and-pecking); other credentials or another
/// own MAC are not served from the cache.
#[test]
fn sae_cache_password_elements() {
    let mut c = sme::SaeCache::new();
    for h2e in [true, false] {
        let direct = sme::sae_pwe(b"LongNet", b"pw-one", &STA, &AP, h2e).unwrap();
        let first = c.pwe(b"LongNet", b"pw-one", &STA, &AP, h2e).unwrap();
        let again = c.pwe(b"LongNet", b"pw-one", &STA, &AP, h2e).unwrap();
        assert_eq!(first.to_bytes(), direct.to_bytes());
        assert_eq!(again.to_bytes(), direct.to_bytes());
    }
    let other = c.pwe(b"LongNet", b"pw-two", &STA, &AP, false).unwrap();
    let want = sme::sae_pwe(b"LongNet", b"pw-two", &STA, &AP, false).unwrap();
    assert_eq!(other.to_bytes(), want.to_bytes());
    let mac2 = [2, 0, 0, 0, 0, 9];
    let m = c.pwe(b"LongNet", b"pw-two", &mac2, &AP, true).unwrap();
    let want = sme::sae_pwe(b"LongNet", b"pw-two", &mac2, &AP, true).unwrap();
    assert_eq!(m.to_bytes(), want.to_bytes());
}

/// F2: the beacons of a supervision period give one mean signal (the
/// sample of the roaming average); none without beacons.
#[test]
fn beacon_signal_mean_per_period() {
    use embassy_time::Timer;
    let mut ap = FakeAp::default();
    let b = scanned(&mut ap);
    for _ in 0..3 {
        let f = ap.beacon(0x80, [0xFF; 6]);
        ap.rx.push_back(f);
    }
    let mut link = sme::LinkState::new(-70);
    let r = block_on(sme::supervise_until(
        &mut ap,
        &b,
        &mut link,
        None,
        Timer::after_millis(20),
    ));
    assert_eq!(r, None);
    assert_eq!(link.take_mean(), Some(-48));
    assert_eq!(link.take_mean(), None, "taken");
}
