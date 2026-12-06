//! Station SME for `SoftMAC` dongles (plan v1b D26–D32: RTL8811AU now,
//! RTL8852BU later): what mac80211 does for a station, reduced to scan,
//! Open System authentication, association and link supervision. The chip
//! side implements [`Radio`]; frames and parsers are pure functions.
//!
//! Scope: legacy rates (11a/b/g); open networks (WR3); WPA2-PSK /
//! PSK-SHA256 with CCMP and PMF (WR4: 4-way and group handshakes with
//! [`longfred_wpa::Supplicant`], keys to the radio, BIP and SA Query as
//! mac80211 does them for a station). FT, 802.11k/v (WR5), HT/VHT and `QoS`
//! (WR7) and WPA3-SAE / FT-SAE (WR8, [`connect_auth`]) extend the same flow.

use embassy_time::{Duration, Instant, Timer, with_timeout};
use heapless::{String, Vec};
use longfred_wpa::Supplicant;
use longfred_wpa::bip;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::SuppEvent;
use longfred_wpa::ft;
use longfred_wpa::rsn::{self, CAP_MFPC, Igtk, RsnInfo};
use longfred_wpa::sae::{self, Sae, SaeError};

use crate::phy::{self, ChanDef, PhyCaps, PhyInfo};
use crate::roam::{self, Action, Neighbors, STA_CAPS};

use crate::mgmt::{W, find_ie};
use crate::outline::outlined;

/// Largest management frame handled (beacons with many elements).
pub const MGMT_MAX: usize = 1024;
/// One received or transmitted management frame.
pub type MgmtFrame = Vec<u8, MGMT_MAX>;

/// Rates of 2.4 GHz in 500 kb/s units (mac80211 `bitrates` order: bit `i`
/// of a rate bitmap = entry `i`).
pub const RATES_2G: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
/// Rates of 5 GHz.
pub const RATES_5G: [u8; 8] = [12, 18, 24, 36, 48, 72, 96, 108];

/// Channels scanned (regulatory domain EU/ETSI, plan O10): 2.4 GHz 1–13
/// active; 5 GHz 36–48 active, 52–64 and 100–140 passive (DFS).
pub const CHANNELS_EU: [u8; 32] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112,
    116, 120, 124, 128, 132, 136, 140,
];

/// Channel time when sending probe requests / listening only.
pub const ACTIVE_DWELL: Duration = Duration::from_millis(40);
pub const PASSIVE_DWELL: Duration = Duration::from_millis(110);
/// Authentication / association response timeout and tries (mac80211
/// `IEEE80211_AUTH_TIMEOUT` 200 ms, 3 tries).
pub const RESPONSE_TIMEOUT: Duration = Duration::from_millis(200);
pub const TRIES: u8 = 3;
/// Link lost after this long without a beacon of the AP.
pub const BEACON_LOSS: Duration = Duration::from_secs(3);
/// Time for the Null frame to leave before the radio tunes away (mac80211
/// flushes the queues there).
pub const OFF_CHANNEL_GRACE: Duration = Duration::from_millis(10);

/// `DFS` channel (passive scan, no probe requests).
#[must_use]
pub const fn is_dfs(ch: u8) -> bool {
    matches!(ch, 52..=144)
}

/// A BSS seen in a beacon or probe response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bss {
    pub ssid: String<32>,
    pub bssid: [u8; 6],
    pub channel: u8,
    /// Signal (dBm) of the last frame.
    pub rssi: i8,
    pub capability: u16,
    pub beacon_int: u16,
    /// Rate bitmap of the band (see [`RATES_2G`] / [`RATES_5G`]).
    pub rates: u16,
    /// Basic rates of the BSS, same bit order.
    pub basic: u16,
    /// RSN element (empty = open network).
    pub rsne: Vec<u8, 64>,
    /// Mobility Domain element (802.11r).
    pub mde: Option<[u8; 5]>,
    /// The AP answers neighbor report requests (RM capabilities).
    pub rm_neighbor: bool,
    /// HT / VHT / WMM of the AP.
    pub phy: PhyInfo,
    /// SAE hash-to-element supported (RSNXE) / required (BSS membership
    /// selector) by the AP.
    pub h2e: bool,
    pub h2e_only: bool,
    /// The AP's RSN extension element (empty = none), for the message 3
    /// check of SAE.
    pub rsnxe: Vec<u8, 16>,
}

impl Bss {
    /// 5 GHz BSS.
    #[must_use]
    pub const fn is_5g(&self) -> bool {
        self.channel > 14
    }

    /// Operating channel with this BSS for a station with `caps`.
    #[must_use]
    pub fn chandef(&self, caps: Option<&PhyCaps>) -> ChanDef {
        phy::chandef(&self.phy, self.channel, caps)
    }

    /// Mobility domain when the BSS offers FT-PSK or FT-SAE.
    #[must_use]
    pub fn ft_mdid(&self) -> Option<[u8; 2]> {
        let info = RsnInfo::parse(&self.rsne)?;
        if !info.has_akm(rsn::suite::AKM_FT_PSK) && !info.has_akm(rsn::suite::AKM_FT_SAE) {
            return None;
        }
        self.mde.and_then(|m| ft::parse_mde(&m)).map(|(id, _)| id)
    }

    /// WPA3 possible: the AP offers SAE / FT-SAE with CCMP and PMF
    /// ([`connect_sae`]; transition networks too).
    #[must_use]
    pub fn wpa3(&self) -> bool {
        RsnInfo::parse(&self.rsne)
            .is_some_and(|i| rsn::select_sae(&i, self.mde.is_some()).is_some())
    }

    /// Open network (no privacy bit, no RSN).
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.rsne.is_empty() && self.capability & CAP_PRIVACY == 0
    }
}

const CAP_ESS: u16 = 1 << 0;
const CAP_PRIVACY: u16 = 1 << 4;
const CAP_SHORT_PREAMBLE: u16 = 1 << 5;
const CAP_SHORT_SLOT: u16 = 1 << 10;

/// Rates of an element list as a band bitmap: `(supported, basic)`.
#[must_use]
pub fn rate_bitmap(ies: &[u8], g5: bool) -> (u16, u16) {
    let table: &[u8] = if g5 { &RATES_5G } else { &RATES_2G };
    let (mut all, mut basic) = (0u16, 0u16);
    for id in [1, 50] {
        for &r in find_ie(ies, id).unwrap_or(&[]) {
            if let Some(i) = table.iter().position(|&t| t == r & 0x7F) {
                all |= 1 << i;
                if r & 0x80 != 0 {
                    basic |= 1 << i;
                }
            }
        }
    }
    (all, basic)
}

/// Parse a beacon (`0x80`) or probe response (`0x50`) received on
/// channel `ch` with power `rssi` (the DS parameter set wins over `ch`).
#[must_use]
pub fn parse_bss(f: &[u8], ch: u8, rssi: i8) -> Option<Bss> {
    if !matches!(*f.first()?, 0x80 | 0x50) {
        return None;
    }
    let bssid: [u8; 6] = f.get(16..22)?.try_into().ok()?;
    let body = f.get(24..)?;
    let beacon_int = u16::from_le_bytes(body.get(8..10)?.try_into().ok()?);
    let capability = u16::from_le_bytes(body.get(10..12)?.try_into().ok()?);
    let ies = body.get(12..)?;
    let ssid = find_ie(ies, 0).unwrap_or(&[]);
    let channel = find_ie(ies, 3)
        .and_then(|d| d.first().copied())
        .or_else(|| find_ie(ies, 61).and_then(|h| h.first().copied()))
        .unwrap_or(ch);
    let (rates, basic) = rate_bitmap(ies, channel > 14);
    let mut s = String::new();
    // Non-UTF-8 SSIDs are kept as empty names (hidden in lists).
    if let Ok(t) = core::str::from_utf8(ssid) {
        let _ = s.push_str(t);
    }
    let mut rsne = Vec::new();
    if let Some(r) = find_ie(ies, 48) {
        let _ = rsne.push(48);
        let _ = rsne.push(u8::try_from(r.len()).unwrap_or(0));
        let _ = rsne.extend_from_slice(r);
    }
    let mde = find_ie(ies, ft::MDE_ID).and_then(|m| {
        let b: [u8; 3] = m.try_into().ok()?;
        Some(ft::mde([b[0], b[1]], b[2]))
    });
    let rm_neighbor = find_ie(ies, 70)
        .and_then(|r| r.first())
        .is_some_and(|b| b & 0x02 != 0);
    let ext_caps = find_ie(ies, sae::EID_RSNX);
    let (h2e_a, only_a) = sae::ap_h2e(ext_caps, find_ie(ies, 1).unwrap_or(&[]));
    let (h2e_b, only_b) = sae::ap_h2e(None, find_ie(ies, 50).unwrap_or(&[]));
    Some(Bss {
        ssid: s,
        bssid,
        channel,
        rssi,
        capability,
        beacon_int,
        rates,
        basic,
        rsne,
        mde,
        rm_neighbor,
        phy: phy::parse(ies),
        h2e: h2e_a || h2e_b,
        h2e_only: only_a || only_b,
        rsnxe: ext_caps
            .and_then(|r| {
                let mut v = Vec::new();
                v.extend_from_slice(&[sae::EID_RSNX, u8::try_from(r.len()).ok()?])
                    .ok()?;
                v.extend_from_slice(r).ok()?;
                Some(v)
            })
            .unwrap_or_default(),
    })
}

fn rates_ie(w: &mut W<'_>, g5: bool, basic: u16) -> Option<()> {
    let table: &[u8] = if g5 { &RATES_5G } else { &RATES_2G };
    let mut r: Vec<u8, 12> = Vec::new();
    for (i, &t) in table.iter().enumerate() {
        let _ = r.push(if basic & 1 << i != 0 { t | 0x80 } else { t });
    }
    let (a, b) = r.split_at(r.len().min(8));
    w.ie(1, a)?;
    if !b.is_empty() {
        w.ie(50, b)?;
    }
    Some(())
}

/// Probe request (broadcast or directed SSID).
#[must_use]
pub fn probe_request(sa: &[u8; 6], ssid: &[u8], g5: bool, out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0x40, [0xFF; 6], *sa, [0xFF; 6])?;
    w.ie(0, ssid)?;
    rates_ie(&mut w, g5, 0)?;
    Some(w.n)
}

/// Open System authentication request (sequence 1).
#[must_use]
pub fn auth_request(sa: &[u8; 6], bssid: &[u8; 6], out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xB0, *bssid, *sa, *bssid)?;
    w.put(&[0, 0, 1, 0, 0, 0])?;
    Some(w.n)
}

/// Listen interval announced (beacons).
pub const LISTEN_INTERVAL: u16 = 10;

/// Association request for `bss` (`extra` = further elements, e.g. RSN).
#[must_use]
pub fn assoc_request(sa: &[u8; 6], bss: &Bss, extra: &[u8], out: &mut [u8]) -> Option<usize> {
    assoc_like(*sa, bss, None, extra, out)
}

/// Reassociation request (`current` = the AP being left).
#[must_use]
pub fn reassoc_request(
    sa: &[u8; 6],
    bss: &Bss,
    current: [u8; 6],
    extra: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    assoc_like(*sa, bss, Some(current), extra, out)
}

fn assoc_like(
    sa: [u8; 6],
    bss: &Bss,
    current: Option<[u8; 6]>,
    extra: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(
        if current.is_some() { 0x20 } else { 0x00 },
        bss.bssid,
        sa,
        bss.bssid,
    )?;
    let mut cap = CAP_ESS | bss.capability & CAP_PRIVACY;
    if !bss.is_5g() {
        cap |= bss.capability & (CAP_SHORT_PREAMBLE | CAP_SHORT_SLOT);
    }
    w.put(&cap.to_le_bytes())?;
    w.put(&LISTEN_INTERVAL.to_le_bytes())?;
    if let Some(c) = current {
        w.put(&c)?;
    }
    w.ie(0, bss.ssid.as_bytes())?;
    rates_ie(&mut w, bss.is_5g(), bss.basic)?;
    w.put(extra)?;
    Some(w.n)
}

/// Deauthentication of the AP (station side).
#[must_use]
pub fn deauth_to_ap(sa: &[u8; 6], bssid: &[u8; 6], reason: u16, out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xC0, *bssid, *sa, *bssid)?;
    w.put(&reason.to_le_bytes())?;
    Some(w.n)
}

/// Null data frame To-DS to the AP with the power management bit `pm`
/// (mac80211 `ieee80211_nullfunc_get`): with it set the AP buffers our
/// frames. Sent like a management frame (rtw88 / rtw89 queue it as one).
#[must_use]
pub fn null_data(sa: &[u8; 6], bssid: &[u8; 6], pm: bool, out: &mut [u8]) -> Option<usize> {
    let o = out.get_mut(..24)?;
    o.fill(0);
    o[0] = 0x48;
    o[1] = 0x01 | if pm { 0x10 } else { 0 };
    o[4..10].copy_from_slice(bssid);
    o[10..16].copy_from_slice(sa);
    o[16..22].copy_from_slice(bssid);
    Some(24)
}

/// Management frame received as a station.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaIn<'a> {
    /// Beacon or probe response (parse with [`parse_bss`]).
    Bss {
        bssid: [u8; 6],
        beacon: bool,
    },
    Auth {
        bssid: [u8; 6],
        alg: u16,
        seq: u16,
        status: u16,
        ies: &'a [u8],
    },
    AssocResp {
        bssid: [u8; 6],
        status: u16,
        aid: u16,
        ies: &'a [u8],
    },
    /// Deauthentication or disassociation from `bssid`.
    Leave {
        bssid: [u8; 6],
        reason: u16,
    },
    Other,
}

/// Classify a management frame addressed to a station.
#[must_use]
pub fn parse_sta(f: &[u8]) -> StaIn<'_> {
    sta_in(f).unwrap_or(StaIn::Other)
}

fn sta_in(f: &[u8]) -> Option<StaIn<'_>> {
    let bssid: [u8; 6] = f.get(16..22)?.try_into().ok()?;
    let body = f.get(24..)?;
    let u = |i: usize| -> Option<u16> {
        Some(u16::from_le_bytes(body.get(i..i + 2)?.try_into().ok()?))
    };
    Some(match *f.first()? {
        0x80 => StaIn::Bss {
            bssid,
            beacon: true,
        },
        0x50 => StaIn::Bss {
            bssid,
            beacon: false,
        },
        0xB0 => StaIn::Auth {
            bssid,
            alg: u(0)?,
            seq: u(2)?,
            status: u(4)?,
            ies: body.get(6..).unwrap_or(&[]),
        },
        0x10 | 0x30 => StaIn::AssocResp {
            bssid,
            status: u(2)?,
            aid: u(4)? & 0x3FFF,
            ies: body.get(6..)?,
        },
        0xA0 | 0xC0 => StaIn::Leave {
            bssid,
            reason: u(0)?,
        },
        _ => StaIn::Other,
    })
}

/// EAPOL frame as Ethernet (`DA SA 0x888E body`).
pub type EapolFrame = Vec<u8, 512>;
/// EAPOL ethertype.
pub const ETHERTYPE_EAPOL: [u8; 2] = [0x88, 0x8E];

/// A frame for the SME ([`Radio::rx`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "no heap; one frame at a time, moved through channels by value"
)]
pub enum Received {
    Mgmt(MgmtFrame, i8),
    Eapol(EapolFrame),
}

/// Key for the radio's hardware encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Pairwise CCMP key of the AP.
    Pairwise([u8; 16]),
    /// Group CCMP key (index 1–3).
    Group { index: u8, key: [u8; 16] },
}

/// What the SME needs from a `SoftMAC` chip.
///
/// Received management frames with the protected bit set have been
/// decrypted and verified by the radio (CCMP header and MIC removed);
/// frames that failed are dropped by it.
#[allow(async_fn_in_trait, reason = "single-threaded embassy executor")]
pub trait Radio {
    type Error: core::fmt::Debug;

    /// Own MAC address.
    fn mac(&self) -> [u8; 6];
    /// Tune to `ch` (20 MHz).
    async fn set_channel(&mut self, ch: u8) -> Result<(), Self::Error>;
    /// Scan mode on/off (BSSID filters off, receive gain for coverage).
    async fn scan_mode(&mut self, on: bool) -> Result<(), Self::Error>;
    /// Send a management frame (lowest rate).
    async fn tx_mgmt(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
    /// Send a robust management frame protected with the pairwise key
    /// (PMF; mac80211 `SW_MGMT_TX`).
    async fn tx_mgmt_protected(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
    /// Next received management frame and its signal (dBm).
    async fn rx_mgmt(&mut self) -> Result<(MgmtFrame, i8), Self::Error>;
    /// Send an EAPOL frame to the AP (`protect` once the pairwise key is in).
    async fn tx_eapol(&mut self, eth: &[u8], protect: bool) -> Result<(), Self::Error>;
    /// Next EAPOL frame from the AP.
    async fn rx_eapol(&mut self) -> Result<EapolFrame, Self::Error>;
    /// Whichever comes first: a management or an EAPOL frame.
    async fn rx(&mut self) -> Result<Received, Self::Error>;
    /// Install a key.
    async fn set_key(&mut self, key: &Key) -> Result<(), Self::Error>;
    /// Controlled port open: data to and from the network stack.
    async fn port_open(&mut self) -> Result<(), Self::Error>;
    /// Prepare to join `bss`: its channel, BSSID filter, calibration.
    async fn join(&mut self, bss: &Bss) -> Result<(), Self::Error>;
    /// Associated with `aid`: link state, rate adaptation; only EAPOL
    /// passes until [`Radio::port_open`].
    async fn associated(&mut self, bss: &Bss, aid: u16) -> Result<(), Self::Error>;
    /// Link down (data path off, keys removed, firmware told).
    async fn leave(&mut self) -> Result<(), Self::Error>;
    /// HT / VHT capabilities of the chip (`None` = legacy rates only).
    fn phy_caps(&self) -> Option<PhyCaps> {
        None
    }
    /// Block Ack receive session for `tid` started (`Some((ssn, buffer))`)
    /// or stopped: reordering in the radio's data path.
    async fn rx_ba(&mut self, tid: u8, start: Option<(u16, u16)>) -> Result<(), Self::Error> {
        let _ = (tid, start);
        Ok(())
    }
}

/// Our elements after RSNE / MDE: RM and extended capabilities, then HT /
/// VHT / WMM when the BSS does HT.
fn sta_extra<R: Radio, const N: usize>(radio: &R, bss: &Bss, out: &mut Vec<u8, N>) {
    let _ = out.extend_from_slice(&STA_CAPS);
    if let Some(c) = radio.phy_caps() {
        phy::sta_elems(&c, &bss.phy, &bss.chandef(Some(&c)), out);
    }
}

/// Scan result table (strongest frame per BSSID).
pub type ScanTable = Vec<Bss, 24>;

fn note(out: &mut ScanTable, b: Bss) {
    if let Some(e) = out.iter_mut().find(|e| e.bssid == b.bssid) {
        if b.rssi > e.rssi || e.ssid.is_empty() {
            *e = b;
        }
        return;
    }
    if let Err(b) = out.push(b) {
        // Full: the weakest entry gives way to a stronger one.
        if let Some(w) = out.iter_mut().min_by_key(|e| e.rssi)
            && w.rssi < b.rssi
        {
            *w = b;
        }
    }
}

/// Scan `channels` (probe for `ssid`, empty = wildcard, on non-DFS
/// channels) and collect BSSs into `out`.
///
/// # Errors
/// Radio error (scan mode is left on; the caller restarts the dongle).
pub async fn scan<R: Radio>(
    radio: &mut R,
    channels: &[u8],
    ssid: &[u8],
    out: &mut ScanTable,
) -> Result<(), R::Error> {
    scan_from(radio, None, channels, ssid, out).await
}

/// [`scan`] while associated with `home` (mac80211
/// `ieee80211_offchannel_stop_vifs`): scan mode holds our data, the AP is
/// told that we sleep (Null with the power management bit) so it buffers
/// our frames; [`return_to`] wakes us up on its channel. The radio stays
/// on the last channel scanned.
///
/// # Errors
/// Radio error, as [`scan`].
pub async fn scan_away<R: Radio>(
    radio: &mut R,
    home: &Bss,
    channels: &[u8],
    ssid: &[u8],
    out: &mut ScanTable,
) -> Result<(), R::Error> {
    scan_from(radio, Some(home), channels, ssid, out).await
}

async fn scan_from<R: Radio>(
    radio: &mut R,
    home: Option<&Bss>,
    channels: &[u8],
    ssid: &[u8],
    out: &mut ScanTable,
) -> Result<(), R::Error> {
    radio.scan_mode(true).await?;
    let mac = radio.mac();
    if let Some(b) = home {
        let mut buf = [0u8; 24];
        if let Some(n) = null_data(&mac, &b.bssid, true, &mut buf) {
            radio.tx_mgmt(&buf[..n]).await?;
            Timer::after(OFF_CHANNEL_GRACE).await;
        }
    }
    let mut buf = [0u8; 128];
    for &ch in channels {
        radio.set_channel(ch).await?;
        let dwell = if is_dfs(ch) {
            PASSIVE_DWELL
        } else {
            if let Some(n) = probe_request(&mac, ssid, ch > 14, &mut buf) {
                radio.tx_mgmt(&buf[..n]).await?;
            }
            ACTIVE_DWELL
        };
        let end = Instant::now() + dwell;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Ok(r) = with_timeout(left, radio.rx_mgmt()).await else {
                break;
            };
            let (f, rssi) = r?;
            if let Some(b) = parse_bss(&f, ch, rssi) {
                note(out, b);
            }
        }
    }
    radio.scan_mode(false).await
}

/// Why a join failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinError<E> {
    Radio(E),
    /// No answer after [`TRIES`].
    Timeout,
    /// Authentication refused (status code).
    Auth(u16),
    /// Association refused (status code).
    Assoc(u16),
    /// Frame did not fit.
    Frame,
}

impl<E> From<E> for JoinError<E> {
    fn from(e: E) -> Self {
        Self::Radio(e)
    }
}

/// Wait for a frame from `bssid` that `pick` accepts.
async fn wait_for<R: Radio, T>(
    radio: &mut R,
    bssid: &[u8; 6],
    mut pick: impl FnMut(StaIn<'_>) -> Option<T>,
) -> Result<Option<T>, R::Error> {
    let end = Instant::now() + RESPONSE_TIMEOUT;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let Ok(r) = with_timeout(left, radio.rx_mgmt()).await else {
            return Ok(None);
        };
        let (f, _) = r?;
        if f.get(4..10) != Some(&radio.mac()[..]) {
            continue;
        }
        match parse_sta(&f) {
            StaIn::Bss { .. } | StaIn::Other => {}
            s if sta_bssid(&s) == Some(*bssid) => {
                if let Some(t) = pick(s) {
                    return Ok(Some(t));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

const fn sta_bssid(s: &StaIn<'_>) -> Option<[u8; 6]> {
    match *s {
        StaIn::Bss { bssid, .. }
        | StaIn::Auth { bssid, .. }
        | StaIn::AssocResp { bssid, .. }
        | StaIn::Leave { bssid, .. } => Some(bssid),
        StaIn::Other => None,
    }
}

/// Authenticate (Open System) and associate with `bss`; on success the
/// radio is told ([`Radio::associated`]) and the AID returned. `extra` =
/// elements appended to the association request.
///
/// # Errors
/// See [`JoinError`]; the radio is left (`leave`) on failure.
pub async fn join<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    extra: &[u8],
) -> Result<u16, JoinError<R::Error>> {
    join_ies(radio, bss, extra).await.map(|(aid, _)| aid)
}

/// Password element for SAE with `bss` (H2E or hunting-and-pecking); a
/// few P-256 operations.
///
/// # Errors
/// [`SaeError::NoPwe`].
pub fn sae_pwe(
    bss_ssid: &[u8],
    password: &[u8],
    mac: &[u8; 6],
    bssid: &[u8; 6],
    h2e: bool,
) -> Result<sae::Pwe, SaeError> {
    if h2e {
        Ok(sae::pwe_from_pt(
            &sae::pt(bss_ssid, password, None),
            mac,
            bssid,
        ))
    } else {
        sae::pwe_hunting_and_pecking(password, mac, bssid)
    }
}

/// What an SAE Authentication frame from the AP means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaeStep {
    /// Not for this exchange (stale or reflected): keep waiting.
    Ignore,
    /// Send [`SaeExchange::frame`] again (commit with the AP's token).
    Again,
    /// Commit accepted: send the confirm ([`SaeExchange::frame`]).
    Next,
    /// Authenticated: PMK and PMKID.
    Done([u8; 32], [u8; 16]),
    /// Refused by the AP (status code).
    Refused(u16),
    /// Failed here (bad commit, wrong confirm).
    Failed(SaeError),
}

/// The station side of one SAE exchange, sans-IO: [`SaeExchange::frame`]
/// to send, [`SaeExchange::on_auth`] for each SAE frame of the AP
/// (`SoftMAC` SME and the AIC8800 external authentication).
pub struct SaeExchange {
    ex: Sae,
    mac: [u8; 6],
    bssid: [u8; 6],
    token: Vec<u8, 64>,
    confirm: Option<[u8; sae::CONFIRM_LEN]>,
}

impl SaeExchange {
    /// Start with `pwe` (see [`sae_pwe`]); `random` = hardware RNG.
    ///
    /// # Errors
    /// [`SaeError::Random`].
    pub fn new(
        pwe: &sae::Pwe,
        h2e: bool,
        mac: [u8; 6],
        bssid: [u8; 6],
        random: &mut dyn FnMut() -> [u8; 32],
    ) -> Result<Self, SaeError> {
        Ok(Self {
            ex: Sae::new(pwe, h2e, random)?,
            mac,
            bssid,
            token: Vec::new(),
            confirm: None,
        })
    }

    /// Authentication frame to send now (commit, or confirm after
    /// [`SaeStep::Next`]).
    #[must_use]
    pub fn frame(&self, out: &mut [u8]) -> Option<usize> {
        let mut w = W { out, n: 0 };
        w.header(0xB0, self.bssid, self.mac, self.bssid)?;
        w.put(&sae::ALG_SAE.to_le_bytes())?;
        if let Some(c) = &self.confirm {
            w.put(&sae::SEQ_CONFIRM.to_le_bytes())?;
            w.put(&[0, 0])?;
            w.put(c)?;
        } else {
            w.put(&sae::SEQ_COMMIT.to_le_bytes())?;
            w.put(&self.ex.commit_status().to_le_bytes())?;
            let mut body: Vec<u8, 192> = Vec::new();
            self.ex.write_commit(
                (!self.token.is_empty()).then_some(&self.token[..]),
                &mut body,
            )?;
            w.put(&body)?;
        }
        Some(w.n)
    }

    /// An SAE Authentication frame (`seq`, `status`, body after them) from
    /// the AP.
    pub fn on_auth(&mut self, seq: u16, status: u16, body: &[u8]) -> SaeStep {
        if self.confirm.is_none() {
            if seq != sae::SEQ_COMMIT {
                return SaeStep::Ignore;
            }
            if status == sae::STATUS_ANTI_CLOGGING_TOKEN_REQ {
                let Some(t) = sae::token_request(body, self.ex.h2e()) else {
                    return SaeStep::Refused(status);
                };
                self.token.clear();
                let _ = self.token.extend_from_slice(t);
                return SaeStep::Again;
            }
            if status != self.ex.commit_status() {
                return SaeStep::Refused(status);
            }
            return match self
                .ex
                .process_commit(body)
                .and_then(|()| self.ex.write_confirm())
            {
                Ok(c) => {
                    self.confirm = Some(c);
                    SaeStep::Next
                }
                Err(SaeError::Reflection) => SaeStep::Ignore,
                Err(e) => SaeStep::Failed(e),
            };
        }
        if seq != sae::SEQ_CONFIRM {
            return SaeStep::Ignore;
        }
        if status != 0 {
            return SaeStep::Refused(status);
        }
        match self.ex.check_confirm(body).map(|()| self.ex.pmk()) {
            Ok(Some((pmk, pmkid))) => SaeStep::Done(pmk, pmkid),
            Ok(None) | Err(_) => SaeStep::Failed(SaeError::Confirm),
        }
    }
}

/// SAE exchange with `bss` (the radio is on its channel): commit (again
/// with the AP's anti-clogging token when it asks), confirm. Returns PMK
/// and PMKID. `random` gives 32 bytes of a hardware RNG per call.
///
/// # Errors
/// [`ConnectError::Sae`], [`ConnectError::Join`] (refused, no answer),
/// [`ConnectError::Handshake`] (no confirm: wrong password, mostly).
async fn sae_auth<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    password: &[u8],
    h2e: bool,
    random: &mut dyn FnMut() -> [u8; 32],
) -> Result<([u8; 32], [u8; 16]), ConnectError<R::Error>> {
    let mac = radio.mac();
    let pwe =
        sae_pwe(bss.ssid.as_bytes(), password, &mac, &bss.bssid, h2e).map_err(ConnectError::Sae)?;
    embassy_futures::yield_now().await;
    let mut x = SaeExchange::new(&pwe, h2e, mac, bss.bssid, random).map_err(ConnectError::Sae)?;
    embassy_futures::yield_now().await;
    let mut buf = [0u8; 512];
    let mut sent = 0u8;
    let mut confirming = false;
    loop {
        if sent > TRIES {
            // An AP that does not like our confirm stays silent.
            return Err(if confirming {
                ConnectError::Handshake
            } else {
                ConnectError::Join(JoinError::Timeout)
            });
        }
        let n = x
            .frame(&mut buf)
            .ok_or(ConnectError::Join(JoinError::Frame))?;
        radio
            .tx_mgmt(&buf[..n])
            .await
            .map_err(ConnectError::Radio)?;
        sent += 1;
        let step = wait_for(radio, &bss.bssid, |s| match s {
            StaIn::Auth {
                alg: sae::ALG_SAE,
                seq,
                status,
                ies,
                ..
            } => Some(x.on_auth(seq, status, ies)).filter(|st| *st != SaeStep::Ignore),
            StaIn::Leave { reason, .. } => Some(SaeStep::Refused(reason.max(1))),
            _ => None,
        })
        .await
        .map_err(ConnectError::Radio)?;
        match step {
            None | Some(SaeStep::Ignore | SaeStep::Again) => {}
            Some(SaeStep::Next) => {
                confirming = true;
                sent = 0;
            }
            Some(SaeStep::Done(pmk, pmkid)) => return Ok((pmk, pmkid)),
            Some(SaeStep::Refused(st)) => return Err(ConnectError::Join(JoinError::Auth(st))),
            Some(SaeStep::Failed(e)) => return Err(ConnectError::Sae(e)),
        }
    }
}

/// Elements of a (re)association response.
pub type RespIes = Vec<u8, 384>;

/// As [`join`], also returning the association response's elements.
///
/// # Errors
/// See [`JoinError`]; the radio is left (`leave`) on failure.
pub async fn join_ies<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    extra: &[u8],
) -> Result<(u16, RespIes), JoinError<R::Error>> {
    let r = join_inner(radio, bss, extra).await;
    if r.is_err() {
        let _ = radio.leave().await;
    }
    r
}

async fn join_inner<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    extra: &[u8],
) -> Result<(u16, RespIes), JoinError<R::Error>> {
    radio.join(bss).await?;
    let mac = radio.mac();
    let mut buf = [0u8; 512];
    let mut authed = false;
    for _ in 0..TRIES {
        let n = auth_request(&mac, &bss.bssid, &mut buf).ok_or(JoinError::Frame)?;
        radio.tx_mgmt(&buf[..n]).await?;
        let got = wait_for(radio, &bss.bssid, |s| match s {
            StaIn::Auth {
                alg: 0,
                seq: 2,
                status,
                ..
            } => Some(Ok(status)),
            StaIn::Leave { reason, .. } => Some(Err(reason)),
            _ => None,
        })
        .await?;
        match got {
            Some(Ok(0)) => {
                authed = true;
                break;
            }
            Some(Ok(st) | Err(st)) => return Err(JoinError::Auth(st)),
            None => {}
        }
    }
    if !authed {
        return Err(JoinError::Timeout);
    }
    associate(radio, bss, extra).await
}

/// Association after a successful authentication (Open System or SAE).
async fn associate<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    extra: &[u8],
) -> Result<(u16, RespIes), JoinError<R::Error>> {
    let mac = radio.mac();
    let mut buf = [0u8; 512];
    for _ in 0..TRIES {
        let n = assoc_request(&mac, bss, extra, &mut buf).ok_or(JoinError::Frame)?;
        radio.tx_mgmt(&buf[..n]).await?;
        let got = wait_for(radio, &bss.bssid, |s| match s {
            StaIn::AssocResp {
                status, aid, ies, ..
            } => Some((
                status,
                aid,
                RespIes::from_slice(&ies[..ies.len().min(384)]).unwrap_or_default(),
            )),
            StaIn::Leave { reason, .. } => Some((reason.max(1), 0, RespIes::new())),
            _ => None,
        })
        .await?;
        match got {
            Some((0, aid, ies)) => {
                radio.associated(bss, aid).await?;
                return Ok((aid, ies));
            }
            Some((st, ..)) => return Err(JoinError::Assoc(st)),
            None => {}
        }
    }
    Err(JoinError::Timeout)
}

/// Why an association ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkLoss<E> {
    Radio(E),
    /// Deauthenticated / disassociated by the AP (reason code).
    Kicked(u16),
    /// No beacon for [`BEACON_LOSS`].
    BeaconLoss,
    /// The AP asked to move (802.11v BTM, accepted with the first
    /// candidate); roam to one of these, best first.
    Steered(Neighbors),
}

/// Supervision state of an association (kept across [`supervise`] calls,
/// which may be cancelled and resumed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkState {
    /// Last beacon of the AP.
    pub last_beacon: Instant,
    /// Signal of that beacon (dBm).
    pub rssi: i8,
    /// Neighbor report of the AP (802.11k), best first.
    pub neighbors: Neighbors,
}

impl LinkState {
    /// Fresh state at association.
    #[must_use]
    pub fn new(rssi: i8) -> Self {
        Self {
            last_beacon: Instant::now(),
            rssi,
            neighbors: Neighbors::new(),
        }
    }
}

/// Security state of an RSN association (kept for rekeys and PMF).
pub struct Rsn {
    sup: Supplicant,
    /// Management frame protection in use.
    pub pmf: bool,
    igtk: Option<Igtk>,
    /// Last BIP packet number accepted.
    ipn: u64,
    /// Our RSN element (without PMKID).
    own_rsne: Vec<u8, 64>,
}

impl Rsn {
    /// WPA3 (SAE / FT-SAE) association.
    #[must_use]
    pub fn sae(&self) -> bool {
        RsnInfo::parse(&self.own_rsne)
            .and_then(|i| i.akms.first().copied())
            .and_then(rsn::Akm::from_suite)
            .is_some_and(rsn::Akm::sae)
    }

    /// Mobility domain of an FT association (transitions possible).
    #[must_use]
    pub fn ft_mdid(&self) -> Option<[u8; 2]> {
        self.sup.ft_r0().map(|r| r.mdid)
    }
}

/// Why [`connect`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectError<E> {
    Join(JoinError<E>),
    Radio(E),
    /// Security the station does not do (WEP, SAE only, no CCMP, …).
    Unsupported,
    /// Protected network without a PMK.
    NoPmk,
    /// 4-way handshake did not finish in time (wrong passphrase, mostly).
    Handshake,
    /// SAE exchange failed (a confirm timeout is [`Self::Handshake`]).
    Sae(SaeError),
}

impl<E> From<JoinError<E>> for ConnectError<E> {
    fn from(e: JoinError<E>) -> Self {
        Self::Join(e)
    }
}

/// Total time for the 4-way handshake (the AP retransmits message 1 / 3).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);

fn eapol_eth(own: [u8; 6], ap: [u8; 6], body: &[u8]) -> Option<EapolFrame> {
    let mut e = EapolFrame::new();
    e.extend_from_slice(&ap).ok()?;
    e.extend_from_slice(&own).ok()?;
    e.extend_from_slice(&ETHERTYPE_EAPOL).ok()?;
    e.extend_from_slice(body).ok()?;
    Some(e)
}

/// Group key of a handshake as a radio key.
fn group_key(g: &rsn::Gtk) -> Option<Key> {
    Some(Key::Group {
        index: g.index,
        key: g.key.get(..16)?.try_into().ok()?,
    })
}

/// How to authenticate to a protected network.
pub enum Auth<'a> {
    /// WPA2-PSK / PSK-SHA256 / FT-PSK with this PMK (`None` for open
    /// networks).
    Psk(Option<[u8; 32]>),
    /// WPA3-SAE / FT-SAE: the password and 32 bytes of a hardware RNG per
    /// call.
    Sae(&'a [u8], &'a mut dyn FnMut() -> [u8; 32]),
}

/// Join `bss` and, for an RSN network, run the 4-way handshake with `pmk`
/// (`snonce` from the TRNG) and install the keys; the port is open on
/// success. `Ok(None)` = open network.
///
/// # Errors
/// [`ConnectError`]; the radio is left on failure.
pub async fn connect<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    pmk: Option<[u8; 32]>,
    snonce: [u8; 32],
) -> Result<Option<Rsn>, ConnectError<R::Error>> {
    connect_auth(radio, bss, Auth::Psk(pmk), snonce).await
}

/// WPA3: SAE authentication with `password`, association (FT-SAE when the
/// AP offers it with a mobility domain), 4-way handshake with the SAE PMK,
/// keys, port. Use when [`Bss::wpa3`].
///
/// # Errors
/// [`ConnectError`]; the radio is left on failure.
pub async fn connect_sae<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    password: &[u8],
    random: &mut dyn FnMut() -> [u8; 32],
    snonce: [u8; 32],
) -> Result<Rsn, ConnectError<R::Error>> {
    connect_auth(radio, bss, Auth::Sae(password, random), snonce)
        .await?
        .ok_or(ConnectError::Unsupported)
}

/// [`connect`] / [`connect_sae`] in one (one copy of the association and
/// handshake code per radio type).
///
/// # Errors
/// [`ConnectError`]; the radio is left on failure.
pub async fn connect_auth<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    auth: Auth<'_>,
    snonce: [u8; 32],
) -> Result<Option<Rsn>, ConnectError<R::Error>> {
    if bss.rsne.is_empty() {
        if bss.capability & CAP_PRIVACY != 0 || matches!(auth, Auth::Sae(..)) {
            return Err(ConnectError::Unsupported);
        }
        let mut extra: Vec<u8, 96> = Vec::new();
        sta_extra(radio, bss, &mut extra);
        join(radio, bss, &extra).await?;
        radio.port_open().await.map_err(ConnectError::Radio)?;
        return Ok(None);
    }
    let info = RsnInfo::parse(&bss.rsne).ok_or(ConnectError::Unsupported)?;
    // FT when the AP offers it with a mobility domain (802.11r).
    let (akm, caps) = match &auth {
        Auth::Sae(..) => rsn::select_sae(&info, bss.mde.is_some()),
        Auth::Psk(_) if bss.mde.is_some() => rsn::select_ft(&info),
        Auth::Psk(_) => rsn::select(&info),
    }
    .ok_or(ConnectError::Unsupported)?;
    let ft_mde = bss.mde.filter(|_| akm.ft());
    if akm.ft() && ft_mde.is_none() {
        return Err(ConnectError::Unsupported);
    }
    let own = rsn::build_rsne(akm, caps);
    let mut extra: Vec<u8, 160> = Vec::new();
    let _ = extra.extend_from_slice(&own);
    if let Some(m) = ft_mde {
        let _ = extra.extend_from_slice(&m);
    }
    let sae = matches!(auth, Auth::Sae(..));
    if sae && bss.h2e {
        let _ = extra.extend_from_slice(&sae::RSNXE_H2E);
    }
    sta_extra(radio, bss, &mut extra);
    let (pmk, ies) = match auth {
        Auth::Psk(pmk) => {
            let pmk = pmk.ok_or(ConnectError::NoPmk)?;
            (pmk, join_ies(radio, bss, &extra).await?.1)
        }
        Auth::Sae(password, random) => {
            let r: Result<_, ConnectError<R::Error>> = async {
                radio.join(bss).await.map_err(ConnectError::Radio)?;
                // Own frame: the P-256 temporaries are not on the stack
                // during the association below.
                let (pmk, _) = outlined(sae_auth(radio, bss, password, bss.h2e, random)).await?;
                Ok((pmk, associate(radio, bss, &extra).await?.1))
            }
            .await;
            if r.is_err() {
                let _ = radio.leave().await;
            }
            r?
        }
    };
    let mut sup = Supplicant::new(pmk, bss.bssid, radio.mac(), &own, snonce);
    sup.expect_ap_rsne(&bss.rsne);
    if sae && bss.h2e {
        sup.set_rsnxe(&sae::RSNXE_H2E, &bss.rsnxe);
    }
    if let Some(m) = ft_mde {
        let fte = find_elem(&ies, ft::FTE_ID);
        let r = fte.and_then(|fte| {
            let mde = find_elem(&ies, ft::MDE_ID).unwrap_or(&m);
            sup.set_ft(bss.ssid.as_bytes(), mde, fte).ok()
        });
        if r.is_none() {
            let _ = disconnect(radio, bss, None).await;
            return Err(ConnectError::Unsupported);
        }
    }
    let r = outlined(handshake(
        radio,
        bss,
        sup,
        &own,
        sae || caps & CAP_MFPC != 0,
    ))
    .await;
    if r.is_err() {
        let _ = disconnect(radio, bss, None).await;
    }
    r.map(Some)
}

/// Element `id` with its header.
fn find_elem(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        let e = ies.get(..n)?;
        if e[0] == id {
            return Some(e);
        }
        ies = &ies[n..];
    }
    None
}

async fn handshake<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    mut sup: Supplicant,
    own_rsne: &[u8],
    pmf: bool,
) -> Result<Rsn, ConnectError<R::Error>> {
    let mac = radio.mac();
    let end = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let left = end
            .checked_duration_since(Instant::now())
            .ok_or(ConnectError::Handshake)?;
        let eth = with_timeout(left, radio.rx_eapol())
            .await
            .map_err(|_| ConnectError::Handshake)?
            .map_err(ConnectError::Radio)?;
        if eth.get(6..12) != Some(&bss.bssid[..]) || eth.get(12..14) != Some(&ETHERTYPE_EAPOL[..]) {
            continue;
        }
        let mut reply = Frame::new();
        // Bad frames (MIC, replay) are dropped; the AP retransmits.
        let Ok(ev) = sup.on_eapol(&eth[14..], &mut reply) else {
            continue;
        };
        let out = eapol_eth(mac, bss.bssid, &reply).ok_or(ConnectError::Handshake)?;
        radio
            .tx_eapol(&out, false)
            .await
            .map_err(ConnectError::Radio)?;
        if let SuppEvent::Completed { tk, gtk, igtk } = ev {
            radio
                .set_key(&Key::Pairwise(tk))
                .await
                .map_err(ConnectError::Radio)?;
            let g = group_key(&gtk).ok_or(ConnectError::Handshake)?;
            radio.set_key(&g).await.map_err(ConnectError::Radio)?;
            radio.port_open().await.map_err(ConnectError::Radio)?;
            let ipn = igtk.as_ref().map_or(0, ipn_of);
            return Ok(Rsn {
                sup,
                pmf,
                igtk,
                ipn,
                own_rsne: Vec::from_slice(own_rsne).unwrap_or_default(),
            });
        }
    }
}

fn ipn_of(i: &Igtk) -> u64 {
    let p = i.ipn;
    u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], 0, 0])
}

/// Supervise an association until it ends: beacons of the AP update
/// `link`; deauthentication / disassociation (protected or BIP-verified
/// under PMF, otherwise any from the AP) or beacon loss end it (the radio
/// is then left). Group rekeys and SA Query are answered. Cancel-safe:
/// dropping the future keeps `link` and `rsn`.
pub async fn supervise<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    link: &mut LinkState,
    mut rsn: Option<&mut Rsn>,
) -> LinkLoss<R::Error> {
    let mac = radio.mac();
    let pmf = rsn.as_ref().is_some_and(|r| r.pmf);
    let r = loop {
        let left = (link.last_beacon + BEACON_LOSS).checked_duration_since(Instant::now());
        let Some(left) = left else {
            break LinkLoss::BeaconLoss;
        };
        let got = with_timeout(left, async {
            if rsn.is_some() {
                radio.rx().await
            } else {
                radio.rx_mgmt().await.map(|(f, s)| Received::Mgmt(f, s))
            }
        })
        .await;
        let got = match got {
            Ok(Ok(x)) => x,
            Ok(Err(e)) => break LinkLoss::Radio(e),
            Err(_) => break LinkLoss::BeaconLoss,
        };
        match got {
            Received::Mgmt(f, sig) => match mgmt_event(&f, bss, mac, pmf, rsn.as_deref_mut()) {
                Event::Beacon => {
                    link.last_beacon = Instant::now();
                    link.rssi = sig;
                }
                Event::Leave(reason) => break LinkLoss::Kicked(reason),
                Event::SaQuery(id) => {
                    let mut b = [0u8; 28];
                    let n = sa_query_response(mac, bss.bssid, id, &mut b);
                    if let Err(e) = radio.tx_mgmt_protected(&b[..n]).await {
                        break LinkLoss::Radio(e);
                    }
                }
                Event::Neighbors(n) => link.neighbors = n,
                Event::AddBa {
                    token,
                    tid,
                    ssn,
                    timeout,
                } => {
                    // Accept: immediate policy, no A-MSDU in A-MPDU, buffer
                    // as the radio reorders it.
                    let mut b = [0u8; 40];
                    let n = addba_response(mac, bss.bssid, token, tid, timeout, &mut b);
                    let r = async {
                        radio.rx_ba(tid, Some((ssn, BA_BUFFER))).await?;
                        if pmf {
                            radio.tx_mgmt_protected(&b[..n]).await
                        } else {
                            radio.tx_mgmt(&b[..n]).await
                        }
                    }
                    .await;
                    if let Err(e) = r {
                        break LinkLoss::Radio(e);
                    }
                }
                Event::DelBa(tid) => {
                    if let Err(e) = radio.rx_ba(tid, None).await {
                        break LinkLoss::Radio(e);
                    }
                }
                Event::Btm {
                    token,
                    imminent,
                    candidates,
                } => {
                    // Accept with the best candidate (or reject without one);
                    // the caller roams.
                    let target = candidates.first().map(|c| c.bssid);
                    let mut b = [0u8; 40];
                    if let Some(n) = roam::btm_response(mac, bss.bssid, token, target, &mut b) {
                        let r = if pmf {
                            radio.tx_mgmt_protected(&b[..n]).await
                        } else {
                            radio.tx_mgmt(&b[..n]).await
                        };
                        if let Err(e) = r {
                            break LinkLoss::Radio(e);
                        }
                    }
                    if target.is_some() || imminent {
                        break LinkLoss::Steered(candidates);
                    }
                }
                Event::None => {}
            },
            Received::Eapol(eth) => {
                if let Some(r) = rsn.as_deref_mut()
                    && let Err(e) = rekey(radio, bss, &mac, r, &eth).await
                {
                    break LinkLoss::Radio(e);
                }
            }
        }
    };
    let _ = radio.leave().await;
    r
}

enum Event {
    Beacon,
    Leave(u16),
    SaQuery([u8; 2]),
    Neighbors(Neighbors),
    /// ADDBA request: dialog token, TID, starting sequence, timeout.
    AddBa {
        token: u8,
        tid: u8,
        ssn: u16,
        timeout: u16,
    },
    DelBa(u8),
    Btm {
        token: u8,
        imminent: bool,
        candidates: Neighbors,
    },
    None,
}

#[allow(clippy::too_many_lines, reason = "one dispatcher over the frame kinds")]
fn mgmt_event(f: &[u8], bss: &Bss, mac: [u8; 6], pmf: bool, rsn: Option<&mut Rsn>) -> Event {
    let protected = f.get(1).is_some_and(|b| b & 0x40 != 0);
    let a1 = f.get(4..10);
    let to_us = a1 == Some(&mac[..]);
    let group = a1.is_some_and(|a| a[0] & 1 != 0);
    match parse_sta(f) {
        StaIn::Bss {
            bssid,
            beacon: true,
        } if bssid == bss.bssid => Event::Beacon,
        StaIn::Leave { bssid, reason } if bssid == bss.bssid && (to_us || group) => {
            if !pmf {
                return Event::Leave(reason);
            }
            // PMF: unicast must have been protected, group needs a valid BIP
            // with a fresh packet number (mac80211 drops the others).
            if to_us && protected {
                return Event::Leave(reason);
            }
            if let (true, Some(r)) = (group, rsn)
                && let Some(i) = r.igtk.as_ref()
                && let Ok((kid, ipn)) = bip::verify(&i.key, f)
                && kid == i.key_id
                && ipn > r.ipn
            {
                r.ipn = ipn;
                return Event::Leave(reason);
            }
            Event::None
        }
        // SA Query request (category 8, action 0), protected, from the AP.
        _ if f.first() == Some(&0xD0)
            && protected
            && to_us
            && f.get(16..22) == Some(&bss.bssid[..])
            && f.get(24..26) == Some(&[8, 0][..]) =>
        {
            match f.get(26..28) {
                Some(id) => Event::SaQuery([id[0], id[1]]),
                None => Event::None,
            }
        }
        // Block Ack (robust: protected under PMF).
        _ if f.first() == Some(&0xD0)
            && to_us
            && (protected || !pmf)
            && f.get(16..22) == Some(&bss.bssid[..])
            && f.get(24) == Some(&3) =>
        {
            let u = |i: usize| {
                f.get(i..i + 2)
                    .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
            };
            match f.get(25) {
                Some(0) if f.len() >= 33 => Event::AddBa {
                    token: f[26],
                    tid: ((u(27) >> 2) & 0xF) as u8,
                    ssn: u(31) >> 4,
                    timeout: u(29),
                },
                Some(2) if f.len() >= 28 => Event::DelBa((u(26) >> 12) as u8),
                _ => Event::None,
            }
        }
        // 802.11k / v from the AP (robust: protected under PMF).
        _ if f.first() == Some(&0xD0)
            && to_us
            && (protected || !pmf)
            && f.get(16..22) == Some(&bss.bssid[..]) =>
        {
            match f.get(24..).and_then(roam::parse_action) {
                Some(Action::Neighbors(n)) => Event::Neighbors(n),
                Some(Action::BtmRequest {
                    token,
                    imminent,
                    candidates,
                }) => Event::Btm {
                    token,
                    imminent,
                    candidates,
                },
                None => Event::None,
            }
        }
        _ => Event::None,
    }
}

/// Block Ack buffer size we accept (frames held by the radio's reordering).
pub const BA_BUFFER: u16 = 8;

/// ADDBA response: success, immediate policy, `tid`, [`BA_BUFFER`].
fn addba_response(
    sa: [u8; 6],
    bssid: [u8; 6],
    token: u8,
    tid: u8,
    timeout: u16,
    out: &mut [u8; 40],
) -> usize {
    let params: u16 = 1 << 1 | u16::from(tid & 0xF) << 2 | BA_BUFFER << 6;
    let mut w = W { out, n: 0 };
    let _ = w.header(0xD0, bssid, sa, bssid);
    let _ = w.put(&[3, 1, token, 0, 0]);
    let _ = w.put(&params.to_le_bytes());
    let _ = w.put(&timeout.to_le_bytes());
    w.n
}

/// SA Query response (unprotected form; the radio protects it).
fn sa_query_response(sa: [u8; 6], bssid: [u8; 6], id: [u8; 2], out: &mut [u8; 28]) -> usize {
    let mut w = W { out, n: 0 };
    let _ = w.header(0xD0, bssid, sa, bssid);
    let _ = w.put(&[8, 1, id[0], id[1]]);
    w.n
}

async fn rekey<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    mac: &[u8; 6],
    r: &mut Rsn,
    eth: &[u8],
) -> Result<(), R::Error> {
    if eth.get(6..12) != Some(&bss.bssid[..]) {
        return Ok(());
    }
    let mut reply = Frame::new();
    // Bad frames (replay, MIC) are dropped as wpa_supplicant does.
    let Ok(ev) = r.sup.on_eapol(eth.get(14..).unwrap_or(&[]), &mut reply) else {
        return Ok(());
    };
    if let Some(out) = eapol_eth(*mac, bss.bssid, &reply) {
        radio.tx_eapol(&out, true).await?;
    }
    if let SuppEvent::GroupRekey { gtk, igtk } = ev {
        if let Some(g) = group_key(&gtk) {
            radio.set_key(&g).await?;
        }
        if let Some(i) = igtk {
            r.ipn = ipn_of(&i);
            r.igtk = Some(i);
        }
    }
    Ok(())
}

/// Leave the BSS politely (deauthentication, reason 3 "leaving"; protected
/// under PMF).
///
/// # Errors
/// Radio error.
pub async fn disconnect<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    rsn: Option<&Rsn>,
) -> Result<(), R::Error> {
    let mut buf = [0u8; 32];
    if let Some(n) = deauth_to_ap(&radio.mac(), &bss.bssid, 3, &mut buf) {
        if rsn.is_some_and(|r| r.pmf) {
            radio.tx_mgmt_protected(&buf[..n]).await?;
        } else {
            radio.tx_mgmt(&buf[..n]).await?;
        }
    }
    radio.leave().await
}

/// Ask the AP for its neighbor report (802.11k; the answer lands in
/// [`LinkState::neighbors`] during [`supervise`]). Nothing when the AP does
/// not advertise it.
///
/// # Errors
/// Radio error.
pub async fn request_neighbors<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    rsn: Option<&Rsn>,
    token: u8,
) -> Result<(), R::Error> {
    if !bss.rm_neighbor {
        return Ok(());
    }
    let mut b = [0u8; 64];
    if let Some(n) =
        roam::neighbor_request(radio.mac(), bss.bssid, token, bss.ssid.as_bytes(), &mut b)
    {
        if rsn.is_some_and(|r| r.pmf) {
            radio.tx_mgmt_protected(&b[..n]).await?;
        } else {
            radio.tx_mgmt(&b[..n]).await?;
        }
    }
    Ok(())
}

/// Back on the AP's channel after [`scan_away`]: awake again (Null without
/// the power management bit, mac80211 `ieee80211_offchannel_return`), the
/// beacon clock starts again.
///
/// # Errors
/// Radio error.
pub async fn return_to<R: Radio>(
    radio: &mut R,
    bss: &Bss,
    link: &mut LinkState,
) -> Result<(), R::Error> {
    radio.set_channel(bss.channel).await?;
    link.last_beacon = Instant::now();
    let mut buf = [0u8; 24];
    if let Some(n) = null_data(&radio.mac(), &bss.bssid, false, &mut buf) {
        radio.tx_mgmt(&buf[..n]).await?;
    }
    Ok(())
}

/// Why an FT transition failed (the caller falls back to a full connect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoamError<E> {
    Radio(E),
    /// Not an FT association, or the target is in another mobility domain.
    NotFt,
    /// No / refused answer from the target.
    Join(JoinError<E>),
    /// Elements, MIC or keys of the target were wrong.
    Ft(ft::FtError),
}

impl<E> From<E> for RoamError<E> {
    fn from(e: E) -> Self {
        Self::Radio(e)
    }
}

/// FT over the air from `from` to `to` (same mobility domain): FT
/// authentication, reassociation signed with the new KCK, keys from the
/// response; no 4-way handshake. `rsn` follows the new AP. Returns the AID.
///
/// # Errors
/// [`RoamError`]; the radio is left on failure.
pub async fn ft_roam<R: Radio>(
    radio: &mut R,
    from: &Bss,
    to: &Bss,
    rsn: &mut Rsn,
    snonce: [u8; 32],
) -> Result<u16, RoamError<R::Error>> {
    let r = ft_roam_inner(radio, from, to, rsn, snonce).await;
    if r.is_err() {
        let _ = radio.leave().await;
    }
    r
}

async fn ft_roam_inner<R: Radio>(
    radio: &mut R,
    from: &Bss,
    to: &Bss,
    rsn: &mut Rsn,
    snonce: [u8; 32],
) -> Result<u16, RoamError<R::Error>> {
    let r0 = rsn.sup.ft_r0().cloned().ok_or(RoamError::NotFt)?;
    let mde = to
        .mde
        .filter(|_| to.ft_mdid() == Some(r0.mdid))
        .ok_or(RoamError::NotFt)?;
    let mac = radio.mac();
    let mut t = ft::Transition::new(r0, mac, to.bssid, &rsn.own_rsne, mde, snonce);
    // Leave the current AP (no deauthentication: FT keeps the domain keys).
    radio.leave().await?;
    radio.join(to).await?;
    let mut buf = [0u8; 512];
    let mut ies = [0u8; 384];
    let mut got = None;
    for _ in 0..TRIES {
        let mut w = W {
            out: &mut buf,
            n: 0,
        };
        w.header(0xB0, to.bssid, mac, to.bssid)
            .ok_or(RoamError::Join(JoinError::Frame))?;
        w.put(&[2, 0, 1, 0, 0, 0])
            .ok_or(RoamError::Join(JoinError::Frame))?;
        let n = w.n;
        let m = t
            .auth_ies(&mut buf[n..])
            .ok_or(RoamError::Join(JoinError::Frame))?;
        radio.tx_mgmt(&buf[..n + m]).await?;
        got = wait_for(radio, &to.bssid, |s| match s {
            StaIn::Auth {
                alg: 2,
                seq: 2,
                status,
                ies,
                ..
            } => Some((
                status,
                RespIes::from_slice(&ies[..ies.len().min(384)]).unwrap_or_default(),
            )),
            _ => None,
        })
        .await?;
        if got.is_some() {
            break;
        }
    }
    let (status, resp) = got.ok_or(RoamError::Join(JoinError::Timeout))?;
    if status != 0 {
        return Err(RoamError::Join(JoinError::Auth(status)));
    }
    let k = t.on_auth_response(&resp, &mut ies).map_err(RoamError::Ft)?;
    let mut extra: Vec<u8, 448> = Vec::new();
    let _ = extra.extend_from_slice(&ies[..k]);
    sta_extra(radio, to, &mut extra);
    for _ in 0..TRIES {
        let n = reassoc_request(&mac, to, from.bssid, &extra, &mut buf)
            .ok_or(RoamError::Join(JoinError::Frame))?;
        radio.tx_mgmt(&buf[..n]).await?;
        let r = wait_for(radio, &to.bssid, |s| match s {
            StaIn::AssocResp {
                status, aid, ies, ..
            } => Some((
                status,
                aid,
                RespIes::from_slice(&ies[..ies.len().min(384)]).unwrap_or_default(),
            )),
            _ => None,
        })
        .await?;
        match r {
            Some((0, aid, ies)) => {
                let keys = t.on_reassoc_response(&ies).map_err(RoamError::Ft)?;
                radio.associated(to, aid).await?;
                radio.set_key(&Key::Pairwise(keys.ptk.tk)).await?;
                if let Some(g) = group_key(&keys.gtk) {
                    radio.set_key(&g).await?;
                }
                radio.port_open().await?;
                rsn.ipn = keys.igtk.as_ref().map_or(0, ipn_of);
                rsn.igtk = keys.igtk;
                rsn.sup.after_ft(to.bssid, keys.ptk);
                return Ok(aid);
            }
            Some((st, ..)) => return Err(RoamError::Join(JoinError::Assoc(st))),
            None => {}
        }
    }
    Err(RoamError::Join(JoinError::Timeout))
}
