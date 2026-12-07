//! Shared run-time state between the dongle I/O loops (USB pipes, owned by
//! the dongle task) and the station logic ([`crate::station`], driven by the
//! Wi-Fi connection task). Put one [`Shared`] in a `static`.
//!
//! - Requests: [`Shared::request`] encodes the command, hands it to the I/O
//!   loop ([`Shared::next_cmd`]) and waits for the matching confirmation,
//!   which the message-endpoint loop routes back ([`Shared::on_msg_transfer`]).
//!   Everything else from the firmware is an indication ([`Ind`]).
//! - Data: the data-endpoint loop feeds [`DataSink`] (IP frames to the
//!   [`NetBridge`], EAPOL to the station); [`Shared::next_data_tx`] produces the
//!   next USB frame to send (EAPOL first).

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use embassy_futures::select::{Either3, select3};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex as Cs;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};

use crate::data::{self, RxInfo, TxMeta};
use crate::dongle::Dongle;
use crate::frame::{CMD_BUF_MAX, RxPacket, RxSplit, encode_cmd};
use crate::net::NetBridge;
use crate::rx_path::RxSink;

/// Largest indication kept (an `SM_CONNECT_IND` is 852 bytes).
pub const IND_MAX: usize = 1024;
/// Largest confirmation kept.
pub const CFM_MAX: usize = 128;
/// `RWNX_80211_CMD_TIMEOUT_MS`.
pub const CMD_TIMEOUT: Duration = Duration::from_millis(4000);
/// How long the message loop waits for the station to take an indication.
pub const IND_WAIT: Duration = Duration::from_millis(200);
/// Indications the station acts on; everything else is only traced.
const STATION_INDS: [u16; 6] = [
    crate::msg_ids::MM_RSSI_STATUS_IND,
    crate::msg_ids::SCANU_RESULT_IND,
    crate::msg_ids::SCANU_START_CFM,
    crate::msg_ids::SM_CONNECT_IND,
    crate::msg_ids::SM_DISCONNECT_IND,
    crate::msg_ids::SM_EXTERNAL_AUTH_REQUIRED_IND,
];
/// Encoded command frame.
pub type CmdFrame = heapless::Vec<u8, CMD_BUF_MAX>;

/// Firmware message that is not an awaited confirmation.
#[derive(Clone, Debug)]
pub struct Ind {
    pub id: u16,
    pub params: heapless::Vec<u8, IND_MAX>,
}

/// Request failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The dongle is not up.
    NotReady,
    /// No confirmation in [`CMD_TIMEOUT`].
    Timeout,
    /// Command larger than the dongle buffer.
    TooLarge,
}

const AWAIT_VALID: u32 = 1 << 16;
const ASSOC_VALID: u32 = 1 << 31;
/// `vif` holds `index + 1`; 0 = no interface (all-zero `Shared` → `.bss`).
const NO_VIF: u32 = 0;
/// Largest EAPOL frame kept (Ethernet header + key frame; ours ≤ ~200 B).
pub const EAPOL_MAX: usize = 512;
/// EAPOL Ethernet frame.
pub type EapolFrame = heapless::Vec<u8, EAPOL_MAX>;
/// 802.11 management frame received in AP mode (association requests of
/// phones carry ~200–300 B of elements).
pub type MgmtFrame = heapless::Vec<u8, 512>;
/// Encoded USB frame queued by the AP (management frames).
pub type RawFrame = heapless::Vec<u8, 640>;
/// Soft-AP clients (plan: phone or laptop for provisioning).
pub const AP_MAX_CLIENTS: usize = 2;

/// One associated client of the Soft-AP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApClient {
    pub used: bool,
    pub mac: [u8; 6],
    pub sta_idx: u8,
}

/// Soft-AP addressing for the data path (all-zero = AP off).
#[derive(Clone, Copy, Debug, Default)]
struct ApTable {
    active: bool,
    vif: u8,
    /// Broadcast / multicast station (`apm_start_cfm.bcmc_idx`).
    bcmc: u8,
    clients: [ApClient; AP_MAX_CLIENTS],
}

impl ApTable {
    const fn new() -> Self {
        Self {
            active: false,
            vif: 0,
            bcmc: 0,
            clients: [ApClient {
                used: false,
                mac: [0; 6],
                sta_idx: 0,
            }; AP_MAX_CLIENTS],
        }
    }
}

/// State shared by the I/O loops and the station.
pub struct Shared {
    req: Mutex<Cs, ()>,
    ready: AtomicBool,
    awaiting: AtomicU32,
    cfm: Signal<Cs, heapless::Vec<u8, CFM_MAX>>,
    cmd_out: Channel<Cs, CmdFrame, 1>,
    pub(crate) ind: Channel<Cs, Ind, 4>,
    pub(crate) eapol_rx: Channel<Cs, EapolFrame, 2>,
    eapol_tx: Channel<Cs, EapolFrame, 2>,
    pub(crate) tx_cfm: Signal<Cs, u32>,
    cfm_index: AtomicU8,
    /// `ASSOC_VALID | vif << 8 | ap station index`.
    assoc: AtomicU32,
    vif: AtomicU32,
    mac: Mutex<Cs, [u8; 6]>,
    ap: BlockingMutex<Cs, RefCell<ApTable>>,
    pub(crate) mgmt_rx: Channel<Cs, MgmtFrame, 2>,
    raw_tx: Channel<Cs, RawFrame, 2>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            req: Mutex::new(()),
            ready: AtomicBool::new(false),
            awaiting: AtomicU32::new(0),
            cfm: Signal::new(),
            cmd_out: Channel::new(),
            ind: Channel::new(),
            eapol_rx: Channel::new(),
            eapol_tx: Channel::new(),
            tx_cfm: Signal::new(),
            cfm_index: AtomicU8::new(0),
            assoc: AtomicU32::new(0),
            vif: AtomicU32::new(NO_VIF),
            mac: Mutex::new([0; 6]),
            ap: BlockingMutex::new(RefCell::new(ApTable::new())),
            mgmt_rx: Channel::new(),
            raw_tx: Channel::new(),
        }
    }

    // ---- dongle task side -------------------------------------------------

    /// Dongle brought up (`vif` from `MM_ADD_IF`) or gone (`None`).
    pub async fn set_ready(&self, up: Option<(u8, [u8; 6])>) {
        if let Some((vif, mac)) = up {
            *self.mac.lock().await = mac;
            self.vif.store(u32::from(vif) + 1, Ordering::Release);
            self.ready.store(true, Ordering::Release);
            return;
        }
        self.ready.store(false, Ordering::Release);
        self.vif.store(NO_VIF, Ordering::Release);
        self.assoc.store(0, Ordering::Release);
        self.ap.lock(|t| *t.borrow_mut() = ApTable::new());
        self.cmd_out.clear();
        self.eapol_tx.clear();
        self.raw_tx.clear();
        self.mgmt_rx.clear();
        // Fail a pending request at once.
        if self.awaiting.swap(0, Ordering::AcqRel) & AWAIT_VALID != 0 {
            self.cfm.signal(heapless::Vec::new());
        }
        let _ = self.ind.try_send(Ind {
            id: crate::msg_ids::SM_DISCONNECT_IND,
            params: heapless::Vec::from_slice(&[0, 0, 0, 0, 0, 0]).unwrap_or_default(),
        });
    }

    /// Next command frame for the message bulk-OUT endpoint.
    pub async fn next_cmd(&self) -> CmdFrame {
        self.cmd_out.receive().await
    }

    /// A bulk-IN transfer of the message endpoint. Waits (up to
    /// [`IND_WAIT`]) when the station is behind on indications, so the USB
    /// side NAKs instead of dropping scan results.
    pub async fn on_msg_transfer(&self, transfer: &[u8]) {
        for pkt in RxSplit::new(transfer) {
            if let RxPacket::Msg(m) = pkt
                && let Some(ind) = self.route(m.id, m.params)
                && with_timeout(IND_WAIT, self.ind.send(ind)).await.is_err()
            {
                log::warn!("aic: indication {:#06x} dropped (station busy)", m.id);
            }
        }
    }

    /// Confirmation → waiting request; wanted indication → returned.
    fn route(&self, id: u16, params: &[u8]) -> Option<Ind> {
        let want = self.awaiting.load(Ordering::Acquire);
        if want & AWAIT_VALID != 0 && want & 0xFFFF == u32::from(id) {
            self.awaiting.store(0, Ordering::Release);
            let mut v = heapless::Vec::new();
            let _ = v.extend_from_slice(&params[..params.len().min(CFM_MAX)]);
            self.cfm.signal(v);
            return None;
        }
        if !STATION_INDS.contains(&id) {
            log::trace!("aic: message {id:#06x} ({} B) ignored", params.len());
            return None;
        }
        let mut p = heapless::Vec::new();
        let _ = p.extend_from_slice(&params[..params.len().min(IND_MAX)]);
        Some(Ind { id, params: p })
    }

    /// Message seen on the data endpoint (no waiting possible there).
    fn on_msg(&self, id: u16, params: &[u8]) {
        if let Some(ind) = self.route(id, params)
            && self.ind.try_send(ind).is_err()
        {
            log::warn!("aic: indication {id:#06x} dropped (queue full)");
        }
    }

    /// Sink for [`crate::rx_path::RxPath::on_transfer`] on the data endpoint.
    #[must_use]
    pub fn data_sink<'a, const RX: usize, const TX: usize>(
        &'a self,
        net: &'a NetBridge<RX, TX>,
    ) -> DataSink<'a, RX, TX> {
        DataSink { shared: self, net }
    }

    /// Next frame for the data bulk-OUT endpoint (EAPOL before IP traffic);
    /// returns its length in `out`. IP frames before association are dropped.
    pub async fn next_data_tx<const RX: usize, const TX: usize>(
        &self,
        net: &NetBridge<RX, TX>,
        out: &mut [u8],
    ) -> usize {
        loop {
            let n = match select3(
                self.raw_tx.receive(),
                self.eapol_tx.receive(),
                net.next_tx(),
            )
            .await
            {
                Either3::First(raw) => {
                    let n = raw.len().min(out.len());
                    out[..n].copy_from_slice(&raw[..n]);
                    Some(n)
                }
                Either3::Second(p) => self.encode_data(&p, true, out),
                Either3::Third(p) => self.encode_data(&p, false, out),
            };
            if let Some(n) = n {
                return n;
            }
        }
    }

    /// `None` = not associated / unknown client (frame dropped) or frame
    /// too large.
    fn encode_data(&self, eth: &[u8], eapol: bool, out: &mut [u8]) -> Option<usize> {
        let tid = if eapol { 7 } else { 0 };
        let ap = self.ap.lock(|t| *t.borrow());
        if ap.active {
            let da: [u8; 6] = eth.get(..6)?.try_into().ok()?;
            let sta_idx = if da[0] & 1 != 0 {
                ap.bcmc
            } else {
                ap.clients.iter().find(|c| c.used && c.mac == da)?.sta_idx
            };
            let meta = TxMeta {
                vif_idx: ap.vif,
                sta_idx,
                tid,
                cfm_index: self.cfm_index.load(Ordering::Acquire),
            };
            return data::encode_tx(eth, &meta, out);
        }
        let a = self.assoc.load(Ordering::Acquire);
        if a & ASSOC_VALID == 0 {
            return None;
        }
        let meta = TxMeta {
            vif_idx: ((a >> 8) & 0xFF) as u8,
            sta_idx: (a & 0xFF) as u8,
            tid,
            cfm_index: self.cfm_index.load(Ordering::Acquire),
        };
        data::encode_tx(eth, &meta, out)
    }

    // ---- station side -----------------------------------------------------

    /// VIF of the station interface.
    #[must_use]
    pub fn vif(&self) -> Option<u8> {
        let v = self.vif.load(Ordering::Acquire);
        (v != NO_VIF).then(|| ((v - 1) & 0xFF) as u8)
    }

    /// MAC of the dongle.
    pub async fn mac(&self) -> [u8; 6] {
        *self.mac.lock().await
    }

    pub(crate) fn set_assoc(&self, vif: u8, ap_idx: u8) {
        self.assoc.store(
            ASSOC_VALID | u32::from(vif) << 8 | u32::from(ap_idx),
            Ordering::Release,
        );
    }

    pub(crate) fn clear_assoc(&self) {
        self.assoc.store(0, Ordering::Release);
    }

    /// Queue an EAPOL Ethernet frame; returns the TX confirmation index used.
    pub(crate) async fn send_eapol(&self, eth: &[u8]) -> u8 {
        let idx = self
            .cfm_index
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if let Ok(p) = EapolFrame::from_slice(eth) {
            self.tx_cfm.reset();
            self.eapol_tx.send(p).await;
        }
        idx
    }

    /// Soft-AP started on `vif` (`bcmc` from `APM_START_CFM`) or stopped.
    pub(crate) fn set_ap(&self, up: Option<(u8, u8)>) {
        self.ap.lock(|t| {
            let mut t = t.borrow_mut();
            *t = ApTable::new();
            if let Some((vif, bcmc)) = up {
                t.active = true;
                t.vif = vif;
                t.bcmc = bcmc;
            }
        });
        self.mgmt_rx.clear();
    }

    /// `true` while the Soft-AP runs.
    #[must_use]
    pub fn ap_active(&self) -> bool {
        self.ap.lock(|t| t.borrow().active)
    }

    /// Add or remove (`sta_idx` = `None`) a client; `false` when full.
    pub(crate) fn set_ap_client(&self, mac: [u8; 6], sta_idx: Option<u8>) -> bool {
        self.ap.lock(|t| {
            let mut t = t.borrow_mut();
            for c in &mut t.clients {
                if c.used && c.mac == mac {
                    *c = ApClient::default();
                }
            }
            let Some(sta_idx) = sta_idx else {
                return true;
            };
            match t.clients.iter_mut().find(|c| !c.used) {
                Some(c) => {
                    *c = ApClient {
                        used: true,
                        mac,
                        sta_idx,
                    };
                    true
                }
                None => false,
            }
        })
    }

    /// Clients currently in the table.
    #[must_use]
    pub fn ap_clients(&self) -> [ApClient; AP_MAX_CLIENTS] {
        self.ap.lock(|t| t.borrow().clients)
    }

    /// Queue an encoded management frame (AP SME replies).
    pub(crate) async fn send_raw(&self, frame: &[u8]) {
        if let Ok(f) = RawFrame::from_slice(frame) {
            self.raw_tx.send(f).await;
        }
    }

    /// Next TX confirmation index (frames that ask for one).
    pub(crate) fn next_cfm_index(&self) -> u8 {
        let idx = self
            .cfm_index
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        self.tx_cfm.reset();
        idx
    }

    /// Send a command and wait for its confirmation (copied into `out`).
    ///
    /// # Errors
    /// [`RequestError`].
    pub async fn request(
        &self,
        id: u16,
        dest: u16,
        params: &[u8],
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, RequestError> {
        let _guard = self.req.lock().await;
        if !self.ready.load(Ordering::Acquire) {
            return Err(RequestError::NotReady);
        }
        let mut frame = CmdFrame::new();
        let _ = frame.resize(CMD_BUF_MAX, 0);
        let n = encode_cmd(id, dest, params, &mut frame).ok_or(RequestError::TooLarge)?;
        frame.truncate(n);
        self.cfm.reset();
        self.awaiting
            .store(AWAIT_VALID | u32::from(cfm), Ordering::Release);
        self.cmd_out.send(frame).await;
        let got = with_timeout(CMD_TIMEOUT, self.cfm.wait()).await;
        self.awaiting.store(0, Ordering::Release);
        let p = got.map_err(|_| RequestError::Timeout)?;
        if !self.ready.load(Ordering::Acquire) {
            return Err(RequestError::NotReady);
        }
        let n = p.len().min(out.len());
        out[..n].copy_from_slice(&p[..n]);
        Ok(n)
    }
}

impl Dongle for &Shared {
    type Error = RequestError;

    async fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, Self::Error> {
        Shared::request(self, id, dest, params, cfm, out).await
    }
}

/// [`RxSink`] of the data endpoint.
pub struct DataSink<'a, const RX: usize, const TX: usize> {
    shared: &'a Shared,
    net: &'a NetBridge<RX, TX>,
}

impl<const RX: usize, const TX: usize> RxSink for DataSink<'_, RX, TX> {
    fn ethernet(&mut self, frame: &[u8]) {
        let _ = self.net.deliver(frame);
    }

    fn eapol(&mut self, frame: &[u8]) {
        if let Ok(p) = EapolFrame::from_slice(frame)
            && self.shared.eapol_rx.try_send(p).is_err()
        {
            log::warn!("aic: EAPOL frame dropped");
        }
    }

    fn tx_cfm(&mut self, index: u32) {
        self.shared.tx_cfm.signal(index);
    }

    fn message(&mut self, id: u16, params: &[u8]) {
        self.shared.on_msg(id, params);
    }

    fn management(&mut self, _info: &RxInfo, frame: &[u8]) {
        // Station: Authentication frames of an external (SAE) authentication.
        let auth = frame.first() == Some(&0xB0);
        if self.shared.ap_active() || auth {
            if let Ok(f) = MgmtFrame::from_slice(frame)
                && self.shared.mgmt_rx.try_send(f).is_err()
            {
                log::debug!("aic: AP management frame dropped (queue full)");
            }
            return;
        }
        log::debug!(
            "aic: management frame {:#04x} ({} B)",
            frame.first().copied().unwrap_or(0),
            frame.len()
        );
    }
}
