//! The station runtime against a simulated dongle: commands go out through
//! `Shared::next_cmd`, firmware messages come back as USB transfers, EAPOL
//! runs over the data path against the `longfred-wpa` authenticator.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use core::cell::RefCell;
use core::task::{Context, Waker};

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_net_driver::{Driver, LinkState, TxToken};
use embassy_time::Duration;
use longfred_aic8800::data::RxInfo;
use longfred_aic8800::data::TX_HEADER;
use longfred_aic8800::msg_ids as m;
use longfred_aic8800::net::NetBridge;
use longfred_aic8800::runtime::{RequestError, Shared};
use longfred_aic8800::rx_path::RxSink;
use longfred_aic8800::station::{Station, StationError};
use longfred_aic8800::wpa_sta::ETHERTYPE_EAPOL;
use longfred_wpa::Authenticator;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{Akm, CAP_MFPC, CAP_MFPR, Gtk, Igtk, RSNE_WPA2_PSK_CCMP, build_rsne};
use longfred_wpa::sae::{self, Sae};

type Bridge = NetBridge<4, 4>;

const ME: [u8; 6] = [0x88, 0, 0xDD, 1, 2, 3];
const AP_WPA: [u8; 6] = [0x02, 0, 0, 0, 0, 0xAA];
const AP_OPEN: [u8; 6] = [0x02, 0, 0, 0, 0, 0xBB];
/// Second AP of the WPA network (roaming).
const AP_WPA2: [u8; 6] = [0x02, 0, 0, 0, 0, 0xCC];
const AP_TWIN: [u8; 6] = [0x02, 0, 0, 0, 0, 0xDD];
const SSID_WPA: &str = "layout";
const SSID_OPEN: &str = "open-net";
const PASS: &str = "layout-pass";

fn e2a(id: u16, params: &[u8]) -> Vec<u8> {
    let body_len = 12 + params.len();
    let mut p = vec![0u8; 4 + body_len.div_ceil(4) * 4];
    p[0..2].copy_from_slice(&(body_len as u16).to_le_bytes());
    p[2] = 0x11;
    p[4..6].copy_from_slice(&id.to_le_bytes());
    p[10..12].copy_from_slice(&(params.len() as u16).to_le_bytes());
    p[16..16 + params.len()].copy_from_slice(params);
    p
}

/// `SCANU_RESULT_IND` with a beacon.
fn scan_result(bssid: [u8; 6], ssid: &str, freq: u16, rssi: i8, rsne: Option<&[u8]>) -> Vec<u8> {
    let mut ies = vec![0, ssid.len() as u8];
    ies.extend_from_slice(ssid.as_bytes());
    if let Some(r) = rsne {
        ies.extend_from_slice(r);
    }
    let mut frame = vec![0u8; 36];
    frame[0] = 0x80;
    frame[16..22].copy_from_slice(&bssid);
    frame.extend(ies);
    let mut p = vec![0u8; 12];
    p[0..2].copy_from_slice(&(frame.len() as u16).to_le_bytes());
    p[4..6].copy_from_slice(&freq.to_le_bytes());
    p[9] = rssi.cast_unsigned();
    p.extend(frame);
    p
}

fn connect_ind(bssid: [u8; 6], ap_idx: u8, freq: u16) -> Vec<u8> {
    let mut c = vec![0u8; 852];
    c[2..8].copy_from_slice(&bssid);
    c[10] = ap_idx;
    c[824..826].copy_from_slice(&freq.to_le_bytes());
    c
}

#[derive(Default)]
struct Log {
    /// Command IDs in order.
    cmds: Vec<u16>,
    key_adds: Vec<Vec<u8>>,
    port: Vec<Vec<u8>>,
    connect: Vec<Vec<u8>>,
    /// IP frames that reached the air: (`sta_idx`, tid, payload).
    ip: Vec<(u8, u8, Vec<u8>)>,
    tk: Option<[u8; 16]>,
    /// TK agreed with the second AP.
    tk2: Option<[u8; 16]>,
    /// `SCANU_START_REQ` parameters.
    scans: Vec<Vec<u8>>,
    rssi_cfg: Vec<Vec<u8>>,
}

struct Sim {
    ap: Authenticator,
    ap2: Authenticator,
    /// Second AP in scan results, and the first AP's RSSI there.
    ap2_visible: bool,
    ap1_rssi: i8,
    log: Log,
    /// Refuse the association (`SM_CONNECT_IND` status 1).
    refuse: bool,
    /// More open networks in the scan transfer.
    extra_aps: u8,
    /// RSN element of the WPA AP (beacon and message 3).
    ap_rsne: Vec<u8>,
    /// WPA3 AP (SAE by external authentication), with H2E.
    sae_h2e: Option<bool>,
    sae_ap: Option<Sae>,
    sae_pmk: Option<[u8; 32]>,
    /// `SM_EXTERNAL_AUTH_REQUIRED_RSP` statuses.
    ext_rsp: Vec<u16>,
    sae_frames: usize,
    /// An open AP with the WPA network's SSID, stronger (W1).
    open_twin: bool,
    /// Refuse the association with this AP only (status 17, AP full).
    refuse_bssid: Option<[u8; 6]>,
    /// AP 2 is WPA2-PSK only (next to a WPA3 AP 1).
    ap2_wpa2_only: bool,
}

impl Sim {
    fn new() -> Self {
        Self::with_rsne(&RSNE_WPA2_PSK_CCMP, None)
    }

    /// WPA3-transition style AP: PSK-SHA256, PMF capable, IGTK in message 3.
    fn pmf() -> Self {
        let igtk = Igtk {
            key_id: 4,
            ipn: [0; 6],
            key: [0x6B; 16],
        };
        Self::with_rsne(&build_rsne(Akm::PskSha256, CAP_MFPC), Some(igtk))
    }

    fn with_rsne(rsne: &[u8], igtk: Option<Igtk>) -> Self {
        let pmk = pmk_from_passphrase(PASS.as_bytes(), SSID_WPA.as_bytes());
        let mut gtk = heapless::Vec::new();
        gtk.extend_from_slice(&[0x5A; 16]).unwrap();
        let g = Gtk {
            index: 1,
            key: gtk,
            rsc: 0,
        };
        let mut ap = Authenticator::new(pmk, AP_WPA, ME, rsne, g.clone(), [0x11; 32]);
        if let Some(i) = igtk {
            ap = ap.with_igtk(i);
        }
        Self {
            ap,
            ap2: Authenticator::new(pmk, AP_WPA2, ME, rsne, g, [0x44; 32]),
            ap2_visible: false,
            ap1_rssi: -50,
            log: Log::default(),
            refuse: false,
            extra_aps: 0,
            ap_rsne: rsne.to_vec(),
            sae_h2e: None,
            sae_ap: None,
            sae_pmk: None,
            ext_rsp: Vec::new(),
            sae_frames: 0,
            open_twin: false,
            refuse_bssid: None,
            ap2_wpa2_only: false,
        }
    }

    /// WPA3-SAE AP (PMF required); the beacon carries an RSNXE with H2E.
    fn wpa3(h2e: bool) -> Self {
        let mut s = Self::with_rsne(&build_rsne(Akm::Sae, CAP_MFPC | CAP_MFPR), None);
        s.sae_h2e = Some(h2e);
        s
    }

    fn beacon_ies(&self) -> Vec<u8> {
        let mut v = self.ap_rsne.clone();
        if self.sae_h2e == Some(true) {
            v.extend(sae::RSNXE_H2E);
        }
        v
    }

    /// The AP side of SAE: commit answers commit, confirm a valid confirm.
    fn sae_auth(&mut self, f: &[u8]) -> Option<Vec<u8>> {
        let h2e = self.sae_h2e?;
        self.sae_frames += 1;
        let seq = u16::from_le_bytes([f[26], f[27]]);
        let status = u16::from_le_bytes([f[28], f[29]]);
        let reply = |seq: u16, status: u16, body: &[u8]| {
            let mut r = vec![0xB0, 0, 0, 0];
            r.extend(ME);
            r.extend(AP_WPA);
            r.extend(AP_WPA);
            r.extend([0, 0, 3, 0]);
            r.extend(seq.to_le_bytes());
            r.extend(status.to_le_bytes());
            r.extend(body);
            r
        };
        if seq == 1 {
            assert_eq!(status, if h2e { 126 } else { 0 });
            let pwe = if h2e {
                sae::pwe_from_pt(
                    &sae::pt(SSID_WPA.as_bytes(), PASS.as_bytes(), None),
                    &AP_WPA,
                    &ME,
                )
            } else {
                sae::pwe_hunting_and_pecking(PASS.as_bytes(), &AP_WPA, &ME).unwrap()
            };
            let mut n = 1u8;
            let mut ex = Sae::new(&pwe, h2e, || {
                n = n.wrapping_mul(7).wrapping_add(3);
                [n; 32]
            })
            .unwrap();
            ex.process_commit(&f[30..]).unwrap();
            let mut c: heapless::Vec<u8, 128> = heapless::Vec::new();
            ex.write_commit(None, &mut c).unwrap();
            self.sae_ap = Some(ex);
            return Some(reply(1, status, &c));
        }
        let ex = self.sae_ap.as_mut()?;
        ex.check_confirm(&f[30..]).ok()?;
        self.sae_pmk = ex.pmk().map(|(p, _)| p);
        Some(reply(2, 0, &ex.write_confirm().unwrap()))
    }
}

fn eth_from(ap: [u8; 6], eapol: &[u8]) -> Vec<u8> {
    [&ME[..], &ap[..], &ETHERTYPE_EAPOL[..], eapol].concat()
}

/// The firmware's answer to one command: message transfer, then (for a
/// WPA2 association) EAPOL message 1 from the AP.
fn answer(sim: &RefCell<Sim>, frame: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    let id = u16::from_le_bytes([frame[8], frame[9]]);
    let plen = usize::from(u16::from_le_bytes([frame[14], frame[15]]));
    let params = &frame[16..16 + plen];
    let mut s = sim.borrow_mut();
    s.log.cmds.push(id);
    let out = match id {
        m::SCANU_START_REQ => {
            // Results only from the channels asked for.
            let n = usize::from(params[367]);
            let asked: Vec<u16> = (0..n)
                .map(|i| u16::from_le_bytes([params[i * 6], params[i * 6 + 1]]))
                .collect();
            let mut found = vec![
                (AP_OPEN, SSID_OPEN.to_string(), 2412, -60, None),
                (
                    AP_WPA,
                    SSID_WPA.to_string(),
                    2437,
                    s.ap1_rssi,
                    Some(s.beacon_ies()),
                ),
            ];
            s.log.scans.push(params.to_vec());
            if s.open_twin {
                found.push((AP_TWIN, SSID_WPA.to_string(), 2412, -30, None));
            }
            if s.ap2_visible {
                let rsne = if s.ap2_wpa2_only {
                    RSNE_WPA2_PSK_CCMP.to_vec()
                } else {
                    s.ap_rsne.clone()
                };
                found.push((AP_WPA2, SSID_WPA.to_string(), 2462, -55, Some(rsne)));
            }
            for i in 0..s.extra_aps {
                found.push(([2, 0, 0, 0, 1, i], format!("ap{i}"), 2462, -80, None));
            }
            let mut t = [
                e2a(m::SCANU_START_CFM_ADDTIONAL, &[0; 4]),
                // Firmware chatter the station does not want.
                e2a(m::ME_TX_CREDITS_UPDATE_IND, &[0, 1]),
            ]
            .concat();
            for (bssid, ssid, freq, rssi, rsne) in found {
                if asked.contains(&freq) {
                    t.extend(e2a(
                        m::SCANU_RESULT_IND,
                        &scan_result(bssid, &ssid, freq, rssi, rsne.as_deref()),
                    ));
                }
            }
            t.extend(e2a(m::SCANU_START_CFM, &[0; 4]));
            t
        }
        m::SM_CONNECT_REQ => {
            s.log.connect.push(params.to_vec());
            let bssid: [u8; 6] = params[34..40].try_into().unwrap();
            let freq = u16::from_le_bytes([params[40], params[41]]);
            let ap_idx = if bssid == AP_WPA2 { 2 } else { 1 };
            if s.sae_h2e.is_some() && !(bssid == AP_WPA2 && s.ap2_wpa2_only) {
                // WPA3: the firmware asks the host for SAE first.
                let mut e = vec![0u8; 44];
                e[34..40].copy_from_slice(&bssid);
                e[40..44].copy_from_slice(&0x000F_AC08u32.to_be_bytes());
                return (
                    [
                        e2a(m::SM_CONNECT_CFM, &[0; 4]),
                        e2a(m::SM_EXTERNAL_AUTH_REQUIRED_IND, &e),
                    ]
                    .concat(),
                    None,
                );
            }
            let mut ind = connect_ind(bssid, ap_idx, freq);
            if s.refuse {
                ind[0] = 1;
            }
            if s.refuse_bssid == Some(bssid) {
                ind[0] = 17;
            }
            let refused = ind[0] != 0;
            let t = [
                e2a(m::SM_CONNECT_CFM, &[0; 4]),
                e2a(m::SM_CONNECT_IND, &ind),
            ]
            .concat();
            let m1 = (bssid != AP_OPEN && !refused).then(|| {
                let mut m1 = Frame::new();
                let auth = if bssid == AP_WPA2 {
                    &mut s.ap2
                } else {
                    &mut s.ap
                };
                auth.start(&mut m1).unwrap();
                eth_from(bssid, &m1)
            });
            return (t, m1);
        }
        m::SM_EXTERNAL_AUTH_REQUIRED_RSP => {
            let status = u16::from_le_bytes([params[2], params[3]]);
            s.log_ext(status);
            let mut ind = connect_ind(AP_WPA, 1, 2437);
            let m1 = match (status, s.sae_pmk) {
                (0, Some(pmk)) => {
                    let mut gtk = heapless::Vec::new();
                    gtk.extend_from_slice(&[0x5A; 16]).unwrap();
                    let igtk = Igtk {
                        key_id: 4,
                        ipn: [0; 6],
                        key: [0x6B; 16],
                    };
                    let mut a = Authenticator::new(
                        pmk,
                        AP_WPA,
                        ME,
                        &s.ap_rsne,
                        Gtk {
                            index: 1,
                            key: gtk,
                            rsc: 0,
                        },
                        [0x11; 32],
                    )
                    .with_igtk(igtk);
                    if s.sae_h2e == Some(true) {
                        a = a.with_rsnxe(&sae::RSNXE_H2E, &sae::RSNXE_H2E);
                    }
                    let mut m1 = Frame::new();
                    a.start(&mut m1).unwrap();
                    s.ap = a;
                    Some(eth_from(AP_WPA, &m1))
                }
                _ => {
                    ind[0] = 1;
                    None
                }
            };
            return (
                [
                    e2a(m::SM_EXTERNAL_AUTH_REQUIRED_RSP_CFM, &[0; 4]),
                    e2a(m::SM_CONNECT_IND, &ind),
                ]
                .concat(),
                m1,
            );
        }
        m::MM_CFG_RSSI_REQ => {
            s.log.rssi_cfg.push(params.to_vec());
            e2a(m::MM_CFG_RSSI_CFM, &[0; 4])
        }
        m::MM_KEY_ADD_REQ => {
            s.log.key_adds.push(params.to_vec());
            e2a(m::MM_KEY_ADD_CFM, &[0, 4, 0, 0])
        }
        m::ME_SET_CONTROL_PORT_REQ => {
            s.log.port.push(params.to_vec());
            e2a(m::ME_SET_CONTROL_PORT_CFM, &[0; 4])
        }
        m::SM_DISCONNECT_REQ => [
            e2a(m::SM_DISCONNECT_CFM, &[0; 4]),
            e2a(m::SM_DISCONNECT_IND, &[3, 0, 0, 0, 0, 0]),
        ]
        .concat(),
        m::ME_SET_PS_MODE_REQ => e2a(m::ME_SET_PS_MODE_CFM, &[0; 4]),
        _ => Vec::new(),
    };
    (out, None)
}

async fn on_cmd(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>, frame: &[u8]) {
    let (out, eapol) = answer(sim, frame);
    sh.on_msg_transfer(&out).await;
    if let Some(e) = eapol {
        sh.data_sink(net).eapol(&e);
    }
}

async fn on_data(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>, pkt: &[u8]) {
    let d = &pkt[4..TX_HEADER];
    let len = usize::from(u16::from_le_bytes([d[0], d[1]]));
    let status = u32::from_le_bytes(d[4..8].try_into().unwrap());
    let payload = &pkt[TX_HEADER..TX_HEADER + len];
    if u16::from_le_bytes([d[26], d[27]]) & (1 << 3) != 0 {
        // Management frame (unknown-station queue): SAE to the AP.
        assert_eq!((d[24], d[25]), (0, 0xFF), "station VIF, unknown station");
        let r = sim.borrow_mut().sae_auth(payload);
        if let Some(f) = r {
            let info = RxInfo {
                len: f.len(),
                decr_status: 0,
                rssi: -50,
                prim20_freq: 2437,
                is_amsdu: false,
                is_80211_mpdu: true,
                need_reord: false,
                upload: true,
                monitor: false,
                vif_idx: 0,
                sta_idx: 0xFF,
                dst_idx: 0xFF,
            };
            sh.data_sink(net).management(&info, &f);
        }
        return;
    }
    if d[20..22] != ETHERTYPE_EAPOL {
        sim.borrow_mut()
            .log
            .ip
            .push((d[25], d[23], payload.to_vec()));
        return;
    }
    let second = d[8..14] == AP_WPA2;
    assert!(second || d[8..14] == AP_WPA, "EAPOL to an AP");
    assert_eq!(
        d[25],
        if second { 2 } else { 1 },
        "for the AP's station index"
    );
    let mut out = Frame::new();
    let r = if second {
        sim.borrow_mut().ap2.on_eapol(payload, &mut out)
    } else {
        sim.borrow_mut().ap.on_eapol(payload, &mut out)
    };
    let from = if second { AP_WPA2 } else { AP_WPA };
    let mut sink = sh.data_sink(net);
    if status & (1 << 31) != 0 {
        sink.tx_cfm(status & 0xFF);
    }
    match r {
        Ok(AuthEvent::Send) => sink.eapol(&eth_from(from, &out)),
        Ok(AuthEvent::Completed { tk }) if second => sim.borrow_mut().log.tk2 = Some(tk),
        Ok(AuthEvent::Completed { tk }) => sim.borrow_mut().log.tk = Some(tk),
        // MIC failure (wrong password): the AP deauthenticates.
        Err(_) => {
            sh.on_msg_transfer(&e2a(m::SM_DISCONNECT_IND, &[15, 0, 0, 0, 0, 0]))
                .await;
        }
    }
}

/// Serves commands and data until the script finishes.
async fn dongle(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>) {
    let mut buf = vec![0u8; 1600];
    loop {
        let r = select(sh.next_cmd(), sh.next_data_tx(net, &mut buf)).await;
        match r {
            Either::First(cmd) => on_cmd(sh, net, sim, &cmd).await,
            Either::Second(n) => on_data(sh, net, sim, &buf[..n]).await,
        }
    }
}

fn run<F: Future>(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>, script: F) -> F::Output {
    match block_on(select(script, dongle(sh, net, sim))) {
        Either::First(v) => v,
        Either::Second(()) => unreachable!(),
    }
}

fn link_up(net: &Bridge) -> bool {
    let mut cx = Context::from_waker(Waker::noop());
    net.device().link_state(&mut cx) == LinkState::Up
}

#[test]
fn not_ready_refuses() {
    let sh = Shared::new();
    let net = Bridge::new();
    let mut st = Station::new(&sh, &net);
    assert_eq!(
        block_on(st.scan()).err(),
        Some(StationError::Request(RequestError::NotReady))
    );
}

#[test]
fn scan_sorts_and_keeps_rsne() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let found: Vec<(String, u8, bool)> = run(&sh, &net, &sim, async {
        st.scan()
            .await
            .unwrap()
            .iter()
            .map(|b| (b.ssid.to_string(), b.channel(), b.rsne.is_empty()))
            .collect()
    });
    assert_eq!(
        found,
        vec![
            (SSID_WPA.to_string(), 6, false),
            (SSID_OPEN.to_string(), 1, true)
        ]
    );
    assert_eq!(&st.networks()[0].rsne[..], &RSNE_WPA2_PSK_CCMP);
}

#[test]
fn many_results_in_one_transfer_are_kept() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    sim.borrow_mut().extra_aps = 10;
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let n = run(&sh, &net, &sim, async { st.scan().await.unwrap().len() });
    assert_eq!(n, 12, "indication queue (4) applies backpressure, no loss");
    // A second scan is not cut short by leftovers of the first.
    let n = run(&sh, &net, &sim, async { st.scan().await.unwrap().len() });
    assert_eq!(n, 12);
}

#[test]
fn wpa2_connect_installs_keys_then_ip_flows() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, async {
        st.connect(SSID_WPA, PASS, [0x22; 32]).await.unwrap();
        assert!(link_up(&net));
        // An IP frame from the stack goes out to AP station 1, TID 0.
        let mut cx = Context::from_waker(Waker::noop());
        let mut dev = net.device();
        let tok = dev.transmit(&mut cx).unwrap();
        tok.consume(60, |b| {
            b[..6].copy_from_slice(&AP_WPA);
            b[6..12].copy_from_slice(&ME);
            b[12..14].copy_from_slice(&[0x08, 0x00]);
            b[14..].fill(0x45);
        });
        while sim.borrow().log.ip.is_empty() {
            embassy_futures::yield_now().await;
        }
    });
    let s = sim.borrow();
    // Scan first (the SSID was not known), then connect, keys, port.
    assert_eq!(
        s.log.cmds,
        vec![
            m::SCANU_START_REQ,
            m::SM_CONNECT_REQ,
            m::MM_KEY_ADD_REQ,
            m::MM_KEY_ADD_REQ,
            m::ME_SET_CONTROL_PORT_REQ,
            m::MM_CFG_RSSI_REQ
        ]
    );
    let c = &s.log.connect[0];
    assert_eq!(&c[34..40], &AP_WPA, "strongest AP of the SSID");
    assert_eq!(&c[48..52], &9u32.to_le_bytes(), "host control port + WPA");
    let tk = s.log.tk.expect("4-way completed at the AP");
    assert_eq!(&s.log.key_adds[0][8..24], &tk, "pairwise = AP's TK");
    assert_eq!(&s.log.key_adds[1][..2], &[1, 0xFF], "GTK index 1");
    assert_eq!(s.log.port[0], vec![1, 1]);
    assert_eq!(s.log.ip.len(), 1);
    assert_eq!((s.log.ip[0].0, s.log.ip[0].1), (1, 0));
    assert_eq!(s.log.ip[0].2.len(), 46);
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
    let pmk = pmk_from_passphrase(PASS.as_bytes(), SSID_WPA.as_bytes());
    assert_eq!(
        st.cached_pmk(SSID_WPA, PASS),
        Some(pmk),
        "incremental PBKDF2 = reference"
    );
    assert_eq!(st.cached_pmk(SSID_WPA, "other"), None);
}

#[test]
fn low_rssi_roams_to_stronger_ap_keeping_the_link() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, async {
        st.connect(SSID_WPA, PASS, [0x22; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
        // The handset walks away from AP 1; AP 2 is now much stronger.
        {
            let mut s = sim.borrow_mut();
            s.ap2_visible = true;
            s.ap1_rssi = -79;
        }
        sh.on_msg_transfer(&e2a(
            m::MM_RSSI_STATUS_IND,
            &[0, 1, (-78i8).cast_unsigned()],
        ))
        .await;
        let dropped = st
            .serve(Some(Duration::from_millis(200)), Some((PASS, [0x33; 32])))
            .await;
        assert!(!dropped);
        assert!(link_up(&net), "IP link kept up across the roam");
    });
    let s = sim.borrow();
    assert_eq!(&s.log.rssi_cfg[0], &[0, (-70i8).cast_unsigned(), 5]);
    // Directed probe for the SSID.
    assert_eq!(
        &s.log.scans[1][252..259],
        &[6, b'l', b'a', b'y', b'o', b'u', b't']
    );
    let re = &s.log.connect[1];
    assert_eq!(&re[34..40], &AP_WPA2);
    let reassoc = 1u32 << 5;
    assert_eq!(
        u32::from_le_bytes(re[48..52].try_into().unwrap()) & reassoc,
        reassoc
    );
    assert!(!s.log.cmds.contains(&m::SM_DISCONNECT_REQ), "no disconnect");
    let tk2 = s.log.tk2.expect("4-way with AP 2");
    assert_eq!(s.log.key_adds[2][1], 2, "pairwise for AP station 2");
    assert_eq!(&s.log.key_adds[2][8..24], &tk2);
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA2));
}

#[test]
fn psk_sha256_with_pmf_installs_igtk() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::pmf()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    assert!(link_up(&net));
    let s = sim.borrow();
    let c = &s.log.connect[0];
    let mfp = 1u32 << 4;
    assert_eq!(&c[48..52], &(9 | mfp).to_le_bytes(), "MFP_IN_USE");
    let own = build_rsne(Akm::PskSha256, CAP_MFPC);
    assert_eq!(
        &c[64..64 + own.len()],
        &own[..],
        "AKM 6 + MFPC in SM_CONNECT"
    );
    let tk = s.log.tk.expect("4-way completed");
    assert_eq!(s.log.key_adds.len(), 3);
    assert_eq!(&s.log.key_adds[0][8..24], &tk);
    let igtk = &s.log.key_adds[2];
    assert_eq!(&igtk[..2], &[4, 0xFF], "key ID 4, group");
    assert_eq!(&igtk[8..24], &[0x6B; 16]);
    assert_eq!(igtk[40], 5, "BIP-CMAC-128");
}

#[test]
fn preloaded_pmk_is_used_without_pbkdf2() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    // A stale PMK under the right key: the handshake must fail (MIC).
    st.preload_pmk(SSID_WPA, PASS, [0x33; 32]);
    let r = run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32]));
    assert_eq!(r, Err(StationError::AuthFailed));
    let good = pmk_from_passphrase(PASS.as_bytes(), SSID_WPA.as_bytes());
    st.preload_pmk(SSID_WPA, PASS, good);
    let sim = RefCell::new(Sim::new());
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    assert!(link_up(&net));
}

#[test]
fn wrong_password_fails_and_leaves_link_down() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let r = run(
        &sh,
        &net,
        &sim,
        st.connect(SSID_WPA, "wrong-pass", [0x22; 32]),
    );
    assert_eq!(r, Err(StationError::AuthFailed));
    assert!(!link_up(&net));
    assert!(sim.borrow().log.key_adds.is_empty());
    assert_eq!(sim.borrow().log.cmds.last(), Some(&m::SM_DISCONNECT_REQ));
    assert!(st.link().is_none());
}

#[test]
fn open_network_and_disconnect() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, async {
        st.connect(SSID_OPEN, "", [0; 32]).await.unwrap();
        assert!(link_up(&net));
        st.power_save(false).await.unwrap();
        st.disconnect().await;
    });
    assert!(!link_up(&net));
    assert!(st.link().is_none());
    let s = sim.borrow();
    assert!(s.log.key_adds.is_empty());
    assert_eq!(&s.log.connect[0][48..52], &[0; 4], "no WPA flags");
    assert_eq!(s.log.cmds.last(), Some(&m::SM_DISCONNECT_REQ));
}

#[test]
fn refused_association() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    sim.borrow_mut().refuse = true;
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let r = run(&sh, &net, &sim, st.connect(SSID_OPEN, "", [0; 32]));
    // The AP's status code (R2: another AP may take us).
    assert_eq!(r, Err(StationError::Rejected(1)));
}

#[test]
fn dongle_gone_ends_association() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, async {
        st.connect(SSID_OPEN, "", [0; 32]).await.unwrap();
        let wait = st.wait_for_disconnect();
        let unplug = async {
            embassy_futures::yield_now().await;
            sh.set_ready(None).await;
            core::future::pending::<()>().await;
        };
        assert!(matches!(select(wait, unplug).await, Either::First(())));
    });
    assert!(!link_up(&net));
    assert!(st.link().is_none());
    assert_eq!(
        block_on(st.scan()).err(),
        Some(StationError::Request(RequestError::NotReady))
    );
}

impl Sim {
    fn log_ext(&mut self, status: u16) {
        self.ext_rsp.push(status);
    }
}

#[test]
fn wpa3_sae_by_external_authentication() {
    for h2e in [false, true] {
        let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::wpa3(h2e)));
        block_on(sh.set_ready(Some((0, ME))));
        let mut st = Station::new(&sh, &net);
        st.set_sae_seed([0x5E; 32]);
        run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
        assert!(link_up(&net));
        let s = sim.borrow();
        let c = &s.log.connect[0];
        assert_eq!(c[59], 3, "auth type SAE");
        assert_eq!(&c[48..52], &(9u32 | 1 << 4).to_le_bytes(), "MFP_IN_USE");
        let own = build_rsne(Akm::Sae, CAP_MFPC | CAP_MFPR);
        assert_eq!(&c[64..64 + own.len()], &own[..], "AKM 8, PMF required");
        if h2e {
            assert_eq!(&c[64 + own.len()..64 + own.len() + 3], &sae::RSNXE_H2E);
        }
        assert_eq!(s.ext_rsp, [0], "SAE done before the association");
        assert_eq!(s.sae_frames, 2, "commit and confirm");
        let tk = s.log.tk.expect("4-way with the SAE PMK");
        assert_eq!(&s.log.key_adds[0][8..24], &tk);
        assert_eq!(s.log.key_adds.len(), 3, "TK, GTK, IGTK");
    }
}

#[test]
fn wpa3_only_without_sae_seed_is_unsupported() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::wpa3(false)));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let r = run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32]));
    assert_eq!(r, Err(StationError::Unsupported));
    assert!(sim.borrow().log.connect.is_empty());
}

/// W1: with a passphrase the open twin (same SSID, stronger) is no
/// candidate; the WPA2 AP is joined.
#[test]
fn open_twin_is_never_joined_with_a_passphrase() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    sim.borrow_mut().open_twin = true;
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    let s = sim.borrow();
    assert_eq!(&s.log.connect[0][34..40], &AP_WPA);
    assert!(s.log.tk.is_some(), "WPA2 handshake");
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
}

/// R1: a failed attempt and a lost link make the next connect scan again
/// (the AP may have moved); a fresh scan is reused.
#[test]
fn failed_attempt_and_lost_link_scan_again() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let scans = |sim: &RefCell<Sim>| {
        sim.borrow()
            .log
            .cmds
            .iter()
            .filter(|&&c| c == m::SCANU_START_REQ)
            .count()
    };
    run(&sh, &net, &sim, async {
        // A scan the user ran: the connect right after uses it.
        st.scan().await.unwrap();
        sim.borrow_mut().refuse = true;
        assert_eq!(
            st.connect(SSID_OPEN, "", [0; 32]).await,
            Err(StationError::Rejected(1))
        );
        assert_eq!(scans(&sim), 1, "fresh scan reused");
        sim.borrow_mut().refuse = false;
        st.connect(SSID_OPEN, "", [0; 32]).await.unwrap();
        assert_eq!(scans(&sim), 2, "scanned again after the failure");
        // Link lost (AP gone): the reconnect scans again.
        sh.on_msg_transfer(&e2a(m::SM_DISCONNECT_IND, &[3, 0, 0, 0, 0, 0]))
            .await;
        assert!(st.serve(Some(Duration::from_millis(50)), None).await);
        st.connect(SSID_OPEN, "", [0; 32]).await.unwrap();
        assert_eq!(scans(&sim), 3, "scanned again after the loss");
    });
}

/// S1: the known channels of the network are scanned first (one channel
/// here, directed probe); when they miss it, all channels, and the list
/// becomes what that scan saw.
#[test]
fn known_channels_first_then_all() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    st.set_known_channels(&[6]);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    {
        let s = sim.borrow();
        assert_eq!(s.log.scans.len(), 1, "the known channel was enough");
        let p = &s.log.scans[0];
        assert_eq!((p[367], u16::from_le_bytes([p[0], p[1]])), (1, 2437));
        assert_eq!(&p[252..259], &[6, b'l', b'a', b'y', b'o', b'u', b't']);
    }
    assert_eq!(st.known_channels(), &[6]);
    run(&sh, &net, &sim, st.disconnect());
    // The network moved off channel 11: miss, then a full scan.
    let sim = RefCell::new(Sim::new());
    st.set_known_channels(&[11]);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    let s = sim.borrow();
    assert_eq!(s.log.scans.len(), 2);
    assert_eq!(s.log.scans[1][367], 14, "all channels");
    assert_eq!(st.known_channels(), &[6], "replaced by what was seen");
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
}

/// R2: the strongest AP refuses the association (status 17): the next AP
/// of the network is tried in the same connect.
#[test]
fn refused_by_the_strongest_ap_the_next_one_is_tried() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    {
        let mut s = sim.borrow_mut();
        s.ap2_visible = true;
        s.refuse_bssid = Some(AP_WPA);
    }
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    let s = sim.borrow();
    assert_eq!(s.log.connect.len(), 2);
    assert_eq!(&s.log.connect[0][34..40], &AP_WPA);
    assert_eq!(&s.log.connect[1][34..40], &AP_WPA2);
    assert!(s.log.tk2.is_some(), "4-way with AP 2");
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA2));
}

/// R2 never hides a wrong password: one AP tried, the failure reported.
#[test]
fn wrong_password_is_not_tried_on_other_aps() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    sim.borrow_mut().ap2_visible = true;
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let r = run(
        &sh,
        &net,
        &sim,
        st.connect(SSID_WPA, "wrong-pass", [0x22; 32]),
    );
    assert_eq!(r, Err(StationError::AuthFailed));
    assert_eq!(sim.borrow().log.connect.len(), 1);
}

/// R4: after the AP disconnects us, the rejoin goes to another AP of the
/// network while one is visible; the same AP when it is the only one.
#[test]
fn disconnect_by_the_ap_prefers_another_ap_at_the_rejoin() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    sim.borrow_mut().ap2_visible = true;
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    run(&sh, &net, &sim, async {
        st.connect(SSID_WPA, PASS, [0x22; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
        sh.on_msg_transfer(&e2a(m::SM_DISCONNECT_IND, &[5, 0, 0, 0, 0, 0]))
            .await;
        assert!(st.serve(Some(Duration::from_millis(50)), None).await);
        st.connect(SSID_WPA, PASS, [0x23; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA2), "the other AP");
        // AP 2 sends us away too, and is the only AP left: joined anyway.
        sim.borrow_mut().ap2_visible = false;
        sh.on_msg_transfer(&e2a(m::SM_DISCONNECT_IND, &[5, 0, 0, 0, 0, 0]))
            .await;
        assert!(st.serve(Some(Duration::from_millis(50)), None).await);
        st.connect(SSID_WPA, PASS, [0x24; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
    });
}

/// S7: a 64-digit hex credential is the PSK (no PBKDF2), and joins.
#[test]
fn hex_psk_joins_without_pbkdf2() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    let pmk = pmk_from_passphrase(PASS.as_bytes(), SSID_WPA.as_bytes());
    let hex: String = pmk.iter().map(|b| format!("{b:02x}")).collect();
    run(&sh, &net, &sim, st.connect(SSID_WPA, &hex, [0x22; 32])).unwrap();
    assert!(sim.borrow().log.tk.is_some());
    assert_eq!(st.cached_pmk(SSID_WPA, &hex), Some(pmk));
}

/// W5 (owner's decision): a WPA2-only AP of the SSID stays a candidate
/// after a WPA3 AP of it was joined; the stronger one is taken, each with
/// what it offers (SAE with AP 1, WPA2-PSK with AP 2).
#[test]
fn wpa2_only_ap_joinable_after_a_wpa3_ap_of_the_ssid() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::wpa3(false)));
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    st.set_sae_seed([0x5E; 32]);
    run(&sh, &net, &sim, async {
        st.connect(SSID_WPA, PASS, [0x22; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA));
        st.disconnect().await;
        // Walked over to the WPA2-only AP 2: now the stronger one.
        {
            let mut s = sim.borrow_mut();
            s.ap2_visible = true;
            s.ap2_wpa2_only = true;
            s.ap1_rssi = -80;
            let pmk = pmk_from_passphrase(PASS.as_bytes(), SSID_WPA.as_bytes());
            let mut k = heapless::Vec::new();
            k.extend_from_slice(&[0x5A; 16]).unwrap();
            let g = Gtk {
                index: 1,
                key: k,
                rsc: 0,
            };
            s.ap2 = Authenticator::new(pmk, AP_WPA2, ME, &RSNE_WPA2_PSK_CCMP, g, [0x44; 32]);
        }
        // Both APs of the network seen before (S1 scans these channels).
        st.set_known_channels(&[6, 11]);
        st.connect(SSID_WPA, PASS, [0x23; 32]).await.unwrap();
        assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA2));
    });
    let s = sim.borrow();
    assert_eq!(s.log.connect[0][59], 3, "SAE with AP 1");
    let c = s.log.connect.last().unwrap();
    assert_eq!(&c[34..40], &AP_WPA2);
    assert_eq!(c[59], 0, "WPA2-PSK (Open System) with AP 2");
    assert!(s.log.tk2.is_some(), "4-way with AP 2");
}

/// S1: an AP of the network on a known channel but weak (below the roam
/// threshold): all channels are scanned too, the stronger AP elsewhere is
/// joined and the list is learnt anew. A strong one keeps the fast path
/// (`known_channels_first_then_all`).
#[test]
fn weak_ap_on_a_known_channel_scans_all_channels() {
    let (sh, net, sim) = (Shared::new(), Bridge::new(), RefCell::new(Sim::new()));
    {
        let mut s = sim.borrow_mut();
        s.ap1_rssi = -80;
        s.ap2_visible = true;
    }
    block_on(sh.set_ready(Some((0, ME))));
    let mut st = Station::new(&sh, &net);
    st.set_known_channels(&[6]);
    run(&sh, &net, &sim, st.connect(SSID_WPA, PASS, [0x22; 32])).unwrap();
    let s = sim.borrow();
    assert_eq!(s.log.scans.len(), 2, "known channel, then all");
    assert_eq!(s.log.scans[0][367], 1);
    assert_eq!(s.log.scans[1][367], 14);
    assert_eq!(st.link().map(|b| b.bssid), Some(AP_WPA2), "the stronger AP");
    assert_eq!(st.known_channels(), &[6, 11]);
}
