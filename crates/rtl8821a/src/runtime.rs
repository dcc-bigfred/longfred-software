//! Runtime of an RTL8811AU / RTL8821AU after bring-up (plan v1b WR3):
//! the dongle task runs [`serve`] (register commands and the 2 s watchdog on
//! endpoint 0, bulk IN, bulk OUT), the Wi-Fi task drives the shared SME
//! ([`longfred_80211::sme`]) through [`RadioHandle`] over [`Shared`].
//!
//! What mac80211 + rtw88 do around the SME, for one station interface
//! (port 0, `mac_id` 0):
//!
//! - channel: `rtw_set_channel` (channel, TX power; calibration before the
//!   next transmission when not scanning, `mgd_prepare_tx`);
//! - scan: receive filter for all beacons, DIG at maximum coverage;
//! - join: BSSID filter, IQK when due; associated: network type, AID,
//!   `RA_INFO` (+ media status), data path up; leave: the reverse;
//! - watchdog (2 s, not while scanning): DIG / CCK PD, `RSSI_INFO`,
//!   `RA_INFO` every 4th round, power tracking (TX power again, IQK);
//! - data: Ethernet ↔ 802.11 (quality-of-service data with a WMM AP, WR7) to / from the AP, RSSI
//!   average of the AP's frames (EWMA 1/16), C2H rate reports;
//! - security (WR4, `rtw_ops_set_key` + mac80211): keys in the CAM, TX with
//!   a host CCMP header (`GENERATE_IV`) and hardware encryption, protected
//!   management frames in software (`SW_MGMT_TX`), RX decrypted by the
//!   hardware or in software, replay check, EAPOL to the SME, data to the
//!   stack only after the port is open.
//! - power save (WR7, [`crate::ps`]): reserved pages on association; LPS
//!   from the watchdog while allowed ([`RadioHandle::power_save`]) and the
//!   link is quiet, left at every round and before any command.
//! - off the AP's channel (mac80211 `offchannel.c`): station data held
//!   while scanning or tuned elsewhere ([`TxGate`]); the SME sends the
//!   Null frames around it (`sme::scan_away` / `sme::return_to`).

use core::cell::{Cell, RefCell};
use longfred_80211::brief::Brief;

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};
use longfred_80211::data::{
    Amsdu, ethernet_to_data, ethernet_to_data_from_ds, ethernet_to_qos_data, parse_data,
    snap_to_ethernet,
};
use longfred_80211::keys::{RxPn, StaKeys, add_ccmp_header, data_tid, open, sta_rx_key, unprotect};
use longfred_80211::net::{NetBridge, TxGate};
use longfred_80211::phy::{PhyCaps, Width};
use longfred_80211::rxq::Released;
use longfred_80211::sme::{
    Bss, ETHERTYPE_EAPOL, EapolFrame, Key, MGMT_MAX, MgmtFrame, Radio, Received,
};
use longfred_80211::softap::{ApKey, ApRadio};
use longfred_wpa::ccmp;

use crate::calib;
use crate::dig::Dig;
use crate::h2c::{self, HtPhy, Mailbox};
use crate::hci::RegIo;
use crate::mac_init::fifo_conf;
use crate::phy::{self, Band, Bw, PhyEfuse};
use crate::ps;
use crate::pwrtrack::PwrTrack;
use crate::sec;
use crate::sta::{self, MAC_ID};
use crate::trx::{self, Rx, RxIter, TX_DESC_LEN, TxInfo, qsel, rate};
use crate::txpower::TxPower;
use longfred_80211::rxq::RxReorder;

type M = CriticalSectionRawMutex;

/// Bulk-IN transfer size (RX aggregation off: one MPDU per transfer).
pub const RX_TRANSFER: usize = 4096;
/// Watchdog period (`RTW_WATCH_DOG_DELAY_TIME`).
pub const WATCHDOG: Duration = Duration::from_secs(2);
/// Command answer timeout on the SME side.
const CMD_TIMEOUT: Duration = Duration::from_secs(3);

const REG_RXDMA_AGG_PG_TH: u16 = 0x0280;
const REG_TXDMA_PQ_MAP: u16 = 0x010C;
const BIT_RXDMA_AGG_EN: u8 = 1 << 2;

/// State after bring-up (from the board's power-on chain).
#[derive(Clone, Debug)]
pub struct Up {
    pub mac: [u8; 6],
    pub btcoex: bool,
    pub phy: PhyEfuse,
    pub txpwr: TxPower,
    pub bulkout: u8,
    /// Channel set at bring-up (2.4 GHz).
    pub channel: u8,
}

/// Command from the SME to the dongle task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    Channel(u8),
    ScanMode(bool),
    Join {
        channel: u8,
        center: u8,
        /// `RTW_CHANNEL_WIDTH_*`.
        bw: u8,
        bssid: [u8; 6],
    },
    Associated {
        bssid: [u8; 6],
        aid: u16,
        rates: u16,
        g5: bool,
        ht: Option<HtPhy>,
        qos: bool,
    },
    /// Block Ack receive session of a TID on / off.
    RxBa {
        tid: u8,
        on: bool,
    },
    Leave,
    SetKey(Key),
    PortOpen,
    /// AP mode on a channel; the beacon is in [`Shared`].
    StartAp(u8),
    AddSta {
        mac: [u8; 6],
        rates: u16,
    },
    RemoveSta([u8; 6]),
    ApKey(ApKey),
    ApPort([u8; 6]),
    /// Leisure power save allowed (entered when the link is quiet).
    PowerSave(bool),
}

/// How a queued outgoing frame is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Out {
    /// Management frame as is.
    Mgmt,
    /// Management frame, CCMP in software with the pairwise key.
    MgmtProtected,
    /// EAPOL Ethernet frame as data (hardware CCMP when `protect`).
    Eapol { protect: bool },
}

/// Shared between the dongle task and the Wi-Fi task; put it in a `static`.
pub struct Shared {
    cmd: Channel<M, Cmd, 1>,
    done: Signal<M, bool>,
    mgmt_rx: Channel<M, (MgmtFrame, i8), 6>,
    eapol_rx: Channel<M, EapolFrame, 2>,
    out: Channel<M, (MgmtFrame, Out), 2>,
    /// Signalled when a queued EAPOL frame went out (keys follow message 4).
    sent: Signal<M, ()>,
    mac: Mutex<M, Cell<Option<[u8; 6]>>>,
    /// AP beacon template and its download handshake (control → transmit).
    beacon: Mutex<M, RefCell<MgmtFrame>>,
    bcn_go: Signal<M, ()>,
    bcn_done: Signal<M, ()>,
    /// Station data frames (TX, RX) since the last watchdog round.
    traffic: Mutex<M, Cell<(u32, u32)>>,
    /// Block Ack reordering (control: sessions; receive: frames, timers).
    rq: Mutex<M, RefCell<RxReorder>>,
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
            cmd: Channel::new(),
            done: Signal::new(),
            mgmt_rx: Channel::new(),
            eapol_rx: Channel::new(),
            out: Channel::new(),
            sent: Signal::new(),
            mac: Mutex::new(Cell::new(None)),
            beacon: Mutex::new(RefCell::new(MgmtFrame::new())),
            bcn_go: Signal::new(),
            bcn_done: Signal::new(),
            traffic: Mutex::new(Cell::new((0, 0))),
            rq: Mutex::new(RefCell::new(RxReorder::new())),
        }
    }

    fn count(&self, tx: bool) {
        self.traffic.lock(|c| {
            let (t, r) = c.get();
            c.set(if tx {
                (t.saturating_add(1), r)
            } else {
                (t, r.saturating_add(1))
            });
        });
    }

    /// Own MAC while a dongle is up.
    #[must_use]
    pub fn mac(&self) -> Option<[u8; 6]> {
        self.mac.lock(Cell::get)
    }

    /// SME side; `None` while no dongle is up.
    #[must_use]
    pub fn radio(&self) -> Option<RadioHandle<'_>> {
        Some(RadioHandle {
            s: self,
            mac: self.mac()?,
        })
    }
}

/// Radio failure seen by the SME.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioError {
    /// Dongle gone or not answering.
    Down,
    /// The dongle task could not carry out the command (I/O).
    Failed,
}

/// [`Radio`] over [`Shared`].
pub struct RadioHandle<'a> {
    s: &'a Shared,
    mac: [u8; 6],
}

impl RadioHandle<'_> {
    /// Allow leisure power save (the dongle sleeps between beacons when
    /// the link is quiet; downlink waits up to a beacon interval) or forbid
    /// it (left at once).
    ///
    /// # Errors
    /// [`RadioError`].
    pub async fn power_save(&mut self, allowed: bool) -> Result<(), RadioError> {
        self.command(Cmd::PowerSave(allowed)).await
    }

    async fn queue(&self, frame: &[u8], how: Out) -> Result<(), RadioError> {
        let f = MgmtFrame::from_slice(frame).map_err(|_| RadioError::Failed)?;
        with_timeout(CMD_TIMEOUT, self.s.out.send((f, how)))
            .await
            .map_err(|_| RadioError::Down)
    }

    async fn command(&self, c: Cmd) -> Result<(), RadioError> {
        if self.s.mac().is_none() {
            return Err(RadioError::Down);
        }
        self.s.done.reset();
        let run = async {
            self.s.cmd.send(c).await;
            self.s.done.wait().await
        };
        match with_timeout(CMD_TIMEOUT, run).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(RadioError::Failed),
            Err(_) => Err(RadioError::Down),
        }
    }
}

impl Radio for RadioHandle<'_> {
    type Error = RadioError;

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    async fn set_channel(&mut self, ch: u8) -> Result<(), RadioError> {
        self.command(Cmd::Channel(ch)).await
    }

    async fn scan_mode(&mut self, on: bool) -> Result<(), RadioError> {
        self.command(Cmd::ScanMode(on)).await
    }

    async fn tx_mgmt(&mut self, frame: &[u8]) -> Result<(), RadioError> {
        self.queue(frame, Out::Mgmt).await
    }

    async fn tx_mgmt_protected(&mut self, frame: &[u8]) -> Result<(), RadioError> {
        self.queue(frame, Out::MgmtProtected).await
    }

    async fn rx_mgmt(&mut self) -> Result<(MgmtFrame, i8), RadioError> {
        Ok(self.s.mgmt_rx.receive().await)
    }

    async fn tx_eapol(&mut self, eth: &[u8], protect: bool) -> Result<(), RadioError> {
        self.s.sent.reset();
        self.queue(eth, Out::Eapol { protect }).await?;
        with_timeout(CMD_TIMEOUT, self.s.sent.wait())
            .await
            .map_err(|_| RadioError::Down)
    }

    async fn rx_eapol(&mut self) -> Result<EapolFrame, RadioError> {
        Ok(self.s.eapol_rx.receive().await)
    }

    async fn rx(&mut self) -> Result<Received, RadioError> {
        Ok(
            match select(self.s.mgmt_rx.receive(), self.s.eapol_rx.receive()).await {
                Either::First((f, r)) => Received::Mgmt(f, r),
                Either::Second(e) => Received::Eapol(e),
            },
        )
    }

    async fn set_key(&mut self, key: &Key) -> Result<(), RadioError> {
        self.command(Cmd::SetKey(*key)).await
    }

    async fn port_open(&mut self) -> Result<(), RadioError> {
        self.command(Cmd::PortOpen).await
    }

    async fn join(&mut self, bss: &Bss) -> Result<(), RadioError> {
        self.s.mgmt_rx.clear();
        self.s.eapol_rx.clear();
        let c = bss.chandef(Some(&sta::PHY_CAPS));
        self.command(Cmd::Join {
            channel: bss.channel,
            center: c.center,
            bw: width_code(c.width),
            bssid: bss.bssid,
        })
        .await
    }

    async fn associated(&mut self, bss: &Bss, aid: u16) -> Result<(), RadioError> {
        let c = bss.chandef(Some(&sta::PHY_CAPS));
        let p = &bss.phy;
        let ht = (c.width != Width::NoHt).then(|| {
            let ht_cap = p.ht_cap.unwrap_or(0);
            let vht = p.vht_cap.filter(|_| bss.is_5g());
            let bw = width_code(c.width);
            HtPhy {
                ht_mcs: p.ht_mcs,
                vht_map: vht.map(|_| p.vht_map),
                bw,
                // Short GI of the AP for the width (HT 20 / 40, VHT 80).
                sgi: match bw {
                    0 => ht_cap & 1 << 5 != 0,
                    1 => ht_cap & 1 << 6 != 0,
                    _ => vht.is_some_and(|v| v & 1 << 5 != 0),
                },
                ldpc: vht.map_or(ht_cap & 1 != 0, |v| v & 1 << 4 != 0),
            }
        });
        self.command(Cmd::Associated {
            bssid: bss.bssid,
            aid,
            rates: bss.rates,
            g5: bss.is_5g(),
            ht,
            qos: p.wmm,
        })
        .await
    }

    fn phy_caps(&self) -> Option<PhyCaps> {
        Some(sta::PHY_CAPS)
    }

    async fn rx_ba(&mut self, tid: u8, start: Option<(u16, u16)>) -> Result<(), RadioError> {
        self.command(Cmd::RxBa {
            tid,
            on: start.is_some(),
        })
        .await
    }

    async fn leave(&mut self) -> Result<(), RadioError> {
        self.command(Cmd::Leave).await
    }
}

impl ApRadio for RadioHandle<'_> {
    type Error = RadioError;

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    async fn start_ap(&mut self, channel: u8, beacon: &[u8]) -> Result<(), RadioError> {
        let b = MgmtFrame::from_slice(beacon).map_err(|_| RadioError::Failed)?;
        self.s.beacon.lock(|c| *c.borrow_mut() = b);
        self.command(Cmd::StartAp(channel)).await
    }

    async fn tx_mgmt(&mut self, frame: &[u8]) -> Result<(), RadioError> {
        self.queue(frame, Out::Mgmt).await
    }

    async fn tx_eapol(&mut self, eth: &[u8]) -> Result<(), RadioError> {
        self.s.sent.reset();
        self.queue(eth, Out::Eapol { protect: false }).await?;
        with_timeout(CMD_TIMEOUT, self.s.sent.wait())
            .await
            .map_err(|_| RadioError::Down)
    }

    async fn rx(&mut self) -> Result<Received, RadioError> {
        Radio::rx(self).await
    }

    async fn add_station(&mut self, mac: [u8; 6], _aid: u16, rates: u16) -> Result<(), RadioError> {
        self.command(Cmd::AddSta { mac, rates }).await
    }

    async fn remove_station(&mut self, mac: [u8; 6]) -> Result<(), RadioError> {
        self.command(Cmd::RemoveSta(mac)).await
    }

    async fn set_key(&mut self, key: &ApKey) -> Result<(), RadioError> {
        self.command(Cmd::ApKey(*key)).await
    }

    async fn port_open(&mut self, mac: [u8; 6]) -> Result<(), RadioError> {
        self.command(Cmd::ApPort(mac)).await
    }
}

/// Bulk IN pipe of the dongle.
#[allow(async_fn_in_trait, reason = "single-threaded embassy executor")]
pub trait BulkIn {
    type Error: core::fmt::Debug;
    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error>;
}

/// Bulk OUT pipes of the dongle, by index in descriptor order.
#[allow(async_fn_in_trait, reason = "single-threaded embassy executor")]
pub trait BulkOut {
    type Error: core::fmt::Debug;
    async fn send(&mut self, ep: usize, data: &[u8]) -> Result<(), Self::Error>;
}

/// Why [`serve`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Register,
    BulkIn,
    BulkOut,
}

/// `RTW_CHANNEL_WIDTH_*` of a channel width.
const fn width_code(w: Width) -> u8 {
    match w {
        Width::NoHt | Width::W20 => 0,
        Width::W40 => 1,
        Width::W80 => 2,
    }
}

/// Association as the data path sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    bssid: [u8; 6],
    rate_id: u8,
    rate: u8,
    /// Controlled port open (data to / from the stack).
    port: bool,
    /// Quality-of-service data (WMM).
    qos: bool,
    /// Width of the data rates and LDPC (TX descriptor).
    bw: u8,
    ldpc: bool,
}

/// A client of the Soft-AP (`mac_id` 1–4, CAM entry `3 + mac_id`).
#[derive(Clone, Copy, Debug)]
struct Peer {
    mac: [u8; 6],
    mac_id: u8,
    rate_id: u8,
    rate: u8,
    tk: Option<[u8; 16]>,
    rx_pn: u64,
    tx_pn: u64,
    port: bool,
}

/// Soft-AP mode state (`None` = station).
#[derive(Debug, Default)]
struct ApState {
    peers: heapless::Vec<Peer, 4>,
    group_pn: u64,
}

impl ApState {
    fn peer(&mut self, mac: &[u8]) -> Option<&mut Peer> {
        self.peers.iter_mut().find(|p| p.mac[..] == *mac)
    }
}

/// Channel, band, power tracking and TX power, retuned together
/// (`rtw_set_channel`).
struct Tuning {
    band: Band,
    ch: u8,
    bw: Bw,
    cch: [u8; 3],
    track: PwrTrack,
    txpwr: TxPower,
}

impl Tuning {
    /// `rtw_set_channel` with `rtw_update_channel`: `primary` channel,
    /// `center` of the width `bw` (`RTW_CHANNEL_WIDTH_*`).
    #[allow(clippy::too_many_arguments, reason = "channel definition and state")]
    async fn tune<I: RegIo>(
        &mut self,
        io: &mut I,
        up: &Up,
        primary: u8,
        center: u8,
        bw: u8,
        scanning: bool,
        g5: &Cell<bool>,
    ) -> Result<(), I::Error> {
        let nb = if primary > 14 { Band::G5 } else { Band::G2 };
        let above = primary > center;
        let (width, sc, cch) = match bw {
            1 => (
                Bw::B40,
                if above {
                    phy::sc::UPPER_20
                } else {
                    phy::sc::LOWER_20
                },
                [primary, center, 0],
            ),
            2 => {
                let near = primary.abs_diff(center) == 2;
                let sc = match (above, near) {
                    (true, true) => phy::sc::UPPER_20,
                    (true, false) => phy::sc::UPMOST_20,
                    (false, true) => phy::sc::LOWER_20,
                    (false, false) => phy::sc::LOWEST_20,
                };
                let c40 = if above { center + 4 } else { center - 4 };
                (Bw::B80, sc, [primary, c40, center])
            }
            _ => (Bw::B20, phy::sc::DONT_CARE, [primary, 0, 0]),
        };
        let center = if bw == 0 { primary } else { center };
        phy::set_channel(io, center, width, sc, up.btcoex, &up.phy).await?;
        if nb != self.band {
            self.band = nb;
            self.track = PwrTrack::new(&up.phy, nb);
        }
        self.ch = center;
        self.bw = width;
        self.cch = cch;
        g5.set(nb == Band::G5);
        self.txpwr.apply(io, nb, width, cch, scanning).await?;
        Ok(())
    }
}

/// Kernel `ewma_rssi` (precision 10, weight 1/16).
fn ewma16(internal: u32, v: u8) -> u32 {
    let val = u32::from(v) << 10;
    if internal == 0 {
        val
    } else {
        ((internal << 4) - internal + val) >> 4
    }
}

/// Runtime until a pipe fails. `net` gets the Ethernet frames, its TX
/// queue is sent while associated.
pub async fn serve<I, BI, BO, const RX: usize, const TX: usize>(
    shared: &Shared,
    io: &mut I,
    rx: &mut BI,
    out: &mut BO,
    net: &NetBridge<RX, TX>,
    up: Up,
) -> End
where
    I: RegIo,
    BI: BulkIn,
    BO: BulkOut,
{
    let link: Cell<Option<Link>> = Cell::new(None);
    let rssi = Cell::new(0u32);
    let tx_rate = Cell::new(rate::R1M);
    let g5 = Cell::new(false);
    let keys = RefCell::new(StaKeys::default());
    // BSSID being joined: its EAPOL may come before `Associated` is done.
    let joined: Cell<Option<[u8; 6]>> = Cell::new(None);
    let ap: RefCell<Option<ApState>> = RefCell::new(None);
    // Station data held while away from the AP's channel.
    let gate = TxGate::new();
    shared.rq.lock(|r| r.borrow_mut().reset());
    net.set_mac(up.mac);
    net.set_link(false);
    shared.mgmt_rx.clear();
    shared.eapol_rx.clear();
    shared.out.clear();
    shared.mac.lock(|m| m.set(Some(up.mac)));
    let end = select3(
        control(
            shared, io, &up, &link, &joined, &rssi, &tx_rate, &g5, &keys, &ap, &gate, net,
        ),
        receive(
            shared, rx, &up.mac, &link, &joined, &rssi, &tx_rate, &keys, &ap, net,
        ),
        transmit(
            shared, out, &link, &g5, &keys, &ap, &gate, up.bulkout, &up.mac, net,
        ),
    )
    .await;
    shared.mac.lock(|m| m.set(None));
    net.set_link(false);
    match end {
        Either3::First(e) | Either3::Second(e) | Either3::Third(e) => e,
    }
}

/// Endpoint-0 side: SME commands and the watchdog.
#[allow(
    clippy::too_many_arguments,
    reason = "task-local state shared by reference"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one command dispatcher, kept together"
)]
async fn control<I: RegIo, const RX: usize, const TX: usize>(
    shared: &Shared,
    io: &mut I,
    up: &Up,
    link: &Cell<Option<Link>>,
    joined: &Cell<Option<[u8; 6]>>,
    rssi: &Cell<u32>,
    tx_rate: &Cell<u8>,
    g5: &Cell<bool>,
    keys: &RefCell<StaKeys>,
    ap: &RefCell<Option<ApState>>,
    gate: &TxGate,
    net: &NetBridge<RX, TX>,
) -> End {
    let mut t = Tuning {
        band: Band::G2,
        ch: up.channel,
        bw: Bw::B20,
        cch: [up.channel, 0, 0],
        track: PwrTrack::new(&up.phy, Band::G2),
        txpwr: up.txpwr.clone(),
    };
    let mut mb = Mailbox::default();
    let mut scanning = false;
    let mut rates = 0u16;
    let mut ht_phy: Option<HtPhy> = None;
    let mut level = 0u8;
    let mut round = 0u32;
    let mut ps_allowed = false;
    let mut lps = false;
    // Station port, receive filter, RX aggregation off (`dynamic_rx_agg`
    // below 1 Mb/s), then DIG from the current gain.
    let init = async {
        sta::port_init(io, &up.mac).await?;
        sec::enable(io).await?;
        io.write16(REG_RXDMA_AGG_PG_TH, 0x0100).await?;
        io.set8(REG_TXDMA_PQ_MAP, BIT_RXDMA_AGG_EN).await?;
        Dig::new(io).await
    };
    let Ok(mut dig) = init.await else {
        return End::Register;
    };
    let mut ticker = Ticker::every(WATCHDOG);
    loop {
        match select(shared.cmd.receive(), ticker.next()).await {
            Either::First(cmd) => {
                let r: Result<(), I::Error> = async {
                    // mac80211 leaves power save around everything it does.
                    if lps && cmd != Cmd::PowerSave(true) {
                        lps = false;
                        lps_leave(&mut mb, io).await?;
                    }
                    match cmd {
                        Cmd::PowerSave(on) => ps_allowed = on,
                        Cmd::Channel(c) => {
                            t.tune(io, up, c, c, 0, scanning, g5).await?;
                            gate.tuned(c);
                        }
                        Cmd::ScanMode(on) => {
                            scanning = on;
                            gate.scanning(on);
                            sta::scan_filter(io, on).await?;
                            if on {
                                dig.scan_start(io).await?;
                            } else {
                                dig.scan_end(io).await?;
                            }
                        }
                        Cmd::Join {
                            channel,
                            center,
                            bw,
                            bssid,
                        } => {
                            // mac80211 tunes to the operating channel before
                            // authenticating (`rtw_set_channel`, not scanning),
                            // then `mgd_prepare_tx` runs the due IQK.
                            if scanning {
                                scanning = false;
                                sta::scan_filter(io, false).await?;
                                dig.scan_end(io).await?;
                            }
                            t.tune(io, up, channel, center, bw, false, g5).await?;
                            gate.home(Some(channel));
                            sta::set_bssid(io, &bssid).await?;
                            joined.set(Some(bssid));
                            let r = calib::do_iqk(io, t.band, t.bw, up.phy.ext_pa_5g).await?;
                            log::debug!("rtl: IQK {r:?}");
                        }
                        Cmd::Associated {
                            bssid,
                            aid,
                            rates: r,
                            g5: five,
                            ht,
                            qos,
                        } => {
                            rates = r;
                            ht_phy = ht;
                            level = 0;
                            rssi.set(0);
                            sta::set_assoc(io, Some(aid)).await?;
                            let ra = h2c::sta_rates(MAC_ID, five, rates, ht.as_ref(), 0, true);
                            send(&mut mb, io, h2c::ra_info(&ra, true)).await?;
                            send(&mut mb, io, h2c::media_status(MAC_ID, true)).await?;
                            // `rtw_tx_data_pkt_info_update`: 11b-only → 11M, else 54M.
                            let top = match &ht {
                                Some(h) => h2c::highest_rate(h),
                                None if !five && rates <= 0xF => rate::R11M,
                                None => rate::R54M,
                            };
                            link.set(Some(Link {
                                bssid,
                                rate_id: ra.rate_id,
                                rate: top,
                                port: false,
                                qos,
                                bw: ra.bw_mode,
                                ldpc: ra.ldpc,
                            }));
                            shared.rq.lock(|r| r.borrow_mut().reset());
                            *keys.borrow_mut() = StaKeys::default();
                            // PS-Poll / Null templates (`rtw_fw_download_rsvd_page`).
                            shared.beacon.lock(|b| {
                                let mut b = b.borrow_mut();
                                b.clear();
                                let _ = b.resize(MGMT_MAX, 0);
                                let n = ps::sta_rsvd_pages(&up.mac, &bssid, aid, five, &mut b);
                                b.truncate(n);
                            });
                            let saved = sta::beacon_download_begin(io).await?;
                            shared.bcn_done.reset();
                            shared.bcn_go.signal(());
                            let _ = with_timeout(CMD_TIMEOUT, shared.bcn_done.wait()).await;
                            let boundary = fifo_conf().rsvd_boundary;
                            if !sta::beacon_download_end(io, saved, boundary, false).await? {
                                log::warn!("rtl: reserved pages not taken (BCN_VALID)");
                            }
                            send(
                                &mut mb,
                                io,
                                h2c::rsvd_page(ps::PAGE_PS_POLL, ps::PAGE_NULL, ps::PAGE_QOS_NULL),
                            )
                            .await?;
                            log::info!("rtl: associated, AID {aid}, rates {rates:#05x}");
                        }
                        Cmd::Leave => {
                            if link.take().is_some() {
                                send(&mut mb, io, h2c::media_status(MAC_ID, false)).await?;
                            }
                            net.set_link(false);
                            joined.set(None);
                            gate.home(None);
                            // DISABLE_KEY for what was installed.
                            let k = core::mem::take(&mut *keys.borrow_mut());
                            if k.tk.is_some() {
                                sec::clear_cam(io, sec::PAIRWISE_ENTRY).await?;
                            }
                            for (i, g) in (0u8..).zip(k.gtk) {
                                if g.is_some() {
                                    sec::clear_cam(io, i).await?;
                                }
                            }
                            sta::set_assoc(io, None).await?;
                            sta::set_bssid(io, &[0; 6]).await?;
                        }
                        Cmd::SetKey(Key::Pairwise(tk)) => {
                            let bssid = link.get().map_or([0; 6], |l| l.bssid);
                            sec::write_cam(io, sec::PAIRWISE_ENTRY, 0, false, &bssid, &tk).await?;
                            keys.borrow_mut().install(&Key::Pairwise(tk));
                        }
                        Cmd::SetKey(Key::Group { index, key, rsc }) => {
                            let i = index & 3;
                            sec::write_cam(io, i, i, true, &[0xFF; 6], &key).await?;
                            keys.borrow_mut()
                                .install(&Key::Group { index: i, key, rsc });
                        }
                        Cmd::RxBa { tid, on } => {
                            shared.rq.lock(|r| {
                                r.borrow_mut()
                                    .set(tid, on, &mut |e| deliver_checked(keys, net, e));
                            });
                        }
                        Cmd::PortOpen => {
                            if let Some(mut l) = link.get() {
                                l.port = true;
                                link.set(Some(l));
                                net.set_link(true);
                            }
                        }
                        Cmd::StartAp(channel) => {
                            // add_interface (AP) → beacon to the reserved page
                            // → beacon queue on → start_ap (calibration).
                            t.tune(io, up, channel, channel, 0, false, g5).await?;
                            sta::ap_port(io, &up.mac).await?;
                            let saved = sta::beacon_download_begin(io).await?;
                            shared.bcn_done.reset();
                            shared.bcn_go.signal(());
                            let _ = with_timeout(CMD_TIMEOUT, shared.bcn_done.wait()).await;
                            let ok = sta::beacon_download_end(
                                io,
                                saved,
                                fifo_conf().rsvd_boundary,
                                true,
                            )
                            .await?;
                            if !ok {
                                log::warn!("rtl: AP beacon not taken (BCN_VALID)");
                            }
                            calib::do_iqk(io, t.band, t.bw, up.phy.ext_pa_5g).await?;
                            *ap.borrow_mut() = Some(ApState::default());
                            net.set_link(true);
                            log::info!("rtl: AP on channel {channel}");
                        }
                        Cmd::AddSta { mac, rates: r } => {
                            let id = {
                                let a = ap.borrow();
                                let used = |i: u8| {
                                    a.as_ref()
                                        .is_some_and(|a| a.peers.iter().any(|p| p.mac_id == i))
                                };
                                (1u8..=4).find(|&i| !used(i))
                            };
                            if let Some(id) = id {
                                let ra = h2c::legacy_rates(id, t.band == Band::G5, r, 0, true);
                                send(&mut mb, io, h2c::ra_info(&ra, true)).await?;
                                send(&mut mb, io, h2c::media_status(id, true)).await?;
                                let top = if t.band == Band::G2 && r <= 0xF {
                                    rate::R11M
                                } else {
                                    rate::R54M
                                };
                                if let Some(a) = ap.borrow_mut().as_mut() {
                                    let _ = a.peers.push(Peer {
                                        mac,
                                        mac_id: id,
                                        rate_id: ra.rate_id,
                                        rate: top,
                                        tk: None,
                                        rx_pn: 0,
                                        tx_pn: 0,
                                        port: false,
                                    });
                                }
                            }
                        }
                        Cmd::RemoveSta(mac) => {
                            let gone = ap.borrow_mut().as_mut().and_then(|a| {
                                let i = a.peers.iter().position(|p| p.mac == mac)?;
                                Some(a.peers.swap_remove(i))
                            });
                            if let Some(p) = gone {
                                send(&mut mb, io, h2c::media_status(p.mac_id, false)).await?;
                                if p.tk.is_some() {
                                    sec::clear_cam(io, 3 + p.mac_id).await?;
                                }
                            }
                        }
                        Cmd::ApKey(ApKey::Pairwise { mac, tk }) => {
                            let id = ap
                                .borrow_mut()
                                .as_mut()
                                .and_then(|a| a.peer(&mac))
                                .map(|p| {
                                    p.tk = Some(tk);
                                    p.mac_id
                                });
                            if let Some(id) = id {
                                sec::write_cam(io, 3 + id, 0, false, &mac, &tk).await?;
                            }
                        }
                        Cmd::ApKey(ApKey::Group { index, key }) => {
                            let i = index & 3;
                            sec::write_cam(io, i, i, true, &[0xFF; 6], &key).await?;
                            keys.borrow_mut().gtk[usize::from(i)] = Some(key);
                        }
                        Cmd::ApPort(mac) => {
                            if let Some(p) = ap.borrow_mut().as_mut().and_then(|a| a.peer(&mac)) {
                                p.port = true;
                            }
                        }
                    }
                    Ok(())
                }
                .await;
                let ok = r.is_ok();
                shared.done.signal(ok);
                if !ok {
                    return End::Register;
                }
            }
            Either::Second(()) => {
                if scanning {
                    continue;
                }
                round = round.wrapping_add(1);
                let linked = link.get().is_some();
                let avg = u8::try_from(rssi.get() >> 10).unwrap_or(u8::MAX);
                let (tx_n, rx_n) = shared.traffic.lock(|c| c.replace((0, 0)));
                let r: Result<(), I::Error> = async {
                    // BB / RF awake for the dynamic mechanisms.
                    if lps {
                        lps = false;
                        lps_leave(&mut mb, io).await?;
                    }
                    dig.step(io, t.band, linked.then_some(avg)).await?;
                    if linked {
                        level = h2c::rssi_level(level, avg);
                        send(&mut mb, io, h2c::rssi_info(MAC_ID, avg, false)).await?;
                        if round.is_multiple_of(4) {
                            let ra = h2c::sta_rates(
                                MAC_ID,
                                t.band == Band::G5,
                                rates,
                                ht_phy.as_ref(),
                                level,
                                false,
                            );
                            send(&mut mb, io, h2c::ra_info(&ra, false)).await?;
                        }
                    }
                    let tr = t.track.step(io, &mut t.txpwr, t.ch, tx_rate.get()).await?;
                    if tr.tx_power {
                        t.txpwr
                            .apply(io, t.band, Bw::B20, [t.ch, 0, 0], false)
                            .await?;
                    }
                    if tr.iqk {
                        calib::do_iqk(io, t.band, t.bw, up.phy.ext_pa_5g).await?;
                    }
                    let quiet = tx_n <= ps::LPS_THRESHOLD && rx_n <= ps::LPS_THRESHOLD;
                    let station = link.get().is_some_and(|l| l.port) && ap.borrow().is_none();
                    if ps_allowed && quiet && station {
                        send(&mut mb, io, h2c::set_pwr_mode(true)).await?;
                        lps = true;
                    }
                    Ok(())
                }
                .await;
                if r.is_err() {
                    return End::Register;
                }
            }
        }
    }
}

/// `rtw_leave_lps_core`: active mode, then wait for the firmware's Null.
async fn lps_leave<I: RegIo>(mb: &mut Mailbox, io: &mut I) -> Result<(), I::Error> {
    send(mb, io, h2c::set_pwr_mode(false)).await?;
    if !ps::leave_check(io).await? {
        log::warn!("rtl: firmware did not leave LPS");
    }
    Ok(())
}

/// H2C with a busy mailbox only logged (the driver does the same).
async fn send<I: RegIo>(mb: &mut Mailbox, io: &mut I, cmd: [u8; 8]) -> Result<(), I::Error> {
    match mb.send(io, cmd).await {
        Ok(()) => Ok(()),
        Err(h2c::H2cError::Busy) => {
            log::warn!("rtl: H2C mailbox busy, command {:#04x} dropped", cmd[0]);
            Ok(())
        }
        Err(h2c::H2cError::Io(e)) => Err(e),
    }
}

/// Bulk IN: management frames to the SME, data to `net`, C2H reports.
#[allow(
    clippy::too_many_arguments,
    reason = "task-local state shared by reference"
)]
#[allow(
    clippy::many_single_char_names,
    reason = "frame / packet / length as in the driver"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one loop over the bulk pipe (station and AP), kept together"
)]
async fn receive<B: BulkIn, const RX: usize, const TX: usize>(
    shared: &Shared,
    rx: &mut B,
    mac: &[u8; 6],
    link: &Cell<Option<Link>>,
    joined: &Cell<Option<[u8; 6]>>,
    rssi: &Cell<u32>,
    tx_rate: &Cell<u8>,
    keys: &RefCell<StaKeys>,
    ap: &RefCell<Option<ApState>>,
    net: &NetBridge<RX, TX>,
) -> End {
    let rearm: Signal<M, ()> = Signal::new();
    // Reorder timers (`reord_timeout_worker`): skip gaps after 50 ms.
    let timers = async {
        loop {
            let due = shared.rq.lock(|r| r.borrow().next_deadline());
            match due {
                Some(at) => {
                    if let Either::First(()) = select(Timer::at(at), rearm.wait()).await {
                        shared.rq.lock(|r| {
                            r.borrow_mut().on_timer(Instant::now(), &mut |e| {
                                deliver_checked(keys, net, e);
                            });
                        });
                    }
                }
                None => rearm.wait().await,
            }
        }
    };
    let main = async {
        let mut buf = [0u8; RX_TRANSFER];
        let mut eth = [0u8; 1600];
        let mut plain = [0u8; 2400];
        loop {
            let n = match rx.recv(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    log::warn!("rtl: bulk IN {e:?}", e = Brief(&e));
                    return End::BulkIn;
                }
            };
            for p in RxIter::new(&buf[..n]) {
                let Rx::Packet(p) = p else { continue };
                if p.is_c2h {
                    if let Some((MAC_ID, r)) = h2c::ra_report(p.frame) {
                        tx_rate.set(r);
                    }
                    continue;
                }
                if p.crc_err || p.icv_err {
                    continue;
                }
                let f = p.frame;
                let Some(&fc) = f.first() else { continue };
                let l = link.get();
                // RSSI average (`rtw_rx_addr_match`): frames the AP sends to us,
                // and its beacons; not control frames.
                if let (Some(l), Some((r, _))) = (l, p.rssi)
                    && fc & 0x0C != 0x04
                    && f.get(10..16) == Some(&l.bssid[..])
                    && (fc == 0x80 || f.get(4..10) == Some(&mac[..]))
                {
                    rssi.set(ewma16(rssi.get(), r));
                }
                let protected = f.get(1).is_some_and(|b| b & 0x40 != 0);
                let is_ap = ap.borrow().is_some();
                // Packet number of protected unicast data: replay-checked
                // where it leaves Block Ack reordering (per TID).
                let mut data_pn: Option<u64> = None;
                let f = if protected {
                    let n = if is_ap {
                        // From a client: its pairwise key and counter.
                        let mut a = ap.borrow_mut();
                        let Some(peer) = a
                            .as_mut()
                            .and_then(|a| a.peer(f.get(10..16).unwrap_or(&[])))
                        else {
                            continue;
                        };
                        let key = peer.tk;
                        unprotect(f, p.decrypted, key, &mut peer.rx_pn, &mut plain)
                    } else {
                        let mut k = keys.borrow_mut();
                        sta_rx_key(f, &k, *mac).and_then(|(key, class)| {
                            let (n, pn) = open(f, p.decrypted, key, &mut plain)?;
                            if let RxPn::Data(_) = class {
                                data_pn = Some(pn);
                                Some(n)
                            } else {
                                k.accept(class, pn).then_some(n)
                            }
                        })
                    };
                    let Some(n) = n else {
                        continue;
                    };
                    &plain[..n]
                } else {
                    f
                };
                match fc & 0x0C {
                    0x00 => {
                        let dbm = p.rssi.map_or(-100, |(_, d)| d);
                        if let Ok(m) = MgmtFrame::from_slice(f) {
                            // A full queue drops the frame (scan bursts).
                            let _ = shared.mgmt_rx.try_send((m, dbm));
                        }
                    }
                    // Soft-AP: To-DS from an associated client.
                    0x08 if is_ap => {
                        if f.get(1).is_none_or(|b| b & 0x03 != 0x01)
                            || f.get(4..10) != Some(&mac[..])
                        {
                            continue;
                        }
                        let Some((port, keyed)) = ap
                            .borrow_mut()
                            .as_mut()
                            .and_then(|a| a.peer(f.get(10..16)?))
                            .map(|p| (p.port, p.tk.is_some()))
                        else {
                            continue;
                        };
                        let Some(d) = parse_data(f, 0) else { continue };
                        if d.amsdu || d.frag != 0 || d.more_frag {
                            continue;
                        }
                        let Some(m) = snap_to_ethernet(&d.da, &d.sa, d.body, &mut eth) else {
                            continue;
                        };
                        if eth[12..14] == ETHERTYPE_EAPOL {
                            if let Ok(e) = EapolFrame::from_slice(&eth[..m]) {
                                let _ = shared.eapol_rx.try_send(e);
                            }
                        } else if port && (protected || !keyed) {
                            let _ = net.deliver(&eth[..m]);
                        }
                    }
                    0x08 => {
                        let Some(bssid) = l.map(|l| l.bssid).or(joined.get()) else {
                            continue;
                        };
                        // From-DS from our AP only.
                        if f.get(1).is_none_or(|b| b & 0x03 != 0x02)
                            || f.get(10..16) != Some(&bssid[..])
                        {
                            continue;
                        }
                        let Some(d) = parse_data(f, 0) else { continue };
                        if d.frag != 0 || d.more_frag {
                            continue;
                        }
                        shared.count(false);
                        let port = l.is_some_and(|l| l.port);
                        // With keys in, unencrypted data is dropped (mac80211),
                        // EAPOL too (`wpa_supplicant` 2.11: no injected
                        // message 1 once the pairwise key is in); during the
                        // first handshake (no key yet) it passes.
                        let clear_ok = protected || keys.borrow().tk.is_none();
                        let allowed = port && clear_ok;
                        let class = RxPn::Data(data_tid(f));
                        let fresh = |pn: Option<u64>| {
                            pn.is_none_or(|pn| keys.borrow_mut().accept(class, pn))
                        };
                        let to_stack = |eth: &[u8], reorder: bool, pn: Option<u64>| {
                            if eth[12..14] == ETHERTYPE_EAPOL {
                                if clear_ok
                                    && fresh(pn)
                                    && let Ok(e) = EapolFrame::from_slice(eth)
                                {
                                    let _ = shared.eapol_rx.try_send(e);
                                }
                            } else if allowed
                                && reorder
                                && shared.rq.lock(|r| r.borrow().active(d.tid))
                            {
                                shared.rq.lock(|r| {
                                    r.borrow_mut().push(d.tid, d.seq, eth, pn, &mut |e| {
                                        deliver_checked(keys, net, e);
                                    });
                                });
                                rearm.signal(());
                            } else if allowed && fresh(pn) {
                                let _ = net.deliver(eth);
                            }
                        };
                        if d.amsdu {
                            // A-MSDU (not inside BA aggregates, see the ADDBA
                            // response): each subframe on its own, the MPDU's
                            // packet number checked once.
                            if !fresh(data_pn) {
                                continue;
                            }
                            for sub in Amsdu::new(d.body) {
                                if sub.sa != *mac
                                    && let Some(m) =
                                        snap_to_ethernet(&sub.da, &sub.sa, sub.llc, &mut eth)
                                {
                                    to_stack(&eth[..m], false, None);
                                }
                            }
                            continue;
                        }
                        // Own multicast echoed by the AP is dropped (mac80211).
                        if d.sa == *mac {
                            continue;
                        }
                        let Some(m) = snap_to_ethernet(&d.da, &d.sa, d.body, &mut eth) else {
                            continue;
                        };
                        let qos = f.first().is_some_and(|b| b & 0x80 != 0);
                        to_stack(&eth[..m], qos, data_pn);
                    }
                    _ => {}
                }
            }
        }
    };
    match select(main, timers).await {
        Either::First(e) => e,
        Either::Second(never) => never,
    }
}

/// A data frame out of the reorder buffer: replay-checked against the
/// counter of its TID, then to the stack.
fn deliver_checked<const RX: usize, const TX: usize>(
    keys: &RefCell<StaKeys>,
    net: &NetBridge<RX, TX>,
    r: Released<'_>,
) {
    if r.pn
        .is_none_or(|pn| keys.borrow_mut().accept(RxPn::Data(Some(r.tid)), pn))
    {
        let _ = net.deliver(r.eth);
    }
}

/// Bulk OUT: frames of the SME first, then data while the port is open
/// (station: and the radio on the AP's channel).
#[allow(
    clippy::too_many_arguments,
    reason = "task-local state shared by reference"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one loop over the bulk pipe (station and AP), kept together"
)]
async fn transmit<B: BulkOut, const RX: usize, const TX: usize>(
    shared: &Shared,
    out: &mut B,
    link: &Cell<Option<Link>>,
    g5: &Cell<bool>,
    keys: &RefCell<StaKeys>,
    ap: &RefCell<Option<ApState>>,
    gate: &TxGate,
    bulkout: u8,
    mac: &[u8; 6],
    net: &NetBridge<RX, TX>,
) -> End {
    let mut buf = [0u8; TX_DESC_LEN + 1700];
    let mut seq = 0u16;
    loop {
        let mut eapol = false;
        let frame = &mut buf[TX_DESC_LEN..];
        let mut beacon = false;
        let is_ap = ap.borrow().is_some();
        let data = net.next_tx_through(gate);
        let built = match select3(shared.out.receive(), data, shared.bcn_go.wait()).await {
            // AP beacon to the reserved page (`rtw_usb_write_data_rsvd_page`).
            Either3::Third(()) => {
                beacon = true;
                let n = shared.beacon.lock(|b| {
                    let b = b.borrow();
                    let n = b.len().min(frame.len());
                    frame[..n].copy_from_slice(&b[..n]);
                    n
                });
                let info = TxInfo {
                    qsel: qsel::BEACON,
                    ..TxInfo::default()
                };
                Some((info, n))
            }
            Either3::First((m, Out::Mgmt)) => {
                let n = m.len().min(frame.len());
                frame[..n].copy_from_slice(&m[..n]);
                Some((TxInfo::mgmt(MAC_ID, g5.get()), n))
            }
            Either3::First((m, Out::MgmtProtected)) => {
                let mut k = keys.borrow_mut();
                match k.tk {
                    Some(tk) => {
                        let pn = k.next_pn();
                        ccmp::encrypt(&tk, &m, pn, 0, frame)
                            .map(|n| (TxInfo::mgmt(MAC_ID, g5.get()), n))
                    }
                    None => None,
                }
            }
            Either3::First((e, Out::Eapol { protect })) => {
                eapol = true;
                if is_ap {
                    ap.borrow_mut()
                        .as_mut()
                        .and_then(|a| ap_frame(a, keys, &e, *mac, &mut seq, frame, g5.get(), true))
                } else {
                    data_frame(
                        link.get(),
                        &e,
                        protect,
                        keys,
                        &mut seq,
                        frame,
                        g5.get(),
                        true,
                    )
                }
            }
            Either3::Second(e) if is_ap => {
                if e.get(6..12) == Some(&mac[..]) {
                    ap.borrow_mut()
                        .as_mut()
                        .and_then(|a| ap_frame(a, keys, &e, *mac, &mut seq, frame, g5.get(), false))
                } else {
                    None
                }
            }
            Either3::Second(e) => {
                let l = link.get().filter(|l| l.port);
                if e.get(6..12) != Some(&mac[..]) || l.is_none() {
                    None
                } else {
                    let protect = keys.borrow().tk.is_some();
                    shared.count(true);
                    data_frame(l, &e, protect, keys, &mut seq, frame, g5.get(), false)
                }
            }
        };
        let Some((info, len)) = built else {
            if eapol {
                shared.sent.signal(());
            }
            if beacon {
                shared.bcn_done.signal(());
            }
            continue;
        };
        let Some(ep) = trx::endpoint(info.qsel, bulkout) else {
            return End::BulkOut;
        };
        let mut d = [0u8; TX_DESC_LEN];
        trx::fill_tx_desc(&info, u16::try_from(len).unwrap_or(0), &mut d);
        buf[..TX_DESC_LEN].copy_from_slice(&d);
        let r = out.send(ep, &buf[..TX_DESC_LEN + len]).await;
        if eapol {
            shared.sent.signal(());
        }
        if beacon {
            shared.bcn_done.signal(());
        }
        if let Err(e) = r {
            log::warn!("rtl: bulk OUT {e:?}", e = Brief(&e));
            return End::BulkOut;
        }
    }
}

/// 802.11 data frame to the AP from an Ethernet frame; EAPOL at the
/// lowest rate on VO (`rtw_tx_pkt_info_update_rate(ignore_rate)`, mac80211
/// control port priority 7); `protect` = hardware CCMP.
#[allow(clippy::too_many_arguments, reason = "one frame's parameters")]
fn data_frame(
    l: Option<Link>,
    eth: &[u8],
    protect: bool,
    keys: &RefCell<StaKeys>,
    seq: &mut u16,
    frame: &mut [u8],
    g5: bool,
    eapol: bool,
) -> Option<(TxInfo, usize)> {
    let l = l?;
    // QoS data with WMM: TID 0, EAPOL on TID 7 (mac80211 control port).
    let tid = if eapol { 7 } else { qsel::TID0 };
    let mut n = if l.qos {
        ethernet_to_qos_data(eth, &l.bssid, *seq, tid, frame)?
    } else {
        ethernet_to_data(eth, &l.bssid, *seq, frame)?
    };
    let mut info = TxInfo::data(MAC_ID, l.rate_id, l.rate, qsel::TID0, *seq);
    info.bw = l.bw;
    info.ldpc = l.ldpc;
    *seq = (*seq + 1) & 0x0FFF;
    if protect {
        let mut k = keys.borrow_mut();
        k.tk?;
        let pn = k.next_pn();
        n = add_ccmp_header(frame, n, pn, 0)?;
        info.sec_type = 3;
    }
    if eapol {
        let low = TxInfo::mgmt(MAC_ID, g5);
        info.rate_id = low.rate_id;
        info.rate = low.rate;
        info.use_rate = true;
        info.dis_rate_fallback = true;
        info.qsel = 7;
    }
    Some((info, n))
}

/// 802.11 data frame from the Soft-AP (From-DS) for an Ethernet frame:
/// unicast to a client with its key once the port is open (EAPOL before),
/// group-addressed with the group key (`mac_id` 0, 6 Mb/s, as rtw88 for
/// frames without a station).
#[allow(clippy::too_many_arguments, reason = "one frame's parameters")]
fn ap_frame(
    a: &mut ApState,
    keys: &RefCell<StaKeys>,
    eth: &[u8],
    bssid: [u8; 6],
    seq: &mut u16,
    frame: &mut [u8],
    g5: bool,
    eapol: bool,
) -> Option<(TxInfo, usize)> {
    let da = eth.get(0..6)?;
    let mut n = ethernet_to_data_from_ds(eth, &bssid, *seq, frame)?;
    let mut info;
    if da[0] & 1 != 0 {
        if !a.peers.iter().any(|p| p.port) {
            return None;
        }
        info = TxInfo::data(MAC_ID, trx::rate_id::BG, rate::R6M, qsel::TID0, *seq);
        info.bmc = true;
        let k = keys.borrow();
        if let Some(i) = (1u8..4).find(|&i| k.gtk[usize::from(i)].is_some()) {
            a.group_pn += 1;
            n = add_ccmp_header(frame, n, a.group_pn, i)?;
            info.sec_type = 3;
        }
    } else {
        let p = a.peer(da)?;
        if !p.port && !eapol {
            return None;
        }
        info = TxInfo::data(p.mac_id, p.rate_id, p.rate, qsel::TID0, *seq);
        if !eapol && p.tk.is_some() {
            p.tx_pn += 1;
            n = add_ccmp_header(frame, n, p.tx_pn, 0)?;
            info.sec_type = 3;
        }
    }
    *seq = (*seq + 1) & 0x0FFF;
    if eapol {
        let low = TxInfo::mgmt(info.mac_id, g5);
        info.rate_id = low.rate_id;
        info.rate = low.rate;
        info.use_rate = true;
        info.dis_rate_fallback = true;
        info.qsel = 7;
    }
    Some((info, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rssi_average_is_kernel_ewma() {
        let mut i = ewma16(0, 60);
        assert_eq!(i >> 10, 60);
        i = ewma16(i, 76);
        assert_eq!(i >> 10, 61);
    }
}
