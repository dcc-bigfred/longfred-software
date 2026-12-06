//! Bridge between the dongle runner and `embassy-net`: an
//! [`embassy_net_driver::Driver`] over two packet channels (Ethernet
//! frames, ≤ 1514 bytes), link state and MAC address; [`TxGate`] holds
//! the network frames while the radio is away from the AP's channel.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};

use embassy_net_driver::{Capabilities, Driver, HardwareAddress, LinkState, RxToken, TxToken};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex};
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_sync::waitqueue::AtomicWaker;

/// Largest Ethernet frame (header + 1500).
pub const MTU: usize = 1514;
/// One Ethernet frame.
pub type Packet = heapless::Vec<u8, MTU>;

/// Shared state; put it in a `static`.
pub struct NetBridge<const RX: usize, const TX: usize> {
    rx: Channel<CriticalSectionRawMutex, Packet, RX>,
    tx: Channel<CriticalSectionRawMutex, Packet, TX>,
    link_up: AtomicBool,
    link_waker: AtomicWaker,
    mac: Mutex<CriticalSectionRawMutex, Cell<[u8; 6]>>,
}

impl<const RX: usize, const TX: usize> Default for NetBridge<RX, TX> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const RX: usize, const TX: usize> NetBridge<RX, TX> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            rx: Channel::new(),
            tx: Channel::new(),
            link_up: AtomicBool::new(false),
            link_waker: AtomicWaker::new(),
            mac: Mutex::new(Cell::new([0; 6])),
        }
    }

    /// The `embassy-net` side.
    #[must_use]
    pub const fn device(&self) -> NetDevice<'_, RX, TX> {
        NetDevice { bridge: self }
    }

    /// Runner: a received Ethernet frame. `false` when the stack is behind
    /// (frame dropped, like a full RX ring).
    pub fn deliver(&self, eth: &[u8]) -> bool {
        let Ok(p) = Packet::from_slice(eth) else {
            return false;
        };
        self.rx.try_send(p).is_ok()
    }

    /// Runner: next frame to transmit.
    pub async fn next_tx(&self) -> Packet {
        self.tx.receive().await
    }

    /// Runner: next frame to transmit while `gate` lets it through; held
    /// frames stay queued.
    pub async fn next_tx_through(&self, gate: &TxGate) -> Packet {
        loop {
            if gate.held() {
                gate.open.wait().await;
                continue;
            }
            self.tx.ready_to_receive().await;
            if !gate.held()
                && let Ok(p) = self.tx.try_receive()
            {
                return p;
            }
        }
    }

    /// Runner: association / control port state.
    pub fn set_link(&self, up: bool) {
        self.link_up.store(up, Ordering::Release);
        self.link_waker.wake();
    }

    /// Runner: MAC from `MM_GET_MAC_ADDR`.
    pub fn set_mac(&self, mac: [u8; 6]) {
        self.mac.lock(|m| m.set(mac));
    }
}

/// Network data of a station held while the radio is away from the AP's
/// channel: scanning (roaming or a user scan while associated) or tuned
/// elsewhere. mac80211 stops the queues for it
/// (`IEEE80211_QUEUE_STOP_REASON_OFFCHANNEL`) after telling the AP that we
/// sleep, and wakes them on return. Owned by the runner (one task).
#[derive(Default)]
pub struct TxGate {
    /// Channel of the AP joined; `None` = not joined (nothing held).
    home: Cell<Option<u8>>,
    tuned: Cell<u8>,
    scanning: Cell<bool>,
    open: Signal<NoopRawMutex, ()>,
}

impl TxGate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            home: Cell::new(None),
            tuned: Cell::new(0),
            scanning: Cell::new(false),
            open: Signal::new(),
        }
    }

    /// Joined the AP on `ch` (tuned there, scan over); `None` = left.
    pub fn home(&self, ch: Option<u8>) {
        self.home.set(ch);
        if let Some(c) = ch {
            self.tuned.set(c);
            self.scanning.set(false);
        }
        self.update();
    }

    /// Tuned to `ch`.
    pub fn tuned(&self, ch: u8) {
        self.tuned.set(ch);
        self.update();
    }

    /// Scan mode on / off.
    pub fn scanning(&self, on: bool) {
        self.scanning.set(on);
        self.update();
    }

    /// Network frames held.
    #[must_use]
    pub fn held(&self) -> bool {
        self.home
            .get()
            .is_some_and(|h| self.scanning.get() || self.tuned.get() != h)
    }

    fn update(&self) {
        if !self.held() {
            self.open.signal(());
        }
    }
}

/// `embassy_net_driver::Driver` handed to `embassy_net::new`.
pub struct NetDevice<'a, const RX: usize, const TX: usize> {
    bridge: &'a NetBridge<RX, TX>,
}

pub struct NetRx {
    packet: Packet,
}

pub struct NetTx<'a, const TX: usize> {
    tx: &'a Channel<CriticalSectionRawMutex, Packet, TX>,
}

impl RxToken for NetRx {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(mut self, f: F) -> R {
        f(&mut self.packet)
    }
}

impl<const TX: usize> TxToken for NetTx<'_, TX> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut p = Packet::new();
        let _ = p.resize(len.min(MTU), 0);
        let r = f(&mut p);
        // Space was checked in `transmit`/`receive`; a lost race drops the frame.
        let _ = self.tx.try_send(p);
        r
    }
}

impl<const RX: usize, const TX: usize> Driver for NetDevice<'_, RX, TX> {
    type RxToken<'a>
        = NetRx
    where
        Self: 'a;
    type TxToken<'a>
        = NetTx<'a, TX>
    where
        Self: 'a;

    fn receive(&mut self, cx: &mut Context) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        if self.bridge.rx.poll_ready_to_receive(cx).is_pending()
            || self.bridge.tx.poll_ready_to_send(cx).is_pending()
        {
            return None;
        }
        let packet = self.bridge.rx.try_receive().ok()?;
        Some((
            NetRx { packet },
            NetTx {
                tx: &self.bridge.tx,
            },
        ))
    }

    fn transmit(&mut self, cx: &mut Context) -> Option<Self::TxToken<'_>> {
        match self.bridge.tx.poll_ready_to_send(cx) {
            Poll::Ready(()) => Some(NetTx {
                tx: &self.bridge.tx,
            }),
            Poll::Pending => None,
        }
    }

    fn link_state(&mut self, cx: &mut Context) -> LinkState {
        self.bridge.link_waker.register(cx.waker());
        if self.bridge.link_up.load(Ordering::Acquire) {
            LinkState::Up
        } else {
            LinkState::Down
        }
    }

    fn capabilities(&self) -> Capabilities {
        let mut c = Capabilities::default();
        c.max_transmission_unit = MTU;
        c
    }

    fn hardware_address(&self) -> HardwareAddress {
        HardwareAddress::Ethernet(self.bridge.mac.lock(Cell::get))
    }
}

#[cfg(test)]
mod tests {
    use embassy_futures::block_on;
    use embassy_futures::select::{Either, select};
    use embassy_time::Timer;

    use super::*;

    #[test]
    fn gate_holds_data_away_from_the_ap() {
        let net: NetBridge<2, 2> = NetBridge::new();
        let gate = TxGate::new();
        let frame = |b: u8| Packet::from_slice(&[b; 14]).unwrap();
        let next = |ms| {
            block_on(async {
                match select(net.next_tx_through(&gate), Timer::after_millis(ms)).await {
                    Either::First(p) => Some(p[0]),
                    Either::Second(()) => None,
                }
            })
        };
        // not joined: nothing held
        net.tx.try_send(frame(1)).unwrap();
        assert_eq!(next(5), Some(1));
        gate.home(Some(6));
        gate.scanning(true);
        net.tx.try_send(frame(2)).unwrap();
        assert_eq!(next(5), None, "held while scanning");
        gate.scanning(false);
        gate.tuned(11);
        assert!(gate.held());
        assert_eq!(next(5), None, "held on another channel");
        gate.tuned(6);
        assert_eq!(next(5), Some(2), "the held frame, still queued");
        // left the AP: nothing held
        gate.scanning(true);
        gate.home(None);
        assert!(!gate.held());
    }
}
