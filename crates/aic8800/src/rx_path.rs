//! Bulk-IN dispatcher of the data endpoint: splits a transfer
//! ([`crate::frame::RxSplit`]), converts data MPDUs to Ethernet, reorders
//! them per TID when the firmware asks (`flags_need_reord`), and hands
//! everything to an [`RxSink`].
//!
//! Like the driver, EAPOL frames skip reordering. Deviations (memory on the
//! MCU): A-MSDUs and frames larger than a pool slot are delivered without
//! reordering; fragmented MSDUs are dropped (the driver reassembles them; APs
//! practically never fragment).

use crate::data::{self, Amsdu, MTU_FRAME, RxInfo};
use crate::frame::{RxPacket, RxSplit};
use crate::reorder::{ReorderWindow, Timer};

/// Where received things go.
pub trait RxSink {
    /// Ethernet frame for the IP stack.
    fn ethernet(&mut self, frame: &[u8]);
    /// EAPOL Ethernet frame (`0x888E`) for the supplicant.
    fn eapol(&mut self, frame: &[u8]);
    /// TX confirmation of descriptor `index`.
    fn tx_cfm(&mut self, index: u32);
    /// Firmware message seen on the data endpoint.
    fn message(&mut self, id: u16, params: &[u8]);
    /// 802.11 management frame forwarded to the host (action frames).
    fn management(&mut self, _info: &RxInfo, _frame: &[u8]) {}
}

/// Packet type of a TX confirmation (`USB_TYPE_CFG_DATA_CFM`).
const TYPE_DATA_CFM: u8 = 0x12;

/// Per-TID timer requests after a call (index = TID).
pub type Timers = [Option<Timer>; 8];

/// Reordering state with `N` buffered frames per TID.
pub struct RxPath<const N: usize> {
    windows: [ReorderWindow<usize, N>; 8],
    pool: [[u8; MTU_FRAME]; N],
    lens: [usize; N],
    used: [bool; N],
}

impl<const N: usize> Default for RxPath<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> RxPath<N> {
    /// `const`: a static can hold it without building ~12 KiB on the
    /// stack first (`mem-optimizations.md` S3).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            windows: [const { ReorderWindow::new() }; 8],
            pool: [[0; MTU_FRAME]; N],
            lens: [0; N],
            used: [false; N],
        }
    }

    /// Forget buffered frames and window state (new dongle session).
    pub fn reset(&mut self) {
        self.windows = core::array::from_fn(|_| ReorderWindow::new());
        self.used = [false; N];
    }

    fn deliver_slot<S: RxSink>(
        pool: &[[u8; MTU_FRAME]; N],
        lens: &[usize; N],
        used: &mut [bool; N],
        sink: &mut S,
        slot: usize,
    ) {
        sink.ethernet(&pool[slot][..lens[slot]]);
        used[slot] = false;
    }

    /// Process one bulk-IN transfer.
    pub fn on_transfer<S: RxSink>(&mut self, transfer: &[u8], sink: &mut S) -> Timers {
        let mut timers: Timers = [None; 8];
        for pkt in RxSplit::new(transfer) {
            match pkt {
                RxPacket::Msg(m) => sink.message(m.id, m.params),
                RxPacket::Config { kind, body } if kind & 0x7F == TYPE_DATA_CFM => {
                    if let Some(i) = data::parse_tx_cfm(body) {
                        sink.tx_cfm(i);
                    }
                }
                RxPacket::Config { .. } => {}
                RxPacket::Data(d) => self.on_data(d, sink, &mut timers),
            }
        }
        timers
    }

    fn on_data<S: RxSink>(&mut self, pkt: &[u8], sink: &mut S, timers: &mut Timers) {
        let Some((info, frame)) = data::parse_rx(pkt) else {
            return;
        };
        if !info.upload {
            return;
        }
        let Some(mpdu) = data::parse_data(frame, info.decr_status) else {
            if frame.first().is_some_and(|fc| fc & 0x0C == 0) {
                sink.management(&info, frame);
            }
            return;
        };
        if mpdu.more_frag || mpdu.frag != 0 {
            return;
        }
        let mut eth = [0u8; MTU_FRAME];
        if mpdu.amsdu {
            for sub in Amsdu::new(mpdu.body) {
                if let Some(n) = data::snap_to_ethernet(&sub.da, &sub.sa, sub.llc, &mut eth) {
                    route(&eth[..n], sink);
                }
            }
            return;
        }
        let Some(n) = data::snap_to_ethernet(&mpdu.da, &mpdu.sa, mpdu.body, &mut eth) else {
            return;
        };
        let is_eapol = eth[12..14] == [0x88, 0x8E];
        let free = self.used.iter().position(|u| !*u);
        match (info.need_reord && !is_eapol, free) {
            (true, Some(slot)) => {
                self.pool[slot][..n].copy_from_slice(&eth[..n]);
                self.lens[slot] = n;
                self.used[slot] = true;
                let tid = usize::from(mpdu.tid & 7);
                let (pool, lens, used) = (&self.pool, &self.lens, &mut self.used);
                let t = self.windows[tid].push(mpdu.seq, slot, &mut |s| {
                    Self::deliver_slot(pool, lens, used, sink, s);
                });
                timers[tid] = Some(t);
            }
            _ => route(&eth[..n], sink),
        }
    }

    /// The reorder timer of `tid` expired.
    pub fn on_timeout<S: RxSink>(&mut self, tid: u8, sink: &mut S) -> Timer {
        let (pool, lens, used) = (&self.pool, &self.lens, &mut self.used);
        self.windows[usize::from(tid & 7)]
            .timeout(&mut |s| Self::deliver_slot(pool, lens, used, sink, s))
    }
}

fn route<S: RxSink>(eth: &[u8], sink: &mut S) {
    if eth.get(12..14) == Some(&[0x88, 0x8E][..]) {
        sink.eapol(eth);
    } else {
        sink.ethernet(eth);
    }
}
