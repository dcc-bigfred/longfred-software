//! Runtime of an RTL8852BU after the start (plan v1b WX3): the dongle task
//! runs [`serve`] (SME commands and the 2 s track work on the register
//! pipe, bulk IN, bulk OUT shared by firmware commands and frames), the
//! Wi-Fi task drives the shared SME ([`longfred_80211::sme`]) through
//! [`RadioHandle`] over [`Shared`].
//!
//! What mac80211 + rtw89 do around the SME, for one station interface
//! (port 0, MAC ID 0, 2.4 GHz, 20 MHz, legacy rates):
//!
//! - channel: `rtw89_set_channel` ([`chip::set_channel`]);
//! - scan (`rtw89_ops_sw_scan_start` / `_complete`, `configure_filter`
//!   with `FIF_BCN_PRBRESP_PROMISC`): all beacons and probe responses,
//!   TSSI / EDCCA for the scan ([`chip::scan_start`] / [`chip::scan_end`]);
//! - join ([`chip::join`]): channel, BSSID, channel calibrations, DIG
//!   paused; associated ([`chip::associated`]): firmware station state,
//!   rate adaptation, port 0; leave ([`chip::leave`]);
//! - track work every 2 s, not while scanning ([`chip::track`]) with the
//!   AP's average RSSI and CFO samples from the PPDU status;
//! - RX (`rtw89_core_rx`): a management or data frame waits for the PHY
//!   status of its PPDU (same `ppdu_cnt`, same rate) for its signal; the
//!   status of frames from the AP feeds the station statistics. Frames
//!   carry the FCS (`RX_INCLUDES_FCS`). Firmware messages (C2H) are
//!   dropped;
//! - TX: management frames on the management queue at a fixed rate
//!   (`rtw89_core_get_mgmt_rate`), EAPOL on TID 7 and network data on TID 0
//!   as (`QoS`) data with rate adaptation by the firmware from the lowest
//!   rate of the AP (`rtw89_core_get_data_rate`).
//!
//! - keys (WX4, `rtw89_cam_sec_key_add`): CCMP-128 in the security CAM,
//!   attached to the address CAM ([`role::set_key`]); TX with a host CCMP
//!   header (`GENERATE_IV`, `hw_sec_hdr` false) and hardware encryption,
//!   robust management frames encrypted in software (`SW_MGMT_TX`,
//!   `hw_mgmt_tx_encrypt` false); RX decrypted by the hardware (CCMP
//!   header and MIC still in the frame) or in software, replay check
//!   ([`longfred_80211::keys`]); with a pairwise key in, unencrypted data
//!   other than EAPOL is dropped (mac80211).
//! - off the AP's channel (WX5, mac80211 `offchannel.c`): network data
//!   held while scanning or tuned elsewhere ([`TxGate`]); the SME tells
//!   the AP with Null frames (`sme::scan_away` / `sme::return_to`),
//!   sent on the management queue like rtw89.
//!
//! - Soft-AP (WX6, [`ApRadio`] for [`longfred_80211::softap`]): the
//!   station interface changed to AP and started ([`ap::start`]), the
//!   beacon to the firmware ([`ap::update_beacon`]), receive filter as
//!   with `FIF_PROBE_REQ` (frames of stations not in the CAM); up to
//!   [`ap::MAX_CLIENTS`] clients with their MAC ID, address CAM, rate
//!   adaptation and pairwise key; To-DS data from known clients, From-DS
//!   data unicast with the client's key or group-addressed with the group
//!   key at CCK 1M (fixed: no station, deviation as rtw88), EAPOL
//!   unencrypted. Track work as unlinked (no client RSSI statistics).
//!
//! - HT, Block Ack and power save (WX7): our HT capabilities from the
//!   chip's streams ([`role::ht_caps`], 20 MHz on 2.4 GHz), rate adaptation
//!   with the AP's HT intersected with ours (MCS of up to two streams,
//!   short GI, LDPC, STBC; [`role::ra_of`]) at association and with the
//!   RSSI mask every track (`rtw89_phy_ra_update`); RX Block Ack sessions
//!   from the SME in the static BA CAM ([`role::rx_ba`]) and reordered in
//!   software ([`RxReorder`], 50 ms timers); leisure power save
//!   ([`crate::ps`]): general packets at association, LPS entered at the
//!   track when allowed ([`RadioHandle::power_save`]), associated with the
//!   port open, on the AP's channel and both traffic levels below MID
//!   (`rtw89_enter_lps_track`, 2 s statistics), left at every track and
//!   before any command.
//!
//! Not here: TX A-MPDU (as WR7), the 100 ms power-save work (LPS only from
//! the 2 s track), the beacon filter (beacons supervised by the SME), the
//! coexistence run around LPS, 5 GHz, BIP (broadcast robust management
//! frames are checked by the SME), AP power-save buffering and intra-BSS
//! forwarding.

use core::cell::{Cell, RefCell};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex};
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};
use longfred_80211::brief::Brief;
use longfred_80211::data::ethernet_to_data_from_ds;
use longfred_80211::data::{
    Amsdu, ethernet_to_data, ethernet_to_qos_data, parse_data, snap_to_ethernet,
};
use longfred_80211::files::FirmwareFiles;
use longfred_80211::keys::{RxPn, StaKeys, add_ccmp_header, data_tid, open, sta_rx_key, unprotect};
use longfred_80211::mgmt::{BEACON_INT, BEACON_MAX, DTIM_PERIOD};
use longfred_80211::net::{NetBridge, TxGate};
use longfred_80211::phy::{PhyCaps, Width};
use longfred_80211::rxq::{Released, RxReorder};
use longfred_80211::sme::{
    Bss, ETHERTYPE_EAPOL, EapolFrame, Key, MgmtFrame, Radio as SmeRadio, Received,
};
use longfred_80211::softap::{ApKey, ApRadio};

use crate::ap::{self, Client};
use crate::chip::{self, Radio, StartError};
use crate::fwdl::{H2C_BULKOUT, H2cOut};
use crate::hci::RegIo;
use crate::ppdu::{PhyPpdu, RxDesc, StaRx, parse_ppdu_status};
use crate::ps::{self, TfcLevel, Traffic};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::role::{self, BaCam, HtPeer, PAIRWISE_SEC_CAM, RaPeer};
use crate::rx::{PKT_PPDU_STAT, PKT_WIFI, RxIter};
use crate::trx::{self, DESC_LEN, RATE_CCK1, TxDesc};

type M = CriticalSectionRawMutex;

/// Track work period (`RTW89_TRACK_WORK_PERIOD`).
pub const TRACK_PERIOD: Duration = Duration::from_secs(2);
/// Command answer timeout on the SME side.
const CMD_TIMEOUT: Duration = Duration::from_secs(5);
/// MAC ID of the station (`rtwvif_link->mac_id` of the only interface).
const MAC_ID: u8 = 0;
/// DTIM period for the port (`bss_conf->dtim_period`; the shared `Bss`
/// does not carry the TIM element) [DO WERYFIKACJI: 1 until the SME
/// parses it, matters for power save only (WX7)].
const DTIM: u8 = 1;
/// FCS at the end of every received frame (`RX_INCLUDES_FCS`).
const FCS_LEN: usize = 4;
/// Signal of a frame whose PPDU status did not come
/// (`RX_FLAG_NO_SIGNAL_VAL`).
const NO_SIGNAL: i8 = -100;

/// Command from the SME to the dongle task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    Channel(u8),
    ScanMode(bool),
    Join {
        channel: u8,
        bssid: [u8; 6],
        /// Basic rates of the BSS (management rate).
        basic: u16,
    },
    Associated {
        aid: u16,
        /// Legacy rates and HT of the AP.
        peer: RaPeer,
        beacon_int: u16,
        qos: bool,
    },
    Leave,
    PortOpen,
    SetKey(Key),
    /// AP mode on a channel; the beacon is in [`Shared`].
    StartAp(u8),
    AddSta {
        mac: [u8; 6],
        aid: u16,
        rates: u16,
    },
    RemoveSta([u8; 6]),
    ApKey(ApKey),
    ApPort([u8; 6]),
    /// Block Ack receive session of `tid` started (`Some((ssn, buffer))`)
    /// or stopped.
    RxBa {
        tid: u8,
        start: Option<(u16, u16)>,
    },
    /// Leisure power save allowed.
    PowerSave(bool),
}

/// How a queued outgoing frame is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Out {
    /// Management frame as is.
    Mgmt,
    /// Robust management frame, CCMP in software with the pairwise key.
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
    mac: BlockingMutex<M, Cell<Option<[u8; 6]>>>,
    /// Beacon of the Soft-AP (SME → control).
    beacon: BlockingMutex<M, RefCell<heapless::Vec<u8, BEACON_MAX>>>,
    /// RX streams of the chip (`hal->rx_nss`) for our HT capabilities; 0
    /// until a dongle is up (read as 1). All-zero initial value: the static
    /// of the board stays in `.bss`, not 16 KiB of `.data` in the flash.
    nss: BlockingMutex<M, Cell<u8>>,
    /// Block Ack reordering (control: sessions; receive: frames, timers).
    rq: BlockingMutex<M, RefCell<RxReorder>>,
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
            mac: BlockingMutex::new(Cell::new(None)),
            beacon: BlockingMutex::new(RefCell::new(heapless::Vec::new())),
            nss: BlockingMutex::new(Cell::new(0)),
            rq: BlockingMutex::new(RefCell::new(RxReorder::new())),
        }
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
    /// The dongle task could not carry out the command (I/O), or the
    /// operation is not supported yet.
    Failed,
}

/// [`SmeRadio`] over [`Shared`].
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

    fn caps(&self) -> PhyCaps {
        role::ht_caps(self.s.nss.lock(Cell::get).max(1))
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

impl SmeRadio for RadioHandle<'_> {
    type Error = RadioError;

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    async fn set_channel(&mut self, ch: u8) -> Result<(), RadioError> {
        if !(1..=14).contains(&ch) {
            return Err(RadioError::Failed);
        }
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
        if bss.is_5g() {
            return Err(RadioError::Failed);
        }
        self.s.mgmt_rx.clear();
        self.s.eapol_rx.clear();
        self.command(Cmd::Join {
            channel: bss.channel,
            bssid: bss.bssid,
            basic: bss.basic,
        })
        .await
    }

    async fn associated(&mut self, bss: &Bss, aid: u16) -> Result<(), RadioError> {
        let caps = self.caps();
        let p = &bss.phy;
        // HT only with WMM (`phy::chandef`), as mac80211 keeps it for the AP
        let ht = (bss.chandef(Some(&caps)).width != Width::NoHt).then(|| {
            HtPeer::of(
                p.ht_cap.unwrap_or(0),
                [p.ht_mcs, p.ht_mcs2],
                caps.ht_cap,
                [caps.ht_mcs, caps.ht_mcs2],
            )
        });
        self.command(Cmd::Associated {
            aid,
            peer: RaPeer {
                rates: bss.rates,
                ht,
            },
            beacon_int: bss.beacon_int,
            qos: p.wmm,
        })
        .await
    }

    async fn leave(&mut self) -> Result<(), RadioError> {
        self.command(Cmd::Leave).await
    }

    fn phy_caps(&self) -> Option<PhyCaps> {
        Some(self.caps())
    }

    async fn rx_ba(&mut self, tid: u8, start: Option<(u16, u16)>) -> Result<(), RadioError> {
        self.command(Cmd::RxBa { tid, start }).await
    }
}

impl ApRadio for RadioHandle<'_> {
    type Error = RadioError;

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    async fn start_ap(&mut self, channel: u8, beacon: &[u8]) -> Result<(), RadioError> {
        if !(1..=14).contains(&channel) {
            return Err(RadioError::Failed);
        }
        let b = heapless::Vec::from_slice(beacon).map_err(|_| RadioError::Failed)?;
        self.s.beacon.lock(|c| *c.borrow_mut() = b);
        self.s.mgmt_rx.clear();
        self.s.eapol_rx.clear();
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
        SmeRadio::rx(self).await
    }

    async fn add_station(&mut self, mac: [u8; 6], aid: u16, rates: u16) -> Result<(), RadioError> {
        self.command(Cmd::AddSta { mac, aid, rates }).await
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

/// Bulk OUT pipes of the dongle, by index in descriptor order
/// ([`trx::bulkout_index`]). A transfer that fills its last USB packet
/// ends with a zero-length packet (`URB_ZERO_PACKET`); firmware commands
/// are padded and never do.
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

/// Firmware commands through the shared bulk-OUT pipes.
struct H2cVia<'a, 'b, B>(&'a Mutex<NoopRawMutex, &'b mut B>);

impl<B: BulkOut> H2cOut for H2cVia<'_, '_, B> {
    type Error = B::Error;

    async fn send(&mut self, frame: &[u8]) -> Result<(), B::Error> {
        self.0.lock().await.send(H2C_BULKOUT, frame).await
    }
}

/// The link with the AP once associated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    bssid: [u8; 6],
    /// `data_retry_lowest_rate`.
    lowest: u16,
    qos: bool,
    /// Controlled port open: network data both ways.
    port: bool,
}

/// A client of the Soft-AP.
#[derive(Clone, Copy, Debug)]
struct Peer {
    c: Client,
    /// `data_retry_lowest_rate`.
    lowest: u16,
    tk: Option<[u8; 16]>,
    rx_pn: u64,
    tx_pn: u64,
    /// Controlled port open.
    port: bool,
}

/// Soft-AP mode (`None` in [`State`] = station).
#[derive(Debug, Default)]
struct ApState {
    peers: heapless::Vec<Peer, { ap::MAX_CLIENTS as usize }>,
    /// Group key index and key.
    group: Option<(u8, [u8; 16])>,
    group_pn: u64,
}

impl ApState {
    fn peer(&mut self, mac: &[u8]) -> Option<&mut Peer> {
        self.peers.iter_mut().find(|p| p.c.mac[..] == *mac)
    }

    /// MAC ID of the client `mac` (0: the AP's own, unknown station).
    fn mac_id(&self, mac: &[u8]) -> u8 {
        self.peers
            .iter()
            .find(|p| p.c.mac[..] == *mac)
            .map_or(MAC_ID, |p| p.c.mac_id)
    }
}

/// State shared by the three loops of [`serve`] (one task).
struct State {
    link: Cell<Option<Link>>,
    /// BSSID being joined or joined: its frames are accepted (EAPOL may
    /// come before the association is done) and its PPDU status counted.
    joined: Cell<Option<[u8; 6]>>,
    /// `rtw89_core_get_mgmt_rate`.
    mgmt_rate: Cell<u16>,
    /// RX statistics of the AP and its CFO samples since the last track
    /// (`cfo_tail`, `cfo_cnt`).
    sta: Cell<StaRx>,
    cfo: Cell<(i32, i32)>,
    /// Keys and packet numbers (software copy of the security CAM).
    keys: RefCell<StaKeys>,
    /// Network data held while away from the AP's channel.
    gate: TxGate,
    /// Soft-AP mode and its clients (never borrowed across an `await`).
    ap: RefCell<Option<ApState>>,
    /// Unicast data of the station for the traffic levels (TX, RX).
    tfc: Cell<(Traffic, Traffic)>,
}

impl State {
    /// `rtw89_traffic_stats_accu`.
    fn count(&self, tx: bool, len: usize) {
        let (mut t, mut r) = self.tfc.get();
        if tx {
            t.count(len);
        } else {
            r.count(len);
        }
        self.tfc.set((t, r));
    }
}

/// Lowest rate of a rate bitmap (`__ffs(rates) + RTW89_HW_RATE_CCK1`).
fn lowest_rate(rates: u16) -> u16 {
    if rates == 0 {
        RATE_CCK1
    } else {
        #[allow(clippy::cast_possible_truncation, reason = "< 16")]
        let i = rates.trailing_zeros() as u16;
        RATE_CCK1 + i
    }
}

/// Runtime until a pipe fails. `radio` comes from [`chip::start`] with the
/// station added ([`chip::add_station`]); `rx_buf` is the bulk-IN buffer
/// the start was told about (`rx_buf_4k`). `net` gets the Ethernet frames,
/// its TX queue is sent while the port is open.
#[allow(
    clippy::too_many_arguments,
    reason = "the pipes, the firmware files and the started radio"
)]
pub async fn serve<I, F, BI, BO, const RX: usize, const TX: usize>(
    shared: &Shared,
    io: &mut I,
    files: &mut F,
    radio: &mut Radio,
    rx: &mut BI,
    out: &mut BO,
    rx_buf: &mut [u8],
    net: &NetBridge<RX, TX>,
) -> End
where
    I: RegIo,
    F: FirmwareFiles,
    BI: BulkIn,
    BO: BulkOut,
{
    let mac = radio.vif.mac;
    let st = State {
        link: Cell::new(None),
        joined: Cell::new(None),
        mgmt_rate: Cell::new(RATE_CCK1),
        sta: Cell::new(StaRx::default()),
        cfo: Cell::new((0, 0)),
        keys: RefCell::new(StaKeys::default()),
        gate: TxGate::new(),
        ap: RefCell::new(None),
        tfc: Cell::new((Traffic::default(), Traffic::default())),
    };
    let pipe = Mutex::<NoopRawMutex, _>::new(out);
    net.set_mac(mac);
    net.set_link(false);
    shared.mgmt_rx.clear();
    shared.eapol_rx.clear();
    shared.out.clear();
    shared.rq.lock(|q| q.borrow_mut().reset());
    shared.nss.lock(|n| n.set(radio.info.phycap.rx_nss.max(1)));
    shared.mac.lock(|m| m.set(Some(mac)));
    let end = select3(
        control(shared, io, files, radio, &pipe, &st, net),
        receive(shared, rx, rx_buf, &mac, &st, net),
        transmit(shared, &pipe, &mac, &st, net),
    )
    .await;
    shared.mac.lock(|m| m.set(None));
    net.set_link(false);
    match end {
        Either3::First(e) | Either3::Second(e) | Either3::Third(e) => e,
    }
}

type Fail<I, F, B> =
    StartError<<I as RegIo>::Error, <F as FirmwareFiles>::Error, <B as BulkOut>::Error>;

/// `rtw89_ops_configure_filter` → `rtw89_mac_set_rx_fltr`: the default
/// filter, or while scanning without the BSSID / broadcast / A1 checks, or
/// for an AP (hostapd's `FIF_PROBE_REQ`) without the CAM checks.
async fn rx_filter<I: RegIo>(io: &mut I, scanning: bool, ap: bool) -> Result<(), I::Error> {
    let mut f = DEFAULT_AX_RX_FLTR;
    if scanning {
        f &= !(B_AX_A_BCN_CHK_EN | B_AX_A_BC | B_AX_A_A1_MATCH);
    }
    if ap {
        f &= !(B_AX_A_BC_CAM_MATCH | B_AX_A_UC_CAM_MATCH);
    }
    let v = io.read32(R_AX_RX_FLTR_OPT).await?;
    io.write32(
        R_AX_RX_FLTR_OPT,
        (v & !B_AX_RX_FLTR_CFG_MASK) | (f & B_AX_RX_FLTR_CFG_MASK),
    )
    .await
}

/// Register side: SME commands and the track work.
#[allow(
    clippy::too_many_lines,
    reason = "one command dispatcher, kept together"
)]
async fn control<I, F, B, const RX: usize, const TX: usize>(
    shared: &Shared,
    io: &mut I,
    files: &mut F,
    r: &mut Radio,
    pipe: &Mutex<NoopRawMutex, &mut B>,
    st: &State,
    net: &NetBridge<RX, TX>,
) -> End
where
    I: RegIo,
    F: FirmwareFiles,
    B: BulkOut,
{
    let mut h2c = H2cVia(pipe);
    let mut scanning = false;
    let mut ps_allowed = false;
    let mut lps = false;
    // general packets in the firmware, static BA CAM, rates of the AP
    let mut gpkt = false;
    let mut ba = BaCam::default();
    let mut ra: Option<RaPeer> = None;
    let mut ticker = Ticker::every(TRACK_PERIOD);
    loop {
        match select(shared.cmd.receive(), ticker.next()).await {
            Either::First(cmd) => {
                let res: Result<(), Fail<I, F, B>> = async {
                    // mac80211 / rtw89 leave power save around every operation
                    if lps && cmd != Cmd::PowerSave(true) {
                        lps = false;
                        lps_leave::<I, F, B>(io, &mut h2c, r).await?;
                    }
                    match cmd {
                        Cmd::PowerSave(on) => ps_allowed = on,
                        Cmd::Channel(c) => {
                            chip::set_channel::<I, H2cVia<B>, F>(
                                io,
                                files,
                                r,
                                crate::channel::Chan::ht20(c),
                            )
                            .await?;
                            st.gate.tuned(c);
                        }
                        Cmd::ScanMode(on) => {
                            st.gate.scanning(on);
                            if on != scanning {
                                scanning = on;
                                rx_filter(io, on, false).await.map_err(StartError::Io)?;
                                if on {
                                    chip::scan_start::<I, H2cVia<B>, F>(io, files, r).await?;
                                } else {
                                    chip::scan_end::<I, H2cVia<B>, F>(io, r).await?;
                                }
                            }
                        }
                        Cmd::Join {
                            channel,
                            bssid,
                            basic,
                        } => {
                            // mac80211 ends the scan before authenticating.
                            if scanning {
                                scanning = false;
                                rx_filter(io, false, false).await.map_err(StartError::Io)?;
                                chip::scan_end::<I, H2cVia<B>, F>(io, r).await?;
                            }
                            chip::join(io, &mut h2c, files, r, channel, bssid).await?;
                            st.gate.home(Some(channel));
                            st.joined.set(Some(bssid));
                            *st.keys.borrow_mut() = StaKeys::default();
                            ba = BaCam::default();
                            ra = None;
                            shared.rq.lock(|q| q.borrow_mut().reset());
                            st.sta.set(StaRx::default());
                            st.cfo.set((0, 0));
                            // basic rates known before authentication
                            // (`ieee80211_prep_connection`), station added
                            st.mgmt_rate.set(if basic == 0 {
                                RATE_CCK1
                            } else {
                                lowest_rate(basic)
                            });
                        }
                        Cmd::Associated {
                            aid,
                            peer,
                            beacon_int,
                            qos,
                        } => {
                            chip::associated::<I, H2cVia<B>, F>(
                                io, &mut h2c, r, aid, &peer, beacon_int, DTIM,
                            )
                            .await?;
                            let (bssid, own) = (r.vif.bssid, r.vif.mac);
                            ps::general_pkts(&mut h2c, &mut r.h2c, MAC_ID, aid, &bssid, &own, qos)
                                .await
                                .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            gpkt = true;
                            ra = Some(peer);
                            st.tfc.set((Traffic::default(), Traffic::default()));
                            st.link.set(Some(Link {
                                bssid,
                                lowest: lowest_rate(peer.rates),
                                qos,
                                port: false,
                            }));
                            log::info!(
                                "ax: associated, AID {aid}, rates {:#05x}, HT {:?}",
                                peer.rates,
                                peer.ht
                            );
                        }
                        Cmd::Leave => {
                            // mac80211 ends the BA sessions before the
                            // station goes (`ieee80211_sta_tear_down_BA_sessions`),
                            // then `rtw89_core_sta_link_disconnect`
                            let tids: heapless::Vec<u8, { role::BA_CAM_NUM }> = ba.tids().collect();
                            for t in tids {
                                role::rx_ba(&mut h2c, &mut r.h2c, &mut ba, MAC_ID, t, None)
                                    .await
                                    .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            }
                            if core::mem::take(&mut gpkt) {
                                ps::general_pkts_del(&mut h2c, &mut r.h2c)
                                    .await
                                    .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            }
                            ra = None;
                            shared.rq.lock(|q| q.borrow_mut().reset());
                            *st.keys.borrow_mut() = StaKeys::default();
                            st.link.set(None);
                            st.joined.set(None);
                            st.gate.home(None);
                            st.mgmt_rate.set(RATE_CCK1);
                            net.set_link(false);
                            chip::leave::<I, H2cVia<B>, F>(io, &mut h2c, r).await?;
                        }
                        Cmd::SetKey(k) => {
                            role::set_key(&mut h2c, &mut r.h2c, &mut r.vif, &k)
                                .await
                                .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            st.keys.borrow_mut().install(&k);
                        }
                        Cmd::StartAp(channel) => {
                            start_ap::<I, F, B>(io, files, r, &mut h2c, shared, channel).await?;
                            if scanning {
                                scanning = false;
                                st.gate.scanning(false);
                            }
                            st.gate.home(Some(channel));
                            *st.ap.borrow_mut() = Some(ApState::default());
                            net.set_link(true);
                            log::info!("ax: AP on channel {channel}");
                        }
                        Cmd::AddSta { mac, aid, rates } => {
                            let id = st.ap.borrow().as_ref().and_then(|a| {
                                let used = |i: u8| a.peers.iter().any(|p| p.c.mac_id == i);
                                a.peers
                                    .iter()
                                    .find(|p| p.c.mac == mac)
                                    .map(|p| p.c.mac_id)
                                    .or_else(|| (1..=ap::MAX_CLIENTS).find(|&i| !used(i)))
                            });
                            let Some(mac_id) = id else {
                                log::warn!("ax: AP full, {mac:02x?} not added");
                                return Ok(());
                            };
                            let c = Client {
                                mac,
                                mac_id,
                                aid,
                                sec: role::SecEnts::default(),
                            };
                            ap::client_add(&mut h2c, &mut r.h2c, &r.vif, &c, rates)
                                .await
                                .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            let p = Peer {
                                c,
                                lowest: lowest_rate(rates),
                                tk: None,
                                rx_pn: 0,
                                tx_pn: 0,
                                port: false,
                            };
                            if let Some(a) = st.ap.borrow_mut().as_mut() {
                                if let Some(old) = a.peer(&mac) {
                                    *old = p;
                                } else {
                                    let _ = a.peers.push(p);
                                }
                            }
                        }
                        Cmd::RemoveSta(mac) => {
                            let gone = st.ap.borrow_mut().as_mut().and_then(|a| {
                                let i = a.peers.iter().position(|p| p.c.mac == mac)?;
                                Some(a.peers.swap_remove(i))
                            });
                            if let Some(p) = gone {
                                ap::client_remove(&mut h2c, &mut r.h2c, &r.vif, &p.c)
                                    .await
                                    .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            }
                        }
                        Cmd::ApKey(k) => {
                            let peer = match k {
                                ApKey::Pairwise { mac, .. } => {
                                    let p = st
                                        .ap
                                        .borrow_mut()
                                        .as_mut()
                                        .and_then(|a| a.peer(&mac).map(|p| p.c));
                                    let Some(p) = p else { return Ok(()) };
                                    Some(p)
                                }
                                ApKey::Group { .. } => None,
                            };
                            let mut c = peer;
                            ap::set_key(&mut h2c, &mut r.h2c, &mut r.vif, c.as_mut(), &k)
                                .await
                                .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                            if let Some(a) = st.ap.borrow_mut().as_mut() {
                                match (k, c) {
                                    (ApKey::Pairwise { mac, tk }, Some(c)) => {
                                        if let Some(p) = a.peer(&mac) {
                                            p.c = c;
                                            p.tk = Some(tk);
                                            p.rx_pn = 0;
                                            p.tx_pn = 0;
                                        }
                                    }
                                    (ApKey::Group { index, key }, _) => {
                                        a.group = Some((index & 3, key));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Cmd::ApPort(mac) => {
                            if let Some(p) = st.ap.borrow_mut().as_mut().and_then(|a| a.peer(&mac))
                            {
                                p.port = true;
                            }
                        }
                        Cmd::RxBa { tid, start } => {
                            if st.ap.borrow().is_none() {
                                role::rx_ba(&mut h2c, &mut r.h2c, &mut ba, MAC_ID, tid, start)
                                    .await
                                    .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                                shared.rq.lock(|q| {
                                    q.borrow_mut().set(tid, start.is_some(), &mut |e| {
                                        deliver_checked(&st.keys, net, e);
                                    });
                                });
                            }
                        }
                        Cmd::PortOpen => {
                            if let Some(mut l) = st.link.get() {
                                l.port = true;
                                st.link.set(Some(l));
                                net.set_link(true);
                            }
                        }
                    }
                    Ok(())
                }
                .await;
                let ok = res.is_ok();
                shared.done.signal(ok);
                if let Err(e) = res {
                    log::warn!("ax: {cmd:?}: {e:?}", cmd = Brief(&cmd), e = Brief(&e));
                    return End::Register;
                }
            }
            Either::Second(()) => {
                // rtw89_traffic_stats_track (also while scanning)
                let (mut tx, mut rx) = st.tfc.get();
                let quiet = tx.period() < TfcLevel::Mid && rx.period() < TfcLevel::Mid;
                st.tfc.set((tx, rx));
                if scanning {
                    continue;
                }
                let linked = st.link.get().is_some();
                let rssi = if linked {
                    st.sta.get().avg_rssi.read()
                } else {
                    u8::MAX
                };
                let (tail, cnt) = st.cfo.replace((0, 0));
                r.dm.cfo.tail += tail;
                r.dm.cfo.cnt += cnt;
                r.dm.cfo.packet_count = r.dm.cfo.packet_count.wrapping_add(cnt.unsigned_abs());
                let res: Result<(), Fail<I, F, B>> = async {
                    if lps {
                        lps = false;
                        lps_leave::<I, F, B>(io, &mut h2c, r).await?;
                    }
                    chip::track::<I, H2cVia<B>, F>(io, r, linked, rssi).await?;
                    if let (true, Some(p)) = (linked, &ra) {
                        let nss = r.info.phycap.tx_nss;
                        role::ra_update(&mut h2c, &mut r.h2c, MAC_ID, p, nss, rssi)
                            .await
                            .map_err(|e| StartError::Role(role::RoleError::H2c(e)))?;
                    }
                    // rtw89_enter_lps_track: a station with its port open,
                    // on the AP's channel, quiet both ways
                    let station = st.link.get().is_some_and(|l| l.port) && st.ap.borrow().is_none();
                    if ps_allowed && quiet && station && !st.gate.held() {
                        let rfe = r.info.efuse.rfe_type;
                        ps::enter(io, &mut h2c, &mut r.h2c, rfe, MAC_ID)
                            .await
                            .map_err(StartError::Ps)?;
                        lps = true;
                    }
                    Ok(())
                }
                .await;
                if let Err(e) = res {
                    log::warn!("ax: track: {e:?}", e = Brief(&e));
                    return End::Register;
                }
            }
        }
    }
}

/// `rtw89_leave_lps` of the station.
async fn lps_leave<I, F, B>(
    io: &mut I,
    h2c: &mut H2cVia<'_, '_, B>,
    r: &mut Radio,
) -> Result<(), Fail<I, F, B>>
where
    I: RegIo,
    F: FirmwareFiles,
    B: BulkOut,
{
    let rfe = r.info.efuse.rfe_type;
    let left = ps::leave(io, h2c, &mut r.h2c, &mut r.dm, rfe, MAC_ID)
        .await
        .map_err(StartError::Ps)?;
    if !left {
        log::warn!("ax: firmware did not leave LPS");
    }
    Ok(())
}

/// `change_interface` to AP and `start_ap` on `channel` (20 MHz): channel,
/// role, receive filter, channel calibrations, then the beacon
/// (`BSS_CHANGED_BEACON`).
async fn start_ap<I, F, B>(
    io: &mut I,
    files: &mut F,
    r: &mut Radio,
    h2c: &mut H2cVia<'_, '_, B>,
    shared: &Shared,
    channel: u8,
) -> Result<(), Fail<I, F, B>>
where
    I: RegIo,
    F: FirmwareFiles,
    B: BulkOut,
{
    chip::set_channel::<I, H2cVia<B>, F>(io, files, r, crate::channel::Chan::ht20(channel)).await?;
    ap::start(io, h2c, &mut r.h2c, &mut r.vif, BEACON_INT, DTIM_PERIOD)
        .await
        .map_err(StartError::Role)?;
    rx_filter(io, false, true).await.map_err(StartError::Io)?;
    chip::rfk_channel::<I, H2cVia<B>, F>(io, files, r).await?;
    let beacon = shared.beacon.lock(|b| b.borrow().clone());
    ap::update_beacon(h2c, &mut r.h2c, &beacon)
        .await
        .map_err(|e| StartError::Role(role::RoleError::H2c(e)))
}

/// A management frame waiting for the PHY status of its PPDU.
struct Pending {
    frame: MgmtFrame,
    rate: u16,
}

/// Deliver the waiting frame with `dbm` (a full queue drops it: scan
/// bursts).
fn flush(shared: &Shared, pending: &mut Option<Pending>, dbm: i8) {
    if let Some(p) = pending.take() {
        let _ = shared.mgmt_rx.try_send((p.frame, dbm));
    }
}

/// Station statistics from a PPDU status (`rtw89_core_rx_process_phy_ppdu_iter`,
/// `rtw89_phy_cfo_parse`).
fn station_stats(st: &State, p: &PhyPpdu) {
    if st.joined.get().is_none() || !p.for_station(MAC_ID) {
        return;
    }
    let mut s = st.sta.get();
    s.update(p);
    st.sta.set(s);
    if let Some(c) = p.cfo {
        let (t, n) = st.cfo.get();
        st.cfo.set((t + i32::from(c), n + 1));
    }
}

/// Bulk IN: management frames to the SME (with the signal of their PPDU),
/// data to `net` or EAPOL to the SME.
async fn receive<B: BulkIn, const RX: usize, const TX: usize>(
    shared: &Shared,
    rx: &mut B,
    buf: &mut [u8],
    mac: &[u8; 6],
    st: &State,
    net: &NetBridge<RX, TX>,
) -> End {
    let rearm: Signal<M, ()> = Signal::new();
    // Reorder timers (`reord_timeout_worker`): skip gaps after 50 ms.
    let timers = async {
        loop {
            match shared.rq.lock(|q| q.borrow().next_deadline()) {
                Some(at) => {
                    if let Either::First(()) = select(Timer::at(at), rearm.wait()).await {
                        shared.rq.lock(|q| {
                            q.borrow_mut().on_timer(Instant::now(), &mut |e| {
                                deliver_checked(&st.keys, net, e);
                            });
                        });
                    }
                }
                None => rearm.wait().await,
            }
        }
    };
    match select(
        receive_frames(shared, rx, buf, mac, st, net, &rearm),
        timers,
    )
    .await
    {
        Either::First(e) => e,
        Either::Second(never) => never,
    }
}

/// Bulk IN transfers (the reorder timers run beside, re-armed by `rearm`).
async fn receive_frames<B: BulkIn, const RX: usize, const TX: usize>(
    shared: &Shared,
    rx: &mut B,
    buf: &mut [u8],
    mac: &[u8; 6],
    st: &State,
    net: &NetBridge<RX, TX>,
    rearm: &Signal<M, ()>,
) -> End {
    let mut eth = [0u8; 1600];
    let mut plain = [0u8; 1600];
    let mut pending: Option<Pending> = None;
    // `curr_rx_ppdu_cnt` (none before the first frame)
    let mut curr: Option<u8> = None;
    loop {
        let n = match rx.recv(buf).await {
            Ok(n) => n,
            Err(e) => {
                log::warn!("ax: bulk IN {e:?}", e = Brief(&e));
                return End::BulkIn;
            }
        };
        for p in RxIter::new(&buf[..n]) {
            let d = RxDesc::parse(p.desc);
            match p.pkt_type {
                PKT_PPDU_STAT => {
                    let ppdu = parse_ppdu_status(&d, p.payload);
                    if let Some(ph) = &ppdu {
                        station_stats(st, ph);
                    }
                    // rtw89_core_rx_pending_skb / rtw89_core_rx_ppdu_match
                    let matched = pending
                        .as_ref()
                        .is_some_and(|w| curr == Some(d.ppdu_cnt) && w.rate == d.data_rate);
                    let dbm = match ppdu {
                        Some(ph) if matched => ph.signal_dbm(),
                        _ => NO_SIGNAL,
                    };
                    flush(shared, &mut pending, dbm);
                }
                PKT_WIFI => {
                    if curr != Some(d.ppdu_cnt) {
                        flush(shared, &mut pending, NO_SIGNAL);
                        curr = Some(d.ppdu_cnt);
                    }
                    if d.crc32_err || d.icv_err {
                        continue;
                    }
                    let Some(f) = p
                        .payload
                        .len()
                        .checked_sub(FCS_LEN)
                        .map(|l| &p.payload[..l])
                    else {
                        continue;
                    };
                    let Some(&fc) = f.first() else { continue };
                    let protected = f.get(1).is_some_and(|b| b & 0x40 != 0);
                    let is_ap = st.ap.borrow().is_some();
                    // packet number of protected unicast data: replay-checked
                    // where it leaves Block Ack reordering (per TID)
                    let mut data_pn: Option<u64> = None;
                    let f = if protected {
                        // `RX_FLAG_DECRYPTED` unless left to software
                        let hw = d.hw_dec && !d.sw_dec;
                        let Some((n, pn)) = open_rx(st, f, hw, *mac, &mut plain) else {
                            continue;
                        };
                        data_pn = pn;
                        &plain[..n]
                    } else {
                        f
                    };
                    match fc & 0x0C {
                        0x00 => {
                            let Ok(frame) = MgmtFrame::from_slice(f) else {
                                continue;
                            };
                            if d.wants_ppdu() {
                                flush(shared, &mut pending, NO_SIGNAL);
                                pending = Some(Pending {
                                    frame,
                                    rate: d.data_rate,
                                });
                            } else {
                                let _ = shared.mgmt_rx.try_send((frame, NO_SIGNAL));
                            }
                        }
                        0x08 if is_ap => ap_data_rx(shared, f, protected, *mac, st, net, &mut eth),
                        0x08 => {
                            let rx = DataRx {
                                protected,
                                pn: data_pn,
                            };
                            data_rx(shared, f, rx, *mac, st, net, &mut eth, rearm);
                        }
                        _ => {}
                    }
                }
                // firmware messages: not used by the station yet
                _ => {}
            }
        }
        // a frame whose status comes with the next transfer stays waiting
    }
}

/// Plaintext of a protected frame into `plain` (`None` = drop): a
/// client's frame checked against its counter (Soft-AP); the station's
/// unicast data comes with its packet number, replay-checked later per TID,
/// everything else is checked here.
fn open_rx(
    st: &State,
    f: &[u8],
    hw: bool,
    mac: [u8; 6],
    plain: &mut [u8],
) -> Option<(usize, Option<u64>)> {
    if let Some(a) = st.ap.borrow_mut().as_mut() {
        let peer = a.peer(f.get(10..16).unwrap_or(&[]))?;
        return unprotect(f, hw, peer.tk, &mut peer.rx_pn, plain).map(|n| (n, None));
    }
    let mut k = st.keys.borrow_mut();
    let (key, class) = sta_rx_key(f, &k, mac)?;
    let (n, pn) = open(f, hw, key, plain)?;
    if let RxPn::Data(_) = class {
        return Some((n, Some(pn)));
    }
    k.accept(class, pn).then_some((n, None))
}

/// Protection of a received data frame.
#[derive(Clone, Copy)]
struct DataRx {
    /// Arrived encrypted.
    protected: bool,
    /// Its CCMP packet number, not yet replay-checked.
    pn: Option<u64>,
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

/// A data frame from the AP (From-DS): EAPOL to the SME, the rest to the
/// stack once the port is open (`QoS` data of a Block Ack session through
/// the reorder buffer). The packet number is checked per TID where the
/// frame leaves for the stack or the SME.
#[allow(clippy::too_many_arguments, reason = "the receive loop's state")]
fn data_rx<const RX: usize, const TX: usize>(
    shared: &Shared,
    f: &[u8],
    rx: DataRx,
    mac: [u8; 6],
    st: &State,
    net: &NetBridge<RX, TX>,
    eth: &mut [u8],
    rearm: &Signal<M, ()>,
) {
    let l = st.link.get();
    let Some(bssid) = l.map(|l| l.bssid).or(st.joined.get()) else {
        return;
    };
    if f.get(1).is_none_or(|b| b & 0x03 != 0x02) || f.get(10..16) != Some(&bssid[..]) {
        return;
    }
    let Some(d) = parse_data(f, 0) else { return };
    if d.frag != 0 || d.more_frag {
        return;
    }
    // With a pairwise key in, unencrypted data is dropped (mac80211
    // `ieee80211_drop_unencrypted`), EAPOL too (`wpa_supplicant` 2.11: no
    // injected message 1 once the pairwise key is in); during the first
    // handshake (no key yet) it passes.
    let clear_ok = rx.protected || st.keys.borrow().tk.is_none();
    let port = l.is_some_and(|l| l.port) && clear_ok;
    if f.get(4..10) == Some(&mac[..]) {
        st.count(false, f.len());
    }
    let class = RxPn::Data(data_tid(f));
    let fresh = |pn: Option<u64>| pn.is_none_or(|pn| st.keys.borrow_mut().accept(class, pn));
    let to_stack = |eth: &[u8], reorder: bool, pn: Option<u64>| {
        if eth[12..14] == ETHERTYPE_EAPOL {
            if clear_ok
                && fresh(pn)
                && let Ok(e) = EapolFrame::from_slice(eth)
            {
                let _ = shared.eapol_rx.try_send(e);
            }
        } else if port && reorder && shared.rq.lock(|q| q.borrow().active(d.tid)) {
            shared.rq.lock(|q| {
                q.borrow_mut().push(d.tid, d.seq, eth, pn, &mut |e| {
                    deliver_checked(&st.keys, net, e);
                });
            });
            rearm.signal(());
        } else if port && fresh(pn) {
            let _ = net.deliver(eth);
        }
    };
    if d.amsdu {
        // the MPDU's packet number checked once for all subframes
        if !fresh(rx.pn) {
            return;
        }
        for sub in Amsdu::new(d.body) {
            if sub.sa != mac
                && let Some(m) = snap_to_ethernet(&sub.da, &sub.sa, sub.llc, eth)
            {
                // A-MSDU only outside Block Ack (ADDBA response)
                to_stack(&eth[..m], false, None);
            }
        }
        return;
    }
    // own multicast echoed by the AP (mac80211)
    if d.sa == mac {
        return;
    }
    let qos = f.first().is_some_and(|b| b & 0x80 != 0);
    if let Some(m) = snap_to_ethernet(&d.da, &d.sa, d.body, eth) {
        to_stack(&eth[..m], qos, rx.pn);
    }
}

/// A data frame from a client of the Soft-AP (To-DS to us): EAPOL to the
/// SME, the rest to the stack once its port is open (unencrypted data
/// dropped once it has a key).
fn ap_data_rx<const RX: usize, const TX: usize>(
    shared: &Shared,
    f: &[u8],
    protected: bool,
    mac: [u8; 6],
    st: &State,
    net: &NetBridge<RX, TX>,
    eth: &mut [u8],
) {
    if f.get(1).is_none_or(|b| b & 0x03 != 0x01) || f.get(4..10) != Some(&mac[..]) {
        return;
    }
    let Some((port, keyed)) = st
        .ap
        .borrow_mut()
        .as_mut()
        .and_then(|a| a.peer(f.get(10..16)?))
        .map(|p| (p.port, p.tk.is_some()))
    else {
        return;
    };
    let Some(d) = parse_data(f, 0) else { return };
    if d.amsdu || d.frag != 0 || d.more_frag {
        return;
    }
    let Some(m) = snap_to_ethernet(&d.da, &d.sa, d.body, eth) else {
        return;
    };
    if eth[12..14] == ETHERTYPE_EAPOL {
        if let Ok(e) = EapolFrame::from_slice(&eth[..m]) {
            let _ = shared.eapol_rx.try_send(e);
        }
    } else if port && (protected || !keyed) {
        let _ = net.deliver(&eth[..m]);
    }
}

/// Bulk OUT: frames of the SME first, then data while the port is open
/// and the radio on the AP's channel.
async fn transmit<B: BulkOut, const RX: usize, const TX: usize>(
    shared: &Shared,
    pipe: &Mutex<NoopRawMutex, &mut B>,
    mac: &[u8; 6],
    st: &State,
    net: &NetBridge<RX, TX>,
) -> End {
    let mut buf = [0u8; DESC_LEN + 1700];
    let mut seq = 0u16;
    loop {
        let mut eapol = false;
        let frame = &mut buf[DESC_LEN..];
        let built = match select(shared.out.receive(), net.next_tx_through(&st.gate)).await {
            Either::First((m, Out::Mgmt)) => {
                let n = m.len().min(frame.len());
                frame[..n].copy_from_slice(&m[..n]);
                // to a client of ours: its MAC ID (rtw89 `sta` of the frame)
                let id = st
                    .ap
                    .borrow()
                    .as_ref()
                    .map_or(MAC_ID, |a| a.mac_id(m.get(4..10).unwrap_or(&[])));
                Some((TxDesc::mgmt(&frame[..n], id, st.mgmt_rate.get()), n))
            }
            Either::First((m, Out::MgmtProtected)) => {
                let n = st.keys.borrow_mut().protect_mgmt(&m, frame);
                n.map(|n| (TxDesc::mgmt(&frame[..n], MAC_ID, st.mgmt_rate.get()), n))
            }
            Either::First((e, Out::Eapol { protect })) => {
                eapol = true;
                let mut a = st.ap.borrow_mut();
                match a.as_mut() {
                    Some(a) => ap_frame(a, &e, *mac, &mut seq, frame, true),
                    None => data_frame(st, st.link.get(), &e, &mut seq, frame, true, protect),
                }
            }
            Either::Second(e) if st.ap.borrow().is_some() => {
                let mut a = st.ap.borrow_mut();
                match a.as_mut() {
                    Some(a) if e.get(6..12) == Some(&mac[..]) => {
                        ap_frame(a, &e, *mac, &mut seq, frame, false)
                    }
                    _ => None,
                }
            }
            Either::Second(e) => {
                let l = st.link.get().filter(|l| l.port);
                let protect = st.keys.borrow().tk.is_some();
                if e.first().is_some_and(|b| b & 1 == 0) {
                    st.count(true, e.len());
                }
                if e.get(6..12) == Some(&mac[..]) {
                    data_frame(st, l, &e, &mut seq, frame, false, protect)
                } else {
                    None
                }
            }
        };
        let Some((desc, len)) = built else {
            if eapol {
                shared.sent.signal(());
            }
            continue;
        };
        let Some(ep) = trx::bulkout_index(desc.ch_dma) else {
            return End::BulkOut;
        };
        let d = desc.fill(&mut buf);
        let r = pipe.lock().await.send(ep, &buf[..d + len]).await;
        if eapol {
            shared.sent.signal(());
        }
        if let Err(e) = r {
            log::warn!("ax: bulk OUT {e:?}", e = Brief(&e));
            return End::BulkOut;
        }
    }
}

/// 802.11 data frame to the AP from an Ethernet frame (`QoS` data with a
/// WMM AP); EAPOL on TID 7 (mac80211 control port priority), the rest on
/// TID 0; `protect`: CCMP header with the next PN, hardware encryption
/// with the pairwise key.
fn data_frame(
    st: &State,
    l: Option<Link>,
    eth: &[u8],
    seq: &mut u16,
    frame: &mut [u8],
    eapol: bool,
    protect: bool,
) -> Option<(TxDesc, usize)> {
    let l = l?;
    let tid = if eapol { 7 } else { 0 };
    let mut n = if l.qos {
        ethernet_to_qos_data(eth, &l.bssid, *seq, tid, frame)?
    } else {
        ethernet_to_data(eth, &l.bssid, *seq, frame)?
    };
    *seq = (*seq + 1) & 0x0FFF;
    if !protect {
        return Some((TxDesc::data(&frame[..n], tid, MAC_ID, l.lowest, eapol), n));
    }
    let pn = {
        let mut k = st.keys.borrow_mut();
        k.tk?;
        k.next_pn()
    };
    n = add_ccmp_header(frame, n, pn, 0)?;
    // `hdr_llc_len` stays the 802.11 header (`ieee80211_hdrlen`).
    let desc = TxDesc::data(&frame[..n], tid, MAC_ID, l.lowest, eapol);
    Some((desc.encrypted(PAIRWISE_SEC_CAM), n))
}

/// 802.11 data frame from the Soft-AP (From-DS) for an Ethernet frame:
/// unicast to a client with its MAC ID, rate floor and pairwise key once
/// its port is open (EAPOL before, unencrypted, TID 7); group-addressed
/// once any port is open, with the group key, MAC ID of the AP, fixed
/// CCK 1M.
fn ap_frame(
    a: &mut ApState,
    eth: &[u8],
    bssid: [u8; 6],
    seq: &mut u16,
    frame: &mut [u8],
    eapol: bool,
) -> Option<(TxDesc, usize)> {
    let da = eth.get(0..6)?;
    let mut n = ethernet_to_data_from_ds(eth, &bssid, *seq, frame)?;
    let desc = if da[0] & 1 != 0 {
        if eapol || !a.peers.iter().any(|p| p.port) {
            return None;
        }
        *seq = (*seq + 1) & 0x0FFF;
        let fixed = |d: TxDesc| TxDesc {
            use_rate: true,
            dis_data_fb: true,
            data_rate: RATE_CCK1,
            ..d
        };
        match a.group {
            Some((i, _)) => {
                a.group_pn += 1;
                n = add_ccmp_header(frame, n, a.group_pn, i)?;
                fixed(TxDesc::data(&frame[..n], 0, MAC_ID, RATE_CCK1, false))
                    .encrypted(role::GROUP_SEC_CAM + i)
            }
            None => fixed(TxDesc::data(&frame[..n], 0, MAC_ID, RATE_CCK1, false)),
        }
    } else {
        let p = a.peer(da)?;
        if !p.port && !eapol {
            return None;
        }
        *seq = (*seq + 1) & 0x0FFF;
        let tid = if eapol { 7 } else { 0 };
        if !eapol && p.tk.is_some() {
            p.tx_pn += 1;
            n = add_ccmp_header(frame, n, p.tx_pn, 0)?;
            TxDesc::data(&frame[..n], tid, p.c.mac_id, p.lowest, false)
                .encrypted(ap::client_sec_cam(p.c.mac_id))
        } else {
            TxDesc::data(&frame[..n], tid, p.c.mac_id, p.lowest, eapol)
        }
    };
    Some((desc, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowest_rate_is_first_bit() {
        assert_eq!(lowest_rate(0), RATE_CCK1);
        assert_eq!(lowest_rate(0b1111), RATE_CCK1);
        // OFDM only (bits 4..): 6 Mb/s
        assert_eq!(lowest_rate(0xFF0), trx::RATE_OFDM6);
    }
}
