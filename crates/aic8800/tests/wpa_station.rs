//! WPA2-PSK association end to end: our station against the `longfred-wpa`
//! authenticator, EAPOL carried as Ethernet frames like on the dongle's data
//! path, keys installed with the driver's messages.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use longfred_aic8800::data::{self, TxMeta};
use longfred_aic8800::sta::{self, ConnectInd};
use longfred_aic8800::wpa_sta::{ETHERTYPE_EAPOL, Step, WpaStaError, WpaStation};
use longfred_wpa::Authenticator;
use longfred_wpa::crypto::pmk_from_passphrase;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{Gtk, RSNE_WPA2_PSK_CCMP};

const AP: [u8; 6] = [0x02, 0, 0, 0, 0, 0xAA];
const ME: [u8; 6] = [0x88, 0, 0xDD, 1, 2, 3];

fn eth_from_ap(eapol: &[u8]) -> Vec<u8> {
    [&ME[..], &AP[..], &ETHERTYPE_EAPOL[..], eapol].concat()
}

#[test]
fn four_way_installs_keys_and_opens_port() {
    let pmk = pmk_from_passphrase(b"layout-pass", b"layout");
    let mut gtk_key = heapless::Vec::new();
    gtk_key.extend_from_slice(&[0x5A; 16]).unwrap();
    let mut ap = Authenticator::new(
        pmk,
        AP,
        ME,
        &RSNE_WPA2_PSK_CCMP,
        Gtk {
            index: 1,
            key: gtk_key,
            rsc: 0,
        },
        [0x11; 32],
    );
    let mut st = WpaStation::new(pmk, ME, AP, Some(&RSNE_WPA2_PSK_CCMP), [0x22; 32], 0);

    let c = st.connect_request(b"layout", Some(2437));
    let mut req = [0u8; 320];
    sta::sm_connect(&c, &mut req).unwrap();
    assert_eq!(&req[48..52], &9u32.to_le_bytes());
    assert_eq!(&req[64..86], &RSNE_WPA2_PSK_CCMP);

    // EAPOL before association is refused.
    let mut m1 = Frame::new();
    ap.start(&mut m1).unwrap();
    let mut out = [0u8; 300];
    assert_eq!(
        st.on_eth(&eth_from_ap(&m1), &mut out),
        Err(WpaStaError::NotAssociated)
    );
    assert!(st.on_connect(&ConnectInd {
        status_code: 0,
        bssid: AP,
        roamed: false,
        vif_idx: 0,
        ap_idx: 1,
        center_freq: 2437
    }));

    // Message 1 → 2.
    let Step::Reply(n) = st.on_eth(&eth_from_ap(&m1), &mut out).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        &out[..14],
        &[&AP[..], &ME[..], &ETHERTYPE_EAPOL[..]].concat()[..]
    );
    // The reply goes out confirmed on the data path.
    let mut tx = [0u8; 400];
    let meta = TxMeta {
        vif_idx: 0,
        sta_idx: 1,
        tid: 7,
        cfm_index: 0,
    };
    let t = data::encode_tx(&out[..n], &meta, &mut tx).unwrap();
    assert_eq!(t % 4, 0);
    assert_eq!(
        tx[11], 0x80,
        "confirmation requested (status_desc_addr bit 31)"
    );
    let mut m3 = Frame::new();
    assert_eq!(ap.on_eapol(&out[14..n], &mut m3).unwrap(), AuthEvent::Send);

    // Message 3 → 4 + keys.
    let Step::Completed { reply, keys } = st.on_eth(&eth_from_ap(&m3), &mut out).unwrap() else {
        unreachable!()
    };
    let mut none = Frame::new();
    let AuthEvent::Completed { tk } = ap.on_eapol(&out[14..reply], &mut none).unwrap() else {
        unreachable!()
    };
    assert_eq!(&keys.pairwise[..2], &[0, 1], "pairwise for AP station 1");
    assert_eq!(keys.pairwise[4], 16);
    assert_eq!(&keys.pairwise[8..24], &tk, "TK equals the authenticator's");
    assert_eq!(&keys.pairwise[40..44], &[sta::CIPHER_CCMP, 0, 0, 1]);
    assert_eq!(&keys.group[..2], &[1, 0xFF], "GTK index 1, group");
    assert_eq!(&keys.group[8..24], &[0x5A; 16]);
    assert_eq!(keys.port, [1, 1]);
}

#[test]
fn foreign_frames_ignored() {
    let mut st = WpaStation::new([0; 32], ME, AP, None, [0; 32], 0);
    let mut out = [0u8; 64];
    let ip = [&ME[..], &AP[..], &[0x08, 0x00][..]].concat();
    assert_eq!(st.on_eth(&ip, &mut out), Err(WpaStaError::NotForUs));
    let other = [&ME[..], &[9; 6][..], &ETHERTYPE_EAPOL[..]].concat();
    assert_eq!(st.on_eth(&other, &mut out), Err(WpaStaError::NotForUs));
}
