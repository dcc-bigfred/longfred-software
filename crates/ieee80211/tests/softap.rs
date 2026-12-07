//! Soft-AP SME against a fake radio and a station running the real
//! supplicant.
#![allow(clippy::unwrap_used, clippy::panic)]

use core::cell::RefCell;
use std::collections::VecDeque;

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Timer};
use longfred_80211::sme::{EapolFrame, MgmtFrame, Received};
use longfred_80211::softap::{ApKey, ApRadio, SoftAp};
use longfred_wpa::Supplicant;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::SuppEvent;
use longfred_wpa::rsn::RSNE_WPA2_PSK_CCMP;

const AP: [u8; 6] = [2, 0xAA, 0, 0, 0, 1];
const STA: [u8; 6] = [2, 0x11, 0, 0, 0, 2];
const SSID: &str = "longfred_prog_a1b2c3";
const PASS: &[u8] = b"k3x9q0ab";

#[derive(Default)]
struct Air {
    to_ap: VecDeque<Received>,
    mgmt_out: Vec<Vec<u8>>,
    eapol_out: VecDeque<Vec<u8>>,
    beacon: Option<(u8, Vec<u8>)>,
    stations: Vec<([u8; 6], u16, u16)>,
    removed: Vec<[u8; 6]>,
    keys: Vec<ApKey>,
    open: Vec<[u8; 6]>,
}

struct Radio<'a>(&'a RefCell<Air>);

impl ApRadio for Radio<'_> {
    type Error = ();
    fn mac(&self) -> [u8; 6] {
        AP
    }
    async fn start_ap(&mut self, ch: u8, beacon: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().beacon = Some((ch, beacon.to_vec()));
        Ok(())
    }
    async fn tx_mgmt(&mut self, f: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().mgmt_out.push(f.to_vec());
        Ok(())
    }
    async fn tx_eapol(&mut self, e: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().eapol_out.push_back(e.to_vec());
        Ok(())
    }
    async fn rx(&mut self) -> Result<Received, ()> {
        loop {
            if let Some(r) = self.0.borrow_mut().to_ap.pop_front() {
                return Ok(r);
            }
            Timer::after(Duration::from_millis(1)).await;
        }
    }
    async fn add_station(&mut self, mac: [u8; 6], aid: u16, rates: u16) -> Result<(), ()> {
        self.0.borrow_mut().stations.push((mac, aid, rates));
        Ok(())
    }
    async fn remove_station(&mut self, mac: [u8; 6]) -> Result<(), ()> {
        self.0.borrow_mut().removed.push(mac);
        Ok(())
    }
    async fn set_key(&mut self, k: &ApKey) -> Result<(), ()> {
        self.0.borrow_mut().keys.push(*k);
        Ok(())
    }
    async fn port_open(&mut self, mac: [u8; 6]) -> Result<(), ()> {
        self.0.borrow_mut().open.push(mac);
        Ok(())
    }
}

fn mgmt(fc: u8, body: &[u8]) -> Received {
    let mut f = vec![fc, 0, 0, 0];
    f.extend(AP);
    f.extend(STA);
    f.extend(AP);
    f.extend([0, 0]);
    f.extend(body);
    Received::Mgmt(MgmtFrame::from_slice(&f).unwrap(), -40)
}

async fn wait_for(air: &RefCell<Air>, mut f: impl FnMut(&Air) -> bool) {
    for _ in 0..2000 {
        if f(&air.borrow()) {
            return;
        }
        Timer::after(Duration::from_millis(1)).await;
    }
    panic!("timeout");
}

#[test]
fn wpa2_client_joins() {
    let air = RefCell::new(Air::default());
    let mut radio = Radio(&air);
    let mut n = 7u32;
    let pmk = pmk_from_passphrase(PASS, SSID.as_bytes());
    let mut ap = SoftAp::new::<()>(SSID, 1, Some(pmk), || {
        n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
        n
    })
    .unwrap();
    let client = async {
        wait_for(&air, |a| a.beacon.is_some()).await;
        let (ch, bcn) = air.borrow().beacon.clone().unwrap();
        assert_eq!(ch, 1);
        assert_eq!(bcn[0], 0x80);
        // Group key installed at start.
        assert!(matches!(
            air.borrow().keys[0],
            ApKey::Group { index: 1, .. }
        ));
        // Probe → response.
        let mut pr = vec![0, u8::try_from(SSID.len()).unwrap()];
        pr.extend(SSID.as_bytes());
        air.borrow_mut().to_ap.push_back(mgmt(0x40, &pr));
        wait_for(&air, |a| a.mgmt_out.iter().any(|f| f[0] == 0x50)).await;
        // Authentication.
        air.borrow_mut()
            .to_ap
            .push_back(mgmt(0xB0, &[0, 0, 1, 0, 0, 0]));
        wait_for(&air, |a| a.mgmt_out.iter().any(|f| f[0] == 0xB0)).await;
        // Association with RSNE and rates.
        let mut ar = vec![0x01, 0x04, 10, 0, 0, u8::try_from(SSID.len()).unwrap()];
        ar.extend(SSID.as_bytes());
        ar.extend([1, 4, 0x82, 0x84, 0x0B, 0x16]);
        ar.extend(RSNE_WPA2_PSK_CCMP);
        air.borrow_mut().to_ap.push_back(mgmt(0x00, &ar));
        wait_for(&air, |a| !a.eapol_out.is_empty()).await;
        let resp = air
            .borrow()
            .mgmt_out
            .iter()
            .find(|f| f[0] == 0x10)
            .cloned()
            .unwrap();
        assert_eq!(u16::from_le_bytes([resp[26], resp[27]]), 0, "status");
        assert_eq!(air.borrow().stations, [(STA, 1, 0x000F)]);
        // 4-way handshake with the real supplicant.
        let mut sup = Supplicant::new(pmk, AP, STA, &RSNE_WPA2_PSK_CCMP, [0x11; 32]);
        sup.expect_ap_rsne(&RSNE_WPA2_PSK_CCMP);
        let mut tk = None;
        for _ in 0..2 {
            wait_for(&air, |a| !a.eapol_out.is_empty()).await;
            let m = air.borrow_mut().eapol_out.pop_front().unwrap();
            assert_eq!(&m[..6], &STA);
            let mut out = Frame::new();
            match sup.on_eapol(&m[14..], &mut out).unwrap() {
                SuppEvent::Reply => {}
                SuppEvent::Completed { tk: t, .. } => tk = Some(t),
                SuppEvent::GroupRekey { .. } => panic!(),
            }
            let mut e = EapolFrame::new();
            e.extend_from_slice(&AP).unwrap();
            e.extend_from_slice(&STA).unwrap();
            e.extend_from_slice(&[0x88, 0x8E]).unwrap();
            e.extend_from_slice(&out).unwrap();
            air.borrow_mut().to_ap.push_back(Received::Eapol(e));
        }
        wait_for(&air, |a| a.open.contains(&STA)).await;
        let tk = tk.unwrap();
        assert!(
            air.borrow()
                .keys
                .contains(&ApKey::Pairwise { mac: STA, tk })
        );
    };
    let r = block_on(select(ap.run(&mut radio), client));
    assert!(matches!(r, Either::Second(())));
}

#[test]
fn silent_client_is_kicked_after_message_1_retries() {
    let air = RefCell::new(Air::default());
    let mut radio = Radio(&air);
    let pmk = pmk_from_passphrase(PASS, SSID.as_bytes());
    let mut ap = SoftAp::new::<()>(SSID, 6, Some(pmk), || 5).unwrap();
    let client = async {
        let mut ar = vec![0x01, 0x04, 10, 0, 0, 0, 1, 1, 0x82];
        ar.extend(RSNE_WPA2_PSK_CCMP);
        air.borrow_mut().to_ap.push_back(mgmt(0x00, &ar));
        for _ in 0..6000 {
            if air.borrow().removed.contains(&STA) {
                break;
            }
            Timer::after(Duration::from_millis(1)).await;
        }
    };
    let _ = block_on(select(ap.run(&mut radio), client));
    let a = air.borrow();
    assert_eq!(a.eapol_out.len(), 4, "message 1 sent 4 times");
    assert!(a.mgmt_out.iter().any(|f| f[0] == 0xC0), "deauthenticated");
    assert!(a.removed.contains(&STA));
}
