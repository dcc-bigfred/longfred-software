//! Bridge between the dongle runner and `embassy-net`: an
//! [`embassy_net_driver::Driver`] over two packet channels (Ethernet
//! frames, ≤ 1514 bytes), link state and MAC address.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};

use embassy_net_driver::{Capabilities, Driver, HardwareAddress, LinkState, RxToken, TxToken};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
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
