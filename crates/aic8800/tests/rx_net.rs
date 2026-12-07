//! Data endpoint dispatcher and the embassy-net bridge.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use core::task::{Context, Waker};

use embassy_net_driver::{Driver, HardwareAddress, LinkState, RxToken, TxToken};
use longfred_aic8800::data::RxInfo;
use longfred_aic8800::net::NetBridge;
use longfred_aic8800::reorder::Timer;
use longfred_aic8800::rx_path::{RxPath, RxSink};

const AP: [u8; 6] = [0x02, 0, 0, 0, 0, 0xAA];
const ME: [u8; 6] = [0x88, 0, 0xDD, 1, 2, 3];
const HOST: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

#[derive(Default)]
struct Sink {
    eth: Vec<Vec<u8>>,
    eapol: usize,
    cfm: Vec<u32>,
    msgs: Vec<u16>,
}

impl RxSink for Sink {
    fn ethernet(&mut self, f: &[u8]) {
        self.eth.push(f.to_vec());
    }
    fn eapol(&mut self, _f: &[u8]) {
        self.eapol += 1;
    }
    fn tx_cfm(&mut self, i: u32) {
        self.cfm.push(i);
    }
    fn message(&mut self, id: u16, _p: &[u8]) {
        self.msgs.push(id);
    }
    fn management(&mut self, _i: &RxInfo, _f: &[u8]) {}
}

/// `QoS` data from the AP (CCMP), LLC/SNAP with `ethertype`, body = `[seq as u8]`.
fn data_pkt(seq: u16, ethertype: [u8; 2], reord: bool) -> Vec<u8> {
    let mut f = vec![0u8; 26 + 8 + 8 + 1];
    f[0] = 0x88;
    f[1] = 0x02 | 0x40;
    f[4..10].copy_from_slice(&ME);
    f[10..16].copy_from_slice(&AP);
    f[16..22].copy_from_slice(&HOST);
    f[22..24].copy_from_slice(&(seq << 4).to_le_bytes());
    f[24] = 0x00; // TID 0
    f[34..40].copy_from_slice(&[0xAA, 0xAA, 0x03, 0, 0, 0]);
    f[40..42].copy_from_slice(&ethertype);
    f[42] = seq as u8;
    let mut p = vec![0u8; 60 + f.len()];
    p[0..2].copy_from_slice(&(f.len() as u16).to_le_bytes());
    p[36] = 3 << 2;
    p[48] = 0x40 | if reord { 0x20 } else { 0 };
    p[50] = 1;
    p[51] = 0xFF;
    p[60..].copy_from_slice(&f);
    let pad = p.len().div_ceil(4) * 4;
    p.resize(pad, 0);
    p
}

fn cfm_pkt(index: u32) -> Vec<u8> {
    let mut p = vec![0u8; 4 + 8];
    p[0] = 8;
    p[2] = 0x12;
    p[8..12].copy_from_slice(&index.to_le_bytes());
    p
}

#[test]
fn reorders_bypasses_eapol_and_routes_confirms() {
    let mut rx = RxPath::<8>::new();
    let mut sink = Sink::default();
    let t = [
        data_pkt(10, [8, 0], true),
        data_pkt(12, [8, 0], true),
        data_pkt(13, [0x88, 0x8E], true),
        cfm_pkt(7),
    ]
    .concat();
    let timers = rx.on_transfer(&t, &mut sink);
    assert_eq!(sink.eth.iter().map(|e| e[14]).collect::<Vec<_>>(), [10]);
    assert_eq!(timers[0], Some(Timer::Start), "12 waits for 11");
    assert_eq!(sink.eapol, 1, "EAPOL not held back");
    assert_eq!(sink.cfm, [7]);
    assert_eq!(&sink.eth[0][..12], &[&ME[..], &HOST[..]].concat()[..]);

    rx.on_transfer(&data_pkt(11, [8, 0], true), &mut sink);
    assert_eq!(
        sink.eth.iter().map(|e| e[14]).collect::<Vec<_>>(),
        [10, 11, 12]
    );

    // Lost frame: timeout releases what follows.
    rx.on_transfer(
        &[data_pkt(15, [8, 0], true), data_pkt(16, [8, 0], true)].concat(),
        &mut sink,
    );
    assert_eq!(sink.eth.len(), 3);
    assert_eq!(rx.on_timeout(0, &mut sink), Timer::Stop);
    assert_eq!(
        sink.eth.iter().map(|e| e[14]).collect::<Vec<_>>(),
        [10, 11, 12, 15, 16]
    );

    // Without need_reord: straight through.
    rx.on_transfer(&data_pkt(40, [8, 0], false), &mut sink);
    assert_eq!(sink.eth.last().unwrap()[14], 40);
}

#[test]
fn bridge_implements_the_driver() {
    static BRIDGE: NetBridge<2, 2> = NetBridge::new();
    BRIDGE.set_mac(ME);
    let mut dev = BRIDGE.device();
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(dev.hardware_address(), HardwareAddress::Ethernet(m) if m == ME));
    assert!(matches!(dev.link_state(&mut cx), LinkState::Down));
    BRIDGE.set_link(true);
    assert!(matches!(dev.link_state(&mut cx), LinkState::Up));
    assert!(dev.receive(&mut cx).is_none());
    assert!(BRIDGE.deliver(&[1u8; 60]));
    let (rxt, _txt) = dev.receive(&mut cx).unwrap();
    assert_eq!(rxt.consume(|b| b.len()), 60);
    let txt = dev.transmit(&mut cx).unwrap();
    txt.consume(42, |b| b.fill(7));
    let p = embassy_futures::block_on(BRIDGE.next_tx());
    assert_eq!((p.len(), p[0]), (42, 7));
    assert!(!BRIDGE.deliver(&[0u8; 2000]), "oversized frame refused");
}
