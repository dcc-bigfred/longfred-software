//! FT-PSK (802.11r) and 802.11k / v against two fake APs of one mobility
//! domain. The AP side uses `longfred_wpa::ft` (checked against hostapd).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::VecDeque;

use embassy_futures::block_on;
use longfred_80211::sme::{
    self, Bss, EapolFrame, Key, LinkLoss, MgmtFrame, Radio, Received, ScanTable,
};
use longfred_wpa::Authenticator;
use longfred_wpa::crypto::{aes_wrap, pmk_from_passphrase};
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::ft;
use longfred_wpa::rsn::{self, Akm, Gtk, RsnInfo};

const STA: [u8; 6] = [2, 0, 0, 0, 0, 1];
const AP1: [u8; 6] = [2, 0xA1, 0, 0, 0, 1];
const AP2: [u8; 6] = [2, 0xA2, 0, 0, 0, 2];
const SSID: &[u8] = b"Yard";
const MDID: [u8; 2] = [0xA1, 0xB2];
const R0KH: &[u8] = b"r0kh";
const PASS: &[u8] = b"track-power";

fn ap_channel(ap: [u8; 6]) -> u8 {
    if ap == AP1 { 1 } else { 6 }
}

fn find(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        if ies[0] == id {
            return ies.get(..n);
        }
        ies = ies.get(n..)?;
    }
    None
}

#[derive(Default)]
struct Air {
    channel: u8,
    rx: VecDeque<MgmtFrame>,
    eapol: VecDeque<EapolFrame>,
    sent: Vec<Vec<u8>>,
    /// Channel of each frame in `sent`.
    sent_on: Vec<u8>,
    auth: Option<Authenticator>,
    /// Target AP state after FT authentication: (PTK, ANonce, R1Name).
    ft_ptk: Option<(longfred_wpa::crypto::Ptk, [u8; 32], [u8; 16])>,
    keys: Vec<Key>,
    port: bool,
    joined: Option<[u8; 6]>,
    left: u32,
}

fn rsne() -> Vec<u8> {
    rsn::build_rsne(Akm::FtPsk, 0).to_vec()
}

fn hdr(fc: u8, da: [u8; 6], ap: [u8; 6]) -> Vec<u8> {
    let mut f = vec![fc, 0, 0, 0];
    f.extend(da);
    f.extend(ap);
    f.extend(ap);
    f.extend([0, 0]);
    f
}

fn mgmt(f: &[u8]) -> MgmtFrame {
    MgmtFrame::from_slice(f).unwrap()
}

fn eth(ap: [u8; 6], body: &[u8]) -> EapolFrame {
    let mut e = EapolFrame::new();
    e.extend_from_slice(&STA).unwrap();
    e.extend_from_slice(&ap).unwrap();
    e.extend_from_slice(&[0x88, 0x8E]).unwrap();
    e.extend_from_slice(body).unwrap();
    e
}

fn gtk() -> Gtk {
    let mut k = heapless::Vec::new();
    k.extend_from_slice(&[0x33; 16]).unwrap();
    Gtk {
        index: 1,
        key: k,
        rsc: 0,
    }
}

impl Air {
    fn probe_response(&self, ap: [u8; 6]) -> MgmtFrame {
        let mut f = hdr(0x50, STA, ap);
        f.extend([0; 8]);
        f.extend(100u16.to_le_bytes());
        f.extend(0x0011u16.to_le_bytes());
        f.extend([0, 4]);
        f.extend(SSID);
        f.extend([1, 4, 0x82, 0x84, 0x8B, 0x96, 3, 1, ap_channel(ap)]);
        f.extend(rsne());
        f.extend(ft::mde(MDID, 1));
        f.extend([70, 5, 0x02, 0, 0, 0, 0]);
        f.extend([127, 3, 0, 0, 0x08]);
        mgmt(&f)
    }

    fn answer(&mut self, f: &[u8]) {
        let ap: [u8; 6] = f[16..22].try_into().unwrap();
        let pmk = pmk_from_passphrase(PASS, SSID);
        match f[0] {
            0x40 => {
                for a in [AP1, AP2] {
                    if ap_channel(a) == self.channel {
                        let r = self.probe_response(a);
                        self.rx.push_back(r);
                    }
                }
            }
            // Open System authentication (initial association).
            0xB0 if f[24] == 0 => {
                let mut r = hdr(0xB0, STA, ap);
                r.extend([0, 0, 2, 0, 0, 0]);
                self.rx.push_back(mgmt(&r));
            }
            // FT authentication at the target.
            0xB0 if f[24] == 2 => {
                let ies = &f[30..];
                let req_rsne = RsnInfo::parse(find(ies, 48).unwrap()).unwrap();
                let req_fte = ft::parse_fte(find(ies, ft::FTE_ID).unwrap()).unwrap();
                let r0 = ft::R0::derive(&pmk, SSID, MDID, R0KH, STA).unwrap();
                assert_eq!(req_rsne.pmkids[0], r0.r0_name, "PMKR0Name");
                let anonce = [0x77; 32];
                let (r1, r1n) = ft::pmk_r1(&r0.pmk_r0, &r0.r0_name, ap, STA);
                let (p, _) = ft::ptk(&r1, &r1n, &req_fte.snonce, &anonce, STA, ap);
                self.ft_ptk = Some((p, anonce, r1n));
                let mut r = hdr(0xB0, STA, ap);
                r.extend([2, 0, 2, 0, 0, 0]);
                r.extend(rsn::with_pmkid(&rsne(), &r0.r0_name));
                r.extend(ft::mde(MDID, 1));
                let mut fte = [0u8; 160];
                let n = ft::build_fte(
                    0,
                    &[0; 16],
                    &anonce,
                    &req_fte.snonce,
                    Some(ap),
                    R0KH,
                    &mut fte,
                )
                .unwrap();
                r.extend(&fte[..n]);
                self.rx.push_back(mgmt(&r));
            }
            // Initial association: MDE + FTE (R0KH-ID, R1KH-ID), then message 1.
            0x00 => {
                let mut r = hdr(0x10, STA, ap);
                r.extend([0x11, 0, 0, 0, 0x01, 0xC0]);
                r.extend(ft::mde(MDID, 1));
                let mut fte = [0u8; 160];
                let n = ft::build_fte(0, &[0; 16], &[0; 32], &[0; 32], Some(ap), R0KH, &mut fte)
                    .unwrap();
                r.extend(&fte[..n]);
                self.rx.push_back(mgmt(&r));
                let mut a = Authenticator::new(pmk, ap, STA, &rsne(), gtk(), [0x44; 32])
                    .with_ft(SSID, MDID, R0KH, ap);
                let mut m1 = Frame::new();
                a.start(&mut m1).unwrap();
                self.eapol.push_back(eth(ap, &m1));
                self.auth = Some(a);
            }
            // Reassociation at the target: check the MIC, answer with keys.
            0x20 => {
                let (p, anonce, r1n) = self.ft_ptk.clone().unwrap();
                assert_eq!(&f[28..34], &AP1, "current AP");
                let ies = &f[34..];
                let rs = find(ies, 48).unwrap();
                let md = find(ies, ft::MDE_ID).unwrap();
                let fe = find(ies, ft::FTE_ID).unwrap();
                assert_eq!(
                    ft::parse_fte(fe).unwrap().mic,
                    ft::mic(&p.kck, STA, ap, 5, rs, md, fe).unwrap()
                );
                assert!(
                    find(ies, 70).is_some() && find(ies, 127).is_some(),
                    "11k/v capabilities"
                );
                let snonce = ft::parse_fte(fe).unwrap().snonce;
                let mut sub = vec![1u8, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0];
                let mut w = [0u8; 24];
                aes_wrap(&p.kek, &[0x55; 16], &mut w).unwrap();
                sub.extend(w);
                let mut fte = [0u8; 200];
                let n =
                    ft::build_fte(3, &[0; 16], &anonce, &snonce, Some(ap), R0KH, &mut fte).unwrap();
                let mut fte = fte[..n].to_vec();
                fte.push(ft::SUB_GTK);
                fte.push(u8::try_from(sub.len()).unwrap());
                fte.extend(&sub);
                fte[1] = u8::try_from(fte.len() - 2).unwrap();
                let rs2 = rsn::with_pmkid(&rsne(), &r1n);
                let m = ft::mic(&p.kck, STA, ap, 6, &rs2, &ft::mde(MDID, 1), &fte).unwrap();
                fte[4..20].copy_from_slice(&m);
                let mut r = hdr(0x30, STA, ap);
                r.extend([0x11, 0, 0, 0, 0x02, 0xC0]);
                r.extend(rs2);
                r.extend(ft::mde(MDID, 1));
                r.extend(fte);
                self.rx.push_back(mgmt(&r));
            }
            _ => {}
        }
    }
}

impl Radio for Air {
    type Error = ();
    fn mac(&self) -> [u8; 6] {
        STA
    }
    async fn set_channel(&mut self, ch: u8) -> Result<(), ()> {
        self.channel = ch;
        Ok(())
    }
    async fn scan_mode(&mut self, _on: bool) -> Result<(), ()> {
        Ok(())
    }
    async fn tx_mgmt(&mut self, f: &[u8]) -> Result<(), ()> {
        self.sent.push(f.to_vec());
        self.sent_on.push(self.channel);
        self.answer(f);
        Ok(())
    }
    async fn tx_mgmt_protected(&mut self, f: &[u8]) -> Result<(), ()> {
        self.sent.push(f.to_vec());
        self.sent_on.push(self.channel);
        Ok(())
    }
    async fn rx_mgmt(&mut self) -> Result<(MgmtFrame, i8), ()> {
        match self.rx.pop_front() {
            Some(f) => Ok((f, -50)),
            None => core::future::pending().await,
        }
    }
    async fn tx_eapol(&mut self, e: &[u8], _protect: bool) -> Result<(), ()> {
        let mut out = Frame::new();
        if let Ok(AuthEvent::Send) = self.auth.as_mut().unwrap().on_eapol(&e[14..], &mut out) {
            let ap: [u8; 6] = e[..6].try_into().unwrap();
            self.eapol.push_back(eth(ap, &out));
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
        self.rx_mgmt().await.map(|(f, s)| Received::Mgmt(f, s))
    }
    async fn set_key(&mut self, k: &Key) -> Result<(), ()> {
        self.keys.push(*k);
        Ok(())
    }
    async fn port_open(&mut self) -> Result<(), ()> {
        self.port = true;
        Ok(())
    }
    async fn join(&mut self, bss: &Bss) -> Result<(), ()> {
        self.channel = bss.channel;
        self.joined = Some(bss.bssid);
        Ok(())
    }
    async fn associated(&mut self, _bss: &Bss, _aid: u16) -> Result<(), ()> {
        Ok(())
    }
    async fn leave(&mut self) -> Result<(), ()> {
        self.left += 1;
        self.port = false;
        Ok(())
    }
}

fn scan(air: &mut Air) -> (Bss, Bss) {
    let mut t = ScanTable::new();
    block_on(sme::scan(air, &[1, 6], SSID, &mut t)).unwrap();
    let a = t.iter().find(|b| b.bssid == AP1).cloned().unwrap();
    let b = t.iter().find(|b| b.bssid == AP2).cloned().unwrap();
    (a, b)
}

#[test]
fn ft_initial_association_then_transition() {
    let mut air = Air::default();
    let (ap1, ap2) = scan(&mut air);
    assert_eq!(ap1.ft_mdid(), Some(MDID));
    assert!(ap1.rm_neighbor);
    assert!(ap1.bss_transition);
    let pmk = pmk_from_passphrase(PASS, SSID);
    let mut rsn = block_on(sme::connect(&mut air, &ap1, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    assert_eq!(rsn.ft_mdid(), Some(MDID));
    // Association request: FT RSNE, MDE, RM / extended capabilities.
    let req = air.sent.iter().find(|f| f[0] == 0x00).unwrap();
    assert!(find(&req[28..], ft::MDE_ID).is_some());
    assert_eq!(air.keys.len(), 2);
    assert!(air.port);

    air.keys.clear();
    let aid = block_on(sme::ft_roam(&mut air, &ap1, &ap2, &mut rsn, [0x22; 32])).unwrap();
    assert_eq!(aid, 2);
    assert_eq!(air.joined, Some(AP2));
    let tk = air.ft_ptk.as_ref().unwrap().0.tk;
    assert_eq!(
        air.keys,
        [
            Key::Pairwise(tk),
            Key::Group {
                index: 1,
                key: [0x55; 16],
                rsc: 0
            }
        ]
    );
    assert!(air.port);
    // No 4-way handshake and no deauthentication of the old AP.
    assert!(!air.sent.iter().any(|f| f[0] == 0xC0));
}

#[test]
fn btm_request_steers_and_neighbor_report_is_kept() {
    let mut air = Air::default();
    let (ap1, _) = scan(&mut air);
    let pmk = pmk_from_passphrase(PASS, SSID);
    let mut rsn = block_on(sme::connect(&mut air, &ap1, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    block_on(sme::request_neighbors(&mut air, &ap1, Some(&rsn), 1)).unwrap();
    assert!(air.sent.iter().any(|f| f[0] == 0xD0 && f[24..26] == [5, 4]));
    let nr = |b: [u8; 6], ch: u8, pref: u8| {
        let mut e = vec![52, 16];
        e.extend(b);
        e.extend([0, 0, 0, 0, 81, ch, 7, 3, 1, pref]);
        e
    };
    let mut resp = hdr(0xD0, STA, AP1);
    resp.extend([5, 5, 1]);
    resp.extend(nr(AP2, 6, 0));
    air.rx.push_back(mgmt(&resp));
    let mut btm = hdr(0xD0, STA, AP1);
    btm.extend([10, 7, 9, 0x05, 0, 0, 0]);
    btm.extend(nr(AP2, 6, 255));
    air.rx.push_back(mgmt(&btm));
    let mut link = sme::LinkState::new(-60);
    let r = block_on(sme::supervise(&mut air, &ap1, &mut link, Some(&mut rsn)));
    let LinkLoss::Steered(c) = r else {
        panic!("{r:?}")
    };
    assert_eq!((c[0].bssid, c[0].channel), (AP2, 6));
    assert_eq!(link.neighbors[0].bssid, AP2);
    // BTM response: accept (status 0) with the target.
    let resp = air
        .sent
        .iter()
        .find(|f| f[0] == 0xD0 && f[24..26] == [10, 8])
        .unwrap();
    assert_eq!((resp[26], resp[27]), (9, 0));
    assert_eq!(&resp[29..35], &AP2);
}

/// RSSI roaming as the board does it: a scan away from the associated AP
/// (told that we sleep first, on its channel), then either back (awake
/// again) or FT to the better AP found.
#[test]
fn roaming_scan_away_and_back_then_ft() {
    let mut air = Air::default();
    let (ap1, _) = scan(&mut air);
    let pmk = pmk_from_passphrase(PASS, SSID);
    let mut rsn = block_on(sme::connect(&mut air, &ap1, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    assert_eq!(air.channel, 1);
    let mut link = sme::LinkState::new(-75);
    let from = air.sent.len();
    let mut t = ScanTable::new();
    block_on(sme::scan_away(&mut air, &ap1, &[6, 11], SSID, &mut t)).unwrap();
    let null = |pm: u8| [0x48, 0x01 | pm];
    // Null with PM to the AP on its channel before the first probe
    assert_eq!(air.sent[from][..2], null(0x10));
    assert_eq!(&air.sent[from][4..10], &AP1);
    assert_eq!(&air.sent[from][10..16], &STA);
    assert_eq!(air.sent_on[from], 1);
    assert!(air.sent[from + 1..].iter().all(|f| f[0] == 0x40), "probes");
    assert_eq!(air.channel, 11, "left on the last channel");
    let ap2 = t.iter().find(|b| b.bssid == AP2).cloned().unwrap();

    // No roam: back on channel 1, awake.
    let before = link.last_beacon;
    block_on(sme::return_to(&mut air, &ap1, &mut link)).unwrap();
    assert_eq!(air.channel, 1);
    assert_eq!(air.sent.last().unwrap()[..2], null(0));
    assert_eq!(*air.sent_on.last().unwrap(), 1);
    assert!(link.last_beacon >= before);

    // Roam: FT straight from the scan channel to the target's.
    air.keys.clear();
    block_on(sme::scan_away(&mut air, &ap1, &[6], SSID, &mut t)).unwrap();
    let left = air.left;
    block_on(sme::ft_roam(&mut air, &ap1, &ap2, &mut rsn, [0x33; 32])).unwrap();
    assert_eq!(
        (air.left, air.joined, air.channel),
        (left + 1, Some(AP2), 6)
    );
    assert_eq!(air.keys.len(), 2);
    assert!(air.port);
}

/// F3: a roaming scan leaves the AP for at most `ROAM_SCAN_PORTION`
/// channels at a time, comes back to its channel awake in between (the
/// link is served there) and ends on it; the other AP is found.
#[test]
fn roam_scan_returns_home_between_portions() {
    use longfred_80211::policy::ROAM_SCAN_PORTION;
    let mut air = Air::default();
    let (ap1, _) = scan(&mut air);
    let pmk = pmk_from_passphrase(PASS, SSID);
    let mut rsn = block_on(sme::connect(&mut air, &ap1, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    let mut link = sme::LinkState::new(-75);
    let from = air.sent.len();
    let mut t = ScanTable::new();
    let chans = [2, 3, 4, 5, 6, 7, 8];
    block_on(sme::roam_scan(
        &mut air,
        &ap1,
        &mut link,
        Some(&mut rsn),
        &chans,
        SSID,
        &mut t,
    ))
    .unwrap();
    assert_eq!(air.channel, 1, "back on the AP's channel");
    assert_eq!(air.left, 0, "still associated");
    assert!(t.iter().any(|b| b.bssid == AP2), "AP 2 on channel 6");
    // Frames: Null (PM) on 1, probes, Null (awake) on 1, ... per portion.
    let sent = &air.sent[from..];
    let on = &air.sent_on[from..];
    let mut away = 0;
    let mut portions = 0;
    for (f, &ch) in sent.iter().zip(on) {
        match (f[0], f[1] & 0x10 != 0) {
            (0x48, true) => {
                assert_eq!(ch, 1);
                portions += 1;
                away = 0;
            }
            (0x48, false) => assert_eq!(ch, 1, "awake again at home"),
            (0x40, _) => {
                away += 1;
                assert!(away <= ROAM_SCAN_PORTION, "at most a portion away");
                assert!(chans.contains(&ch));
            }
            _ => {}
        }
    }
    assert_eq!(portions, chans.len().div_ceil(ROAM_SCAN_PORTION));
    assert_eq!(sent.last().unwrap()[..2], [0x48, 0x01], "ends awake");
}

/// F7: a BTM request with "disassociation imminent" and no candidates is
/// rejected (no target) and reported as steering with the association
/// kept, so the caller scans as for a roam instead of dropping the link.
#[test]
fn btm_imminent_without_candidates_keeps_the_link() {
    let mut air = Air::default();
    let (ap1, _) = scan(&mut air);
    let pmk = pmk_from_passphrase(PASS, SSID);
    let mut rsn = block_on(sme::connect(&mut air, &ap1, Some(pmk), [0x11; 32]))
        .unwrap()
        .unwrap();
    let left = air.left;
    let mut btm = hdr(0xD0, STA, AP1);
    // Token 3, mode: disassociation imminent only (no candidate list).
    btm.extend([10, 7, 3, 0x04, 0, 0, 0]);
    air.rx.push_back(mgmt(&btm));
    let mut link = sme::LinkState::new(-60);
    let r = block_on(sme::supervise_until(
        &mut air,
        &ap1,
        &mut link,
        Some(&mut rsn),
        core::future::pending::<()>(),
    ));
    assert_eq!(r, Some(LinkLoss::Steered(heapless::Vec::new())));
    assert_eq!(air.left, left, "association kept for the roaming scan");
    let resp = air
        .sent
        .iter()
        .find(|f| f[0] == 0xD0 && f[24..26] == [10, 8])
        .unwrap();
    assert_eq!((resp[26], resp[27]), (3, 7), "rejected: no candidate");
}
