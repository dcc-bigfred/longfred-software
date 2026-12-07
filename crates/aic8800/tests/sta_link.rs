//! Station messages (offsets checked against the C compiler's layout of
//! `lmac_msg.h`) and the message link over fake USB pipes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use std::collections::VecDeque;

use longfred_aic8800::dongle::Dongle;
use longfred_aic8800::frame::task;
use longfred_aic8800::link::{IndicationSink, LinkError, MsgLink, MsgPipes};
use longfred_aic8800::msg_ids as m;
use longfred_aic8800::sta::{self, Connect, ConnectInd, ScanResult};

/// Builds one firmware message packet (`type 0x11`, `ipc_e2a_msg`).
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

struct Pipes {
    sent: Vec<Vec<u8>>,
    inbox: VecDeque<Vec<u8>>,
}

impl MsgPipes for Pipes {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        self.sent.push(frame.to_vec());
        Ok(())
    }
    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
        let t = self.inbox.pop_front().ok_or(())?;
        buf[..t.len()].copy_from_slice(&t);
        Ok(t.len())
    }
}

#[derive(Default)]
struct Sink(Vec<(u16, Vec<u8>)>);

impl IndicationSink for Sink {
    fn indication(&mut self, id: u16, params: &[u8]) {
        self.0.push((id, params.to_vec()));
    }
}

#[test]
fn link_routes_indications_and_matches_confirm() {
    let mut scan = vec![0u8; 12 + 40];
    scan[0..2].copy_from_slice(&40u16.to_le_bytes());
    let mut first = e2a(m::SCANU_RESULT_IND, &scan);
    first.extend(e2a(m::ME_TX_CREDITS_UPDATE_IND, &[0, 1]));
    let second = [
        e2a(m::MM_START_CFM, &[0, 0, 0, 0]),
        e2a(m::SM_DISCONNECT_IND, &[3, 0, 0, 0, 0, 0]),
    ]
    .concat();
    let pipes = Pipes {
        sent: vec![],
        inbox: VecDeque::from([first, second]),
    };
    let mut link = MsgLink::new(pipes, Sink::default());
    let mut out = [0u8; 16];
    let n = embassy_futures::block_on(link.request(
        m::MM_START_REQ,
        task::MM,
        &[9; 72],
        m::MM_START_CFM,
        &mut out,
    ))
    .unwrap();
    assert_eq!(n, 4);
    let sent = &link.pipes.sent[0];
    assert_eq!(sent.len(), 8 + 8 + 72);
    assert_eq!(&sent[8..10], &m::MM_START_REQ.to_le_bytes());
    let ids: Vec<u16> = link.sink.0.iter().map(|(id, _)| *id).collect();
    // Indications before *and* after the confirmation in the same transfer.
    assert_eq!(
        ids,
        vec![
            m::SCANU_RESULT_IND,
            m::ME_TX_CREDITS_UPDATE_IND,
            m::SM_DISCONNECT_IND
        ]
    );
    // Pipe closed while waiting → error.
    assert_eq!(
        embassy_futures::block_on(link.wait_for(m::MM_START_CFM, &mut out)),
        Err(LinkError::Pipe(()))
    );
}

#[test]
fn mm_start_and_add_if() {
    let mut b = [0xAAu8; 80];
    assert_eq!(sta::mm_start(&mut b), Some(72));
    assert!(b[..64].iter().all(|&x| x == 0), "phy_cfg zero");
    assert_eq!(&b[64..70], &[0x2C, 0x01, 0, 0, 20, 0]);
    assert_eq!(
        sta::mm_add_if(sta::MM_STA, &[1, 2, 3, 4, 5, 6], &mut b),
        Some(10)
    );
    assert_eq!(&b[..10], &[0, 0, 1, 2, 3, 4, 5, 6, 0, 0]);
    assert_eq!(sta::mm_set_coex(&mut b), Some(16));
    assert_eq!(&b[..5], &[1, 0, 1, 0, 0]);
}

#[test]
fn scan_request_layout() {
    let mut b = [0u8; 400];
    assert_eq!(sta::scanu_start(0, Some(b"layout"), &mut b), Some(376));
    assert_eq!(&b[0..6], &[0x6C, 0x09, 0, 0, 20, 0]);
    assert_eq!(&b[252..259], &[6, b'l', b'a', b'y', b'o', b'u', b't']);
    assert_eq!(&b[352..358], &[0xFF; 6]);
    assert_eq!(&b[366..370], &[0, 14, 1, 0]);
}

#[test]
fn connect_wpa2_layout() {
    let rsn = [
        0x30, 0x14, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 2, 0, 0,
    ];
    let c = Connect {
        vif_idx: 0,
        ssid: b"layout",
        bssid: None,
        freq: Some(2437),
        flags: sta::CONTROL_PORT_HOST | sta::WPA_WPA2_IN_USE,
        auth_type: sta::AUTH_OPEN,
        ies: &rsn,
    };
    let mut b = [0u8; 320];
    assert_eq!(sta::sm_connect(&c, &mut b), Some(320));
    assert_eq!(b[0], 6);
    assert_eq!(&b[34..40], &[0xFF; 6]);
    assert_eq!(&b[40..42], &2437u16.to_le_bytes());
    assert_eq!(&b[48..52], &9u32.to_le_bytes());
    assert_eq!(&b[52..56], &[0x88, 0x8E, 22, 0]);
    assert_eq!(&b[59..62], &[0, 1, 0]);
    assert_eq!(&b[64..86], &rsn);
}

#[test]
fn key_and_control_messages() {
    let mut b = [0u8; 44];
    assert_eq!(
        sta::mm_key_add(0, 1, true, &[7; 16], 0, sta::CIPHER_CCMP, &mut b),
        Some(44)
    );
    assert_eq!(&b[..2], &[0, 1]);
    assert_eq!(b[4], 16);
    assert_eq!(&b[40..44], &[2, 0, 0, 1]);
    assert_eq!(
        sta::mm_key_add(
            0,
            sta::STA_IDX_GROUP,
            false,
            &[7; 16],
            1,
            sta::CIPHER_CCMP,
            &mut b
        ),
        Some(44)
    );
    assert_eq!(&b[..2], &[1, 0xFF]);
    assert_eq!(sta::me_set_control_port(1, true), [1, 1]);
    assert_eq!(sta::sm_disconnect(0, 3), [3, 0, 0, 0]);
}

#[test]
fn scan_result_and_connect_ind() {
    let mut p = vec![0u8; 12 + 50];
    p[0..2].copy_from_slice(&50u16.to_le_bytes());
    p[4..6].copy_from_slice(&2412u16.to_le_bytes());
    p[9] = 0xBA; // -70 dBm
    let f = &mut p[12..];
    f[0] = 0x80;
    f[16..22].copy_from_slice(&[2, 0, 0, 0, 0, 0xAA]);
    f[36..44].copy_from_slice(&[0, 6, b'l', b'a', b'y', b'o', b'u', b't']);
    let r = ScanResult::parse(&p).unwrap();
    assert_eq!((r.center_freq, r.rssi), (2412, -70));
    assert_eq!(r.bssid(), Some([2, 0, 0, 0, 0, 0xAA]));
    assert_eq!(r.ssid(), Some(&b"layout"[..]));

    let mut c = vec![0u8; 852];
    c[2..8].copy_from_slice(&[2, 0, 0, 0, 0, 0xAA]);
    c[10] = 1;
    c[824..826].copy_from_slice(&2412u16.to_le_bytes());
    let ind = ConnectInd::parse(&c).unwrap();
    assert_eq!((ind.status_code, ind.ap_idx, ind.center_freq), (0, 1, 2412));
}
