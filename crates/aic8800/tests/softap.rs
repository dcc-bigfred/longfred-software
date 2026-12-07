//! Soft-AP runtime against a simulated dongle and a simulated phone (the
//! `longfred-wpa` supplicant): beacon + `APM_START`, AP SME over the
//! management TX path, `ME_STA_ADD`, 4-way, keys, port, data addressing.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use core::cell::RefCell;
use core::task::{Context, Waker};

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_net_driver::{Driver, TxToken};
use longfred_aic8800::ap;
use longfred_aic8800::data::{RxInfo, TX_HEADER, TXU_CNTRL_MGMT};
use longfred_aic8800::msg_ids as m;
use longfred_aic8800::net::NetBridge;
use longfred_aic8800::runtime::Shared;
use longfred_aic8800::rx_path::RxSink;
use longfred_aic8800::softap::{ApError, SoftAp};
use longfred_aic8800::wpa_sta::ETHERTYPE_EAPOL;
use longfred_wpa::Supplicant;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::SuppEvent;
use longfred_wpa::rsn::RSNE_WPA2_PSK_CCMP;

type Bridge = NetBridge<4, 4>;

const BSSID: [u8; 6] = [0x88, 0, 0xDD, 1, 2, 3];
const PHONE: [u8; 6] = [0x5A, 0x11, 0x22, 0x33, 0x44, 0x55];
const SSID: &str = "longfred_prog_abc123";
const PSK: &str = "k3x9q2m7";
const STA_IDX: u8 = 3;
const BCMC: u8 = 10;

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

fn rx_info() -> RxInfo {
    RxInfo {
        len: 0,
        decr_status: 0,
        rssi: -40,
        prim20_freq: 2437,
        is_amsdu: false,
        is_80211_mpdu: true,
        need_reord: false,
        upload: true,
        monitor: false,
        vif_idx: 0,
        sta_idx: 0xFF,
        dst_idx: 0xFF,
    }
}

fn mgmt(fc: u8, body: &[u8]) -> Vec<u8> {
    let mut f = vec![fc, 0, 0, 0];
    f.extend_from_slice(&BSSID);
    f.extend_from_slice(&PHONE);
    f.extend_from_slice(&BSSID);
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(body);
    f
}

fn assoc_req(rsne: Option<&[u8]>) -> Vec<u8> {
    let mut b = vec![0x31, 0x04, 10, 0]; // capability, listen interval
    b.extend_from_slice(&[0, SSID.len() as u8]);
    b.extend_from_slice(SSID.as_bytes());
    b.extend_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
    if let Some(r) = rsne {
        b.extend_from_slice(r);
    }
    mgmt(0x00, &b)
}

#[derive(Default)]
struct Log {
    cmds: Vec<u16>,
    beacon: Vec<u8>,
    start: Vec<u8>,
    key_adds: Vec<Vec<u8>>,
    ports: Vec<Vec<u8>>,
    sta_dels: Vec<Vec<u8>>,
    /// Management frames sent: (frame control, `sta_idx`, confirmed, frame).
    mgmt_tx: Vec<(u8, u8, bool, Vec<u8>)>,
    /// Data frames: (`sta_idx`, tid, ethertype).
    data_tx: Vec<(u8, u8, [u8; 2])>,
    tk: Option<[u8; 16]>,
    gtk: Option<Vec<u8>>,
}

struct Phone {
    sup: Supplicant,
    /// Send the association request with this RSN element.
    rsne: Option<Vec<u8>>,
}

struct Sim {
    log: Log,
    phone: Phone,
}

impl Sim {
    fn new(passphrase: &str, rsne: Option<&[u8]>) -> RefCell<Self> {
        let pmk = pmk_from_passphrase(passphrase.as_bytes(), SSID.as_bytes());
        let mut sup = Supplicant::new(pmk, BSSID, PHONE, &RSNE_WPA2_PSK_CCMP, [0x77; 32]);
        sup.expect_ap_rsne(&RSNE_WPA2_PSK_CCMP);
        RefCell::new(Self {
            log: Log::default(),
            phone: Phone {
                sup,
                rsne: rsne.map(<[u8]>::to_vec),
            },
        })
    }
}

fn answer(sim: &RefCell<Sim>, frame: &[u8]) -> Vec<u8> {
    let id = u16::from_le_bytes([frame[8], frame[9]]);
    let plen = usize::from(u16::from_le_bytes([frame[14], frame[15]]));
    let p = &frame[16..16 + plen];
    let mut s = sim.borrow_mut();
    s.log.cmds.push(id);
    match id {
        m::APM_SET_BEACON_IE_REQ => {
            let n = usize::from(u16::from_le_bytes([p[2], p[3]]));
            s.log.beacon = p[4..4 + n].to_vec();
            e2a(m::APM_SET_BEACON_IE_CFM, &[0; 4])
        }
        m::APM_START_REQ => {
            s.log.start = p.to_vec();
            e2a(m::APM_START_CFM, &[0, p[51], 0, BCMC])
        }
        m::MM_KEY_ADD_REQ => {
            s.log.key_adds.push(p.to_vec());
            e2a(m::MM_KEY_ADD_CFM, &[0, 4, 0, 0])
        }
        m::ME_STA_ADD_REQ => e2a(m::ME_STA_ADD_CFM, &[STA_IDX, 0, 0, 0]),
        m::ME_STA_DEL_REQ => {
            s.log.sta_dels.push(p.to_vec());
            e2a(m::ME_STA_DEL_CFM, &[0; 4])
        }
        m::ME_SET_CONTROL_PORT_REQ => {
            s.log.ports.push(p.to_vec());
            e2a(m::ME_SET_CONTROL_PORT_CFM, &[0; 4])
        }
        _ => Vec::new(),
    }
}

/// The phone's reaction to what the AP sent over the air.
enum Air {
    Nothing,
    Mgmt(Vec<u8>),
    Eapol(Vec<u8>),
}

fn on_data(sim: &RefCell<Sim>, pkt: &[u8]) -> (Air, Option<u32>) {
    let d = &pkt[4..TX_HEADER];
    let len = usize::from(u16::from_le_bytes([d[0], d[1]]));
    let status = u32::from_le_bytes(d[4..8].try_into().unwrap());
    let cfm = (status & (1 << 31) != 0).then_some(status & 0xFF);
    let flags = u16::from_le_bytes([d[26], d[27]]);
    let payload = &pkt[TX_HEADER..TX_HEADER + len];
    let mut s = sim.borrow_mut();
    if flags & TXU_CNTRL_MGMT != 0 {
        s.log
            .mgmt_tx
            .push((payload[0], d[25], cfm.is_some(), payload.to_vec()));
        let air = match payload[0] {
            // Authentication response → association request.
            0xB0 if payload[28..30] == [0, 0] => {
                let rsne = s.phone.rsne.clone();
                Air::Mgmt(assoc_req(rsne.as_deref()))
            }
            _ => Air::Nothing,
        };
        return (air, cfm);
    }
    let et = [d[20], d[21]];
    s.log.data_tx.push((d[25], d[23], et));
    if et != ETHERTYPE_EAPOL {
        return (Air::Nothing, cfm);
    }
    assert_eq!(&d[8..14], &PHONE);
    let mut out = Frame::new();
    let air = match s.phone.sup.on_eapol(payload, &mut out) {
        Ok(SuppEvent::Reply) => Air::Eapol(out.to_vec()),
        Ok(SuppEvent::Completed { tk, gtk, .. }) => {
            s.log.tk = Some(tk);
            s.log.gtk = Some(gtk.key.to_vec());
            Air::Eapol(out.to_vec())
        }
        _ => Air::Nothing,
    };
    (air, cfm)
}

async fn dongle(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>) {
    let mut buf = vec![0u8; 1600];
    loop {
        let r = select(sh.next_cmd(), sh.next_data_tx(net, &mut buf)).await;
        match r {
            Either::First(cmd) => {
                let out = answer(sim, &cmd);
                sh.on_msg_transfer(&out).await;
            }
            Either::Second(n) => {
                let (air, cfm) = on_data(sim, &buf[..n]);
                let mut sink = sh.data_sink(net);
                if let Some(i) = cfm {
                    sink.tx_cfm(i);
                }
                match air {
                    Air::Nothing => {}
                    Air::Mgmt(f) => sink.management(&rx_info(), &f),
                    Air::Eapol(body) => {
                        let eth = [&BSSID[..], &PHONE[..], &ETHERTYPE_EAPOL[..], &body].concat();
                        sink.eapol(&eth);
                    }
                }
            }
        }
    }
}

fn run<F: Future>(sh: &Shared, net: &Bridge, sim: &RefCell<Sim>, script: F) -> F::Output {
    match block_on(select(script, dongle(sh, net, sim))) {
        Either::First(v) => v,
        Either::Second(()) => unreachable!(),
    }
}

fn rng() -> impl FnMut() -> u32 {
    let mut x = 0x1234_5678u32;
    move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    }
}

/// Phone: probe, authenticate (the simulated dongle then associates).
fn phone_arrives(sh: &Shared, net: &Bridge) {
    let mut sink = sh.data_sink(net);
    let mut probe = vec![0, 0];
    probe.extend_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
    sink.management(&rx_info(), &mgmt(0x40, &probe));
    sink.management(&rx_info(), &mgmt(0xB0, &[0, 0, 1, 0, 0, 0]));
}

/// A frame from embassy-net (through the `Driver` side of the bridge).
fn send_ip(net: &Bridge, frame: &[u8]) {
    let mut cx = Context::from_waker(Waker::noop());
    let mut dev = net.device();
    let tok = dev.transmit(&mut cx).unwrap();
    tok.consume(frame.len(), |b| b.copy_from_slice(frame));
}

fn setup() -> (Shared, Bridge) {
    let (sh, net) = (Shared::new(), Bridge::new());
    block_on(sh.set_ready(Some((0, BSSID))));
    (sh, net)
}

#[test]
fn wpa2_phone_joins() {
    let (sh, net) = setup();
    let sim = Sim::new(PSK, Some(&RSNE_WPA2_PSK_CCMP));
    let pmk = pmk_from_passphrase(PSK.as_bytes(), SSID.as_bytes());
    let mut ap = SoftAp::new(&sh, &net, SSID, 6, Some(pmk), rng()).unwrap();
    run(&sh, &net, &sim, async {
        ap.start().await.unwrap();
        phone_arrives(&sh, &net);
        let done = async {
            while sim.borrow().log.ports.is_empty() {
                embassy_futures::yield_now().await;
            }
        };
        assert!(matches!(select(ap.run(), done).await, Either::Second(())));
        // IP to the phone and broadcast after authorization.
        let ip = [&PHONE[..], &BSSID[..], &[0x08, 0x00][..], &[0x45; 40][..]].concat();
        let bc = [&[0xFF; 6][..], &BSSID[..], &[0x08, 0x06][..], &[0; 28][..]].concat();
        send_ip(&net, &ip);
        send_ip(&net, &bc);
        while sim
            .borrow()
            .log
            .data_tx
            .iter()
            .filter(|d| d.2 != ETHERTYPE_EAPOL)
            .count()
            < 2
        {
            embassy_futures::yield_now().await;
        }
    });
    let s = sim.borrow();
    let log = &s.log;
    // Beacon: SSID, channel 6, RSN; TIM at the offset given to APM_START.
    let b = &log.beacon;
    assert_eq!(b[0], 0x80);
    assert_eq!(&b[10..16], &BSSID);
    assert_eq!(ap::find_ie(&b[36..], 0), Some(SSID.as_bytes()));
    assert_eq!(ap::find_ie(&b[36..], 3), Some(&[6u8][..]));
    assert_eq!(ap::find_ie(&b[36..], 48), Some(&RSNE_WPA2_PSK_CCMP[2..]));
    let tim = usize::from(u16::from_le_bytes([log.start[38], log.start[39]]));
    assert_eq!(&b[tim..tim + 2], &[5, 4]);
    assert_eq!(
        u16::from_le_bytes([log.start[36], log.start[37]]) as usize,
        b.len()
    );
    assert_eq!(&log.start[14..16], &2437u16.to_le_bytes());
    assert_eq!(&log.start[44..48], &9u32.to_le_bytes(), "host port + WPA");
    assert_eq!(&log.start[48..50], &[0x88, 0x8E]);
    assert_eq!(log.start[50], 6, "TIM length");
    // SME: probe response, auth response (status 0), assoc response
    // (confirmed, to the new station, AID 1).
    let kinds: Vec<u8> = log.mgmt_tx.iter().map(|t| t.0).collect();
    assert_eq!(kinds, vec![0x50, 0xB0, 0x10]);
    let assoc = &log.mgmt_tx[2];
    assert_eq!((assoc.1, assoc.2), (STA_IDX, true));
    assert_eq!(&assoc.3[26..30], &[0, 0, 1, 0xC0], "status 0, AID 1");
    // Keys: group at start (index 1), pairwise for the phone = its TK.
    assert_eq!(&log.key_adds[0][..2], &[1, 0xFF]);
    assert_eq!(Some(log.key_adds[0][8..24].to_vec()), log.gtk);
    assert_eq!(log.key_adds[1][1], STA_IDX);
    assert_eq!(&log.key_adds[1][8..24], &log.tk.unwrap());
    assert_eq!(log.ports, vec![vec![STA_IDX, 1]]);
    // EAPOL on TID 7 to the phone; IP unicast to the phone, broadcast to BCMC.
    assert!(
        log.data_tx
            .iter()
            .filter(|d| d.2 == ETHERTYPE_EAPOL)
            .all(|d| (d.0, d.1) == (STA_IDX, 7))
    );
    let ip: Vec<(u8, u8)> = log
        .data_tx
        .iter()
        .filter(|d| d.2 != ETHERTYPE_EAPOL)
        .map(|d| (d.0, d.1))
        .collect();
    assert_eq!(ip, vec![(STA_IDX, 0), (BCMC, 0)]);
    assert_eq!(ap.authorized(), 1);
    assert!(
        sh.ap_clients()
            .iter()
            .any(|c| c.used && c.mac == PHONE && c.sta_idx == STA_IDX)
    );
}

#[test]
fn wrong_password_is_kicked() {
    let (sh, net) = setup();
    let sim = Sim::new("wrong-pw", Some(&RSNE_WPA2_PSK_CCMP));
    let pmk = pmk_from_passphrase(PSK.as_bytes(), SSID.as_bytes());
    let mut ap = SoftAp::new(&sh, &net, SSID, 1, Some(pmk), rng()).unwrap();
    run(&sh, &net, &sim, async {
        ap.start().await.unwrap();
        phone_arrives(&sh, &net);
        let done = async {
            while sim.borrow().log.sta_dels.is_empty() {
                embassy_futures::yield_now().await;
            }
        };
        let _ = select(ap.run(), done).await;
    });
    let s = sim.borrow();
    assert_eq!(s.log.mgmt_tx.last().map(|t| t.0), Some(0xC0), "deauth");
    assert_eq!(s.log.sta_dels, vec![vec![STA_IDX, 0]]);
    assert_eq!(s.log.key_adds.len(), 1, "group key only");
    assert!(s.log.ports.is_empty());
    assert!(!sh.ap_clients().iter().any(|c| c.used));
}

#[test]
fn missing_rsn_is_refused() {
    let (sh, net) = setup();
    let sim = Sim::new(PSK, None);
    let pmk = pmk_from_passphrase(PSK.as_bytes(), SSID.as_bytes());
    let mut ap = SoftAp::new(&sh, &net, SSID, 1, Some(pmk), rng()).unwrap();
    run(&sh, &net, &sim, async {
        ap.start().await.unwrap();
        phone_arrives(&sh, &net);
        let done = async {
            while !sim.borrow().log.mgmt_tx.iter().any(|t| t.0 == 0x10) {
                embassy_futures::yield_now().await;
            }
        };
        let _ = select(ap.run(), done).await;
    });
    let s = sim.borrow();
    let resp = &s.log.mgmt_tx.iter().find(|t| t.0 == 0x10).unwrap().3;
    assert_eq!(&resp[26..28], &ap::status::INVALID_IE.to_le_bytes());
    assert!(!s.log.cmds.contains(&m::ME_STA_ADD_REQ));
}

#[test]
fn open_ap_and_dongle_gone() {
    let (sh, net) = setup();
    let sim = Sim::new(PSK, None);
    let mut ap = SoftAp::new(&sh, &net, SSID, 11, None, rng()).unwrap();
    let r = run(&sh, &net, &sim, async {
        ap.start().await.unwrap();
        phone_arrives(&sh, &net);
        let mut joined = false;
        let unplug = async {
            while sim.borrow().log.ports.is_empty() {
                embassy_futures::yield_now().await;
            }
            sh.set_ready(None).await;
            core::future::pending::<()>().await;
        };
        if let Either::First(e) = select(ap.run(), unplug).await {
            joined = true;
            assert_eq!(e, ApError::Gone);
        }
        joined
    });
    assert!(r);
    let s = sim.borrow();
    assert!(s.log.key_adds.is_empty(), "open AP: no keys");
    assert_eq!(&s.log.start[44..48], &1u32.to_le_bytes(), "host port only");
    assert_eq!(ap::find_ie(&s.log.beacon[36..], 48), None);
    assert_eq!(s.log.ports, vec![vec![STA_IDX, 1]]);
    assert!(!sh.ap_active());
}
