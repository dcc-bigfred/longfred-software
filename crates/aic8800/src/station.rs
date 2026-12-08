//! Station logic over [`Shared`] (what cfg80211 + `wpa_supplicant` do on
//! Linux): scan, connect to an open or WPA2-PSK network, group rekeys,
//! disconnect. Driven by one task (the Wi-Fi connection task); the dongle
//! task runs the I/O loops.

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_futures::yield_now;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use heapless::{String, Vec};
use longfred_80211::brief::Brief;
use longfred_80211::policy::{
    self, Blocklist, CONNECT_CANDIDATES, CONNECT_RETRY_BUDGET, KNOWN_CHANNELS, KnownChannels,
};
use longfred_80211::sme::SaeCache;

use crate::data;
use crate::frame::task;
use crate::msg_ids as m;
use crate::net::NetBridge;
use crate::runtime::{RequestError, Shared};
use crate::sta::{self, Connect, ConnectInd, ScanResult};
use crate::wpa_sta::{Step, WpaStation};
use longfred_wpa::crypto::{PmkJob, psk_from_hex};

/// Networks kept from a scan.
pub const MAX_BSS: usize = 16;
const SCAN_TIMEOUT: Duration = Duration::from_secs(8);
/// Association (with SAE) and 4-way handshake limits: each below the
/// caller's connect limit (`SSID_CONNECTION_TIMEOUT_MS`, 5 s), so the
/// station gives up and tells the firmware itself instead of being dropped
/// halfway. A good handshake takes well under 100 ms; 2 s allow one
/// retransmitted message 1.
const ASSOC_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// A scan table younger than this is used by `connect` without scanning
/// again (a scan the user just ran).
const SCAN_FRESH: Duration = Duration::from_secs(10);
const TX_CFM_WAIT: Duration = Duration::from_millis(300);
/// Wait for the AP's SAE frame before sending ours again.
const SAE_WAIT: Duration = Duration::from_millis(500);

/// PBKDF2-SHA1 PMK of `passphrase` / `ssid`, yielding to the executor every
/// 32 iterations (seconds of CPU on the MCU); 64 hexadecimal digits are the
/// PSK itself (review S7, no PBKDF2). `None` for an invalid passphrase.
pub async fn derive_pmk(passphrase: &str, ssid: &str) -> Option<[u8; 32]> {
    if let Some(psk) = psk_from_hex(passphrase.as_bytes()) {
        return Some(psk);
    }
    let mut job = PmkJob::new(passphrase.as_bytes(), ssid.as_bytes())?;
    while !job.step(ssid.as_bytes(), 32) {
        yield_now().await;
    }
    Some(job.pmk())
}

/// One access point seen in a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bss {
    pub ssid: String<32>,
    pub bssid: [u8; 6],
    pub freq: u16,
    pub rssi: i8,
    /// RSN element (empty = open network).
    pub rsne: Vec<u8, 64>,
    /// RSN extension element (empty = none) and its SAE H2E bit (or the
    /// H2E-only membership selector).
    pub rsnxe: Vec<u8, 16>,
    pub h2e: bool,
}

impl Bss {
    /// 2.4 GHz channel number.
    #[must_use]
    pub fn channel(&self) -> u8 {
        match self.freq {
            2484 => 14,
            f @ 2412..=2472 => u8::try_from((f - 2407) / 5).unwrap_or(0),
            _ => 0,
        }
    }

    /// WPA2-PSK / PSK-SHA256 (with or without PMF) we can join.
    fn psk_ok(&self) -> bool {
        crate::wpa_sta::supported(&self.rsne)
    }

    /// A candidate for credentials with a passphrase (`with_password`) or
    /// without: a passphrase needs an RSN network (never an open twin with
    /// the same SSID), no passphrase an open one.
    #[must_use]
    pub fn security_fits(&self, with_password: bool) -> bool {
        with_password != self.rsne.is_empty()
    }
}

/// Station failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StationError {
    Request(RequestError),
    /// Firmware refused (`*_CFM` status).
    Refused(u8),
    Timeout,
    NotFound,
    /// Only WPA2-PSK (and open) networks are supported.
    Unsupported,
    /// Association or handshake failed (wrong password).
    AuthFailed,
    /// The AP refused the association (802.11 status code); another AP of
    /// the network may take us (R2).
    Rejected(u16),
    Disconnected,
}

impl StationError {
    /// The AP itself may be the problem: try another AP of the network.
    const fn other_ap_may_work(self) -> bool {
        matches!(self, Self::Timeout | Self::Rejected(_))
    }
}

impl From<RequestError> for StationError {
    fn from(e: RequestError) -> Self {
        Self::Request(e)
    }
}

struct Assoc {
    bss: Bss,
    wpa: Option<WpaStation>,
    /// Last roam attempt (`None`: none since this association).
    last_roam: Option<Instant>,
}

/// Roam below this RSSI (CQM threshold, dBm), with this hysteresis (dB).
pub const ROAM_THRESHOLD: i8 = -70;
const ROAM_HYSTERESIS: u8 = 5;
/// A candidate must be this much stronger than the current AP (dB).
pub const ROAM_DELTA: i8 = 8;
/// At most one roam scan per this period.
const ROAM_BACKOFF: Duration = Duration::from_secs(10);

/// The station (one per dongle).
pub struct Station<'a, const RX: usize, const TX: usize> {
    sh: &'a Shared,
    net: &'a NetBridge<RX, TX>,
    bss: Vec<Bss, MAX_BSS>,
    /// When `bss` was scanned; `None` = stale (after a failed attempt or a
    /// lost link the AP may have moved: scan again).
    scanned: Option<Instant>,
    /// An association may be pending in the firmware (a connect dropped
    /// halfway by the caller): `SM_DISCONNECT` before the next one.
    connecting: bool,
    assoc: Option<Assoc>,
    /// (ssid, passphrase hash, PMK) of the last computed PMK.
    pmk_cache: Option<(String<32>, u32, [u8; 32])>,
    /// TRNG seed of the SAE scalars ([`Station::set_sae_seed`]) and its
    /// counter; without a seed only WPA2 is used.
    sae_seed: Option<[u8; 32]>,
    sae_ctr: u32,
    /// 2.4 GHz channels the network was seen on (S1): the connect scans
    /// them first, a full scan only when they miss.
    known: KnownChannels,
    /// APs that disconnected us or failed an association (R4, R2 across
    /// attempts): avoided while another AP of the network is visible.
    blocked: Blocklist,
    /// H2E PT and password elements per AP (S4; no PMKSA here: see
    /// [`Station::connect`]).
    sae_cache: SaeCache,
}

/// Channel numbers of the 2.4 GHz band the dongle scans.
const CHANNELS: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];

fn hash(b: &[u8]) -> u32 {
    // FNV-1a: only a cache key.
    b.iter().fold(0x811C_9DC5u32, |h, &x| {
        (h ^ u32::from(x)).wrapping_mul(0x0100_0193)
    })
}

fn ies_find(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let len = usize::from(ies[1]);
        let body = ies.get(2..2 + len)?;
        if ies[0] == id {
            return Some(body);
        }
        ies = &ies[2 + len..];
    }
    None
}

impl<'a, const RX: usize, const TX: usize> Station<'a, RX, TX> {
    #[must_use]
    pub const fn new(sh: &'a Shared, net: &'a NetBridge<RX, TX>) -> Self {
        Self {
            sh,
            net,
            bss: Vec::new(),
            scanned: None,
            connecting: false,
            assoc: None,
            pmk_cache: None,
            sae_seed: None,
            sae_ctr: 0,
            known: KnownChannels::new(),
            blocked: Blocklist::new(),
            sae_cache: SaeCache::new(),
        }
    }

    /// Channels the network was seen on (to persist).
    #[must_use]
    pub fn known_channels(&self) -> &[u8] {
        self.known.as_slice()
    }

    /// Channels of the network from the persisted record (S1).
    pub fn set_known_channels(&mut self, channels: &[u8]) {
        self.known = KnownChannels::from_slice(channels);
    }

    /// Another network: what was learnt about the last one goes.
    pub fn forget_network(&mut self) {
        self.known.clear();
        self.blocked.clear();
        self.sae_cache.clear();
    }

    /// Enable WPA3-SAE: 32 bytes of the hardware RNG (kept secret; a new
    /// seed per connection is best).
    pub fn set_sae_seed(&mut self, seed: [u8; 32]) {
        self.sae_seed = Some(seed);
        self.sae_ctr = 0;
    }

    /// No WPA3-SAE (no healthy hardware RNG for its scalars): WPA2 only.
    pub fn forget_sae_seed(&mut self) {
        self.sae_seed = None;
        self.sae_ctr = 0;
    }

    fn vif(&self) -> Result<u8, StationError> {
        self.sh
            .vif()
            .ok_or(StationError::Request(RequestError::NotReady))
    }

    /// Networks of the last scan, strongest first.
    #[must_use]
    pub fn networks(&self) -> &[Bss] {
        &self.bss
    }

    /// Current association (`ssid`, `rssi`, `bssid`, channel).
    #[must_use]
    pub fn link(&self) -> Option<&Bss> {
        self.assoc.as_ref().map(|a| &a.bss)
    }

    fn remember(&mut self, r: &ScanResult<'_>) {
        let fc = r.frame.first().copied().unwrap_or(0);
        if fc != 0x80 && fc != 0x50 {
            return;
        }
        let (Some(bssid), Some(ssid)) = (r.bssid(), r.ssid()) else {
            return;
        };
        let Ok(text) = core::str::from_utf8(ssid) else {
            return;
        };
        let mut b = Bss {
            ssid: String::new(),
            bssid,
            freq: r.center_freq,
            rssi: r.rssi,
            rsne: Vec::new(),
            rsnxe: Vec::new(),
            h2e: false,
        };
        let _ = b.ssid.push_str(text);
        let rsnxe = ies_find(r.ies(), longfred_wpa::sae::EID_RSNX);
        // An element too long to keep stays empty (never a bare header).
        if let Some(x) = rsnxe
            && (b
                .rsnxe
                .extend_from_slice(&[
                    longfred_wpa::sae::EID_RSNX,
                    u8::try_from(x.len()).unwrap_or(0),
                ])
                .is_err()
                || b.rsnxe.extend_from_slice(x).is_err())
        {
            b.rsnxe.clear();
        }
        let (h2e_a, _) = longfred_wpa::sae::ap_h2e(rsnxe, ies_find(r.ies(), 1).unwrap_or(&[]));
        let (h2e_b, _) = longfred_wpa::sae::ap_h2e(None, ies_find(r.ies(), 50).unwrap_or(&[]));
        b.h2e = h2e_a || h2e_b;
        // An RSNE too long to keep: not a candidate (neither open nor
        // joinable), never a bare header.
        if let Some(rsn) = ies_find(r.ies(), 48)
            && (b
                .rsne
                .extend_from_slice(&[48, u8::try_from(rsn.len()).unwrap_or(0)])
                .is_err()
                || b.rsne.extend_from_slice(rsn).is_err())
        {
            return;
        }
        if let Some(old) = self.bss.iter_mut().find(|x| x.bssid == bssid) {
            if b.rssi >= old.rssi || old.ssid.is_empty() {
                *old = b;
            }
        } else if let Err(b) = self.bss.push(b) {
            // Full: replace the weakest if this one is stronger.
            if let Some(weak) = self.bss.iter_mut().min_by_key(|x| x.rssi)
                && weak.rssi < b.rssi
            {
                *weak = b;
            }
        }
    }

    /// Scan all 2.4 GHz channels.
    ///
    /// # Errors
    /// [`StationError`].
    pub async fn scan(&mut self) -> Result<&[Bss], StationError> {
        self.scan_for(None, &[]).await
    }

    /// Scan `channels` (empty: all), with a directed probe for `ssid`
    /// (roaming, known channels) or wildcard.
    async fn scan_for(
        &mut self,
        ssid: Option<&str>,
        channels: &[u8],
    ) -> Result<&[Bss], StationError> {
        let vif = self.vif()?;
        self.drain();
        let mut p = [0u8; sta::SCANU_START_LEN];
        let n = sta::scanu_start_on(vif, ssid.map(str::as_bytes), channels, &mut p).unwrap_or(0);
        self.sh
            .request(
                m::SCANU_START_REQ,
                task::SCANU,
                &p[..n],
                m::SCANU_START_CFM_ADDTIONAL,
                &mut [0u8; 8],
            )
            .await?;
        self.bss.clear();
        let done = with_timeout(SCAN_TIMEOUT, async {
            loop {
                let ind = self.sh.ind.receive().await;
                match ind.id {
                    m::SCANU_RESULT_IND => {
                        if let Some(r) = ScanResult::parse(&ind.params) {
                            self.remember(&r);
                        }
                    }
                    m::SCANU_START_CFM => return Ok(()),
                    m::SM_DISCONNECT_IND => self.lost(),
                    _ => {}
                }
            }
        })
        .await;
        self.bss
            .sort_unstable_by_key(|b| core::cmp::Reverse(b.rssi));
        done.unwrap_or(Err(StationError::Timeout))?;
        self.scanned = Some(Instant::now());
        Ok(&self.bss)
    }

    /// Drop stale indications (an old scan's end marker would cut the next
    /// scan short) but keep acting on a disconnect.
    fn drain(&mut self) {
        while let Ok(i) = self.sh.ind.try_receive() {
            if i.id == m::SM_DISCONNECT_IND && self.assoc.is_some() {
                self.lost();
            }
        }
    }

    fn lost(&mut self) {
        self.assoc = None;
        // The AP may have moved: the next connect scans.
        self.scanned = None;
        self.sh.clear_assoc();
        self.net.set_link(false);
    }

    /// `b` may be joined with `passphrase`: the SSID and security as the
    /// credentials say (W1). WPA2-only and WPA3 APs of the SSID alike
    /// (owner's decision on review W5: mixed networks are normal); each is
    /// joined with the best security it offers ([`Station::connect`]).
    fn candidate(b: &Bss, ssid: &str, passphrase: &str) -> bool {
        b.ssid == ssid && b.security_fits(!passphrase.is_empty())
    }

    async fn pmk(&mut self, ssid: &str, passphrase: &str) -> Result<[u8; 32], StationError> {
        let key = hash(passphrase.as_bytes());
        if let Some((s, k, pmk)) = &self.pmk_cache
            && s == ssid
            && *k == key
        {
            return Ok(*pmk);
        }
        let pmk = derive_pmk(passphrase, ssid)
            .await
            .ok_or(StationError::AuthFailed)?;
        let mut s = String::new();
        let _ = s.push_str(ssid);
        self.pmk_cache = Some((s, key, pmk));
        Ok(pmk)
    }

    /// Use a PMK computed elsewhere (NVS cache `TAG_PMK_CACHE`).
    pub fn preload_pmk(&mut self, ssid: &str, passphrase: &str, pmk: [u8; 32]) {
        let mut s = String::new();
        let _ = s.push_str(ssid);
        self.pmk_cache = Some((s, hash(passphrase.as_bytes()), pmk));
    }

    /// PMK derived for `ssid` / `passphrase` (to store in NVS), if known.
    #[must_use]
    pub fn cached_pmk(&self, ssid: &str, passphrase: &str) -> Option<[u8; 32]> {
        let key = hash(passphrase.as_bytes());
        self.pmk_cache
            .as_ref()
            .filter(|(s, k, _)| s == ssid && *k == key)
            .map(|c| c.2)
    }

    /// Associate with the strongest AP of `ssid` whose security fits the
    /// credentials (a passphrase never goes to an open AP) and run the
    /// WPA2 / WPA3 handshake when the network is protected. Scans unless a
    /// fresh scan saw a candidate; a failed attempt makes the next one scan.
    ///
    /// # Errors
    /// [`StationError`].
    pub async fn connect(
        &mut self,
        ssid: &str,
        passphrase: &str,
        snonce: [u8; 32],
    ) -> Result<(), StationError> {
        let vif = self.vif()?;
        self.drain();
        if self.assoc.is_some() {
            self.disconnect().await;
        }
        if core::mem::take(&mut self.connecting) {
            // The last attempt was dropped halfway: the firmware may still
            // be associating.
            self.sh.clear_assoc();
            Self::send_disconnect(self.sh, vif).await;
            self.drain();
        }
        let t0 = Instant::now();
        let fresh = self.scanned.is_some_and(|t| t.elapsed() < SCAN_FRESH);
        if !fresh
            || !self
                .bss
                .iter()
                .any(|b| Self::candidate(b, ssid, passphrase))
        {
            // The known channels first (S1), all of them when they miss.
            let known = self.known.within(&CHANNELS);
            let mut full = known.is_empty();
            if !full {
                self.scan_for(Some(ssid), &known).await?;
                // A strong AP there keeps the fast path; a weak one (below
                // the roam threshold) or none: all channels, learnt anew.
                let best = self
                    .bss
                    .iter()
                    .filter(|b| Self::candidate(b, ssid, passphrase))
                    .map(|b| b.rssi)
                    .max();
                full = !policy::known_channels_enough(best, ROAM_THRESHOLD);
            }
            if full {
                self.scan().await?;
            }
            self.learn(ssid, passphrase, full);
        }
        // The strongest first, the next ones while the AP itself failed
        // and time is left (R2); APs that sent us away only when no other
        // one fits (R4).
        let now = Instant::now();
        let order: heapless::Vec<usize, CONNECT_CANDIDATES> = policy::ranked(
            &self.bss,
            |b| Self::candidate(b, ssid, passphrase),
            |b| b.rssi,
            |b| self.blocked.blocked(b.bssid, now),
        );
        let targets: heapless::Vec<Bss, CONNECT_CANDIDATES> = order
            .iter()
            .filter_map(|&i| self.bss.get(i).cloned())
            .collect();
        let mut result = Err(StationError::NotFound);
        for (i, bss) in targets.into_iter().enumerate() {
            if i > 0 && t0.elapsed() >= CONNECT_RETRY_BUDGET {
                break;
            }
            let bssid = bss.bssid;
            result = self.associate(bss, passphrase, snonce, false).await;
            match result {
                Err(e) if e.other_ap_may_work() => {
                    // The next connect starts with another AP when this
                    // one is all that time allowed (R2 across attempts).
                    self.blocked.block(bssid, Instant::now());
                    log::warn!("aic: {bssid:02x?} failed: {e:?}", e = Brief(&e));
                }
                _ => break,
            }
        }
        if let Err(e) = result {
            self.scanned = None;
            return Err(e);
        }
        self.monitor_rssi(vif).await;
        Ok(())
    }

    /// Learn the channels the last scan saw `ssid` on (S1): `replace` after
    /// a full scan.
    fn learn(&mut self, ssid: &str, passphrase: &str, replace: bool) {
        let seen: heapless::Vec<u8, KNOWN_CHANNELS> = self
            .bss
            .iter()
            .filter(|b| Self::candidate(b, ssid, passphrase))
            .map(Bss::channel)
            .filter(|&c| c != 0)
            .take(KNOWN_CHANNELS)
            .collect();
        let _ = self.known.learn(seen, replace);
    }

    /// `SM_CONNECT` (with `REASSOCIATION` when roaming from a current AP),
    /// `SM_CONNECT_IND`, 4-way, keys. The IP link stays up across a roam.
    async fn associate(
        &mut self,
        bss: Bss,
        passphrase: &str,
        snonce: [u8; 32],
        reassoc: bool,
    ) -> Result<(), StationError> {
        let vif = self.vif()?;
        let ssid = bss.ssid.clone();
        let ssid = ssid.as_str();
        let mac = self.sh.mac().await;
        let mut wpa = self.security(&bss, passphrase, mac, snonce, vif).await?;
        let mut req = match &wpa {
            Some(w) => w.connect_request(ssid.as_bytes(), Some(bss.freq)),
            None => Connect {
                vif_idx: vif,
                ssid: ssid.as_bytes(),
                bssid: Some(bss.bssid),
                freq: Some(bss.freq),
                flags: 0,
                auth_type: sta::AUTH_OPEN,
                ies: &[],
            },
        };
        if reassoc {
            req.flags |= sta::REASSOCIATION;
        }
        let mut p = [0u8; sta::SM_CONNECT_LEN];
        let n = sta::sm_connect(&req, &mut p).ok_or(StationError::Unsupported)?;
        let mut cfm = [0u8; 4];
        self.connecting = true;
        self.sh
            .request(
                m::SM_CONNECT_REQ,
                task::SM,
                &p[..n],
                m::SM_CONNECT_CFM,
                &mut cfm,
            )
            .await?;
        if cfm[0] != 0 {
            self.connecting = false;
            return Err(StationError::Refused(cfm[0]));
        }
        let deadline = Instant::now() + ASSOC_TIMEOUT;
        // SAE of ours that failed: a refusal then means the password.
        let mut sae_failed = false;
        let ind = loop {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                // Given up: tell the firmware (not left associating).
                Self::send_disconnect(self.sh, vif).await;
                self.connecting = false;
                return Err(StationError::Timeout);
            };
            let Ok(i) = with_timeout(left, self.sh.ind.receive()).await else {
                Self::send_disconnect(self.sh, vif).await;
                self.connecting = false;
                return Err(StationError::Timeout);
            };
            match i.id {
                m::SM_CONNECT_IND => break ConnectInd::parse(&i.params),
                m::SM_DISCONNECT_IND => break None,
                // WPA3: the firmware leaves SAE to the host.
                m::SM_EXTERNAL_AUTH_REQUIRED_IND => {
                    sae_failed |= !self
                        .external_auth(vif, mac, &bss, passphrase, &i.params, wpa.as_mut())
                        .await?;
                }
                _ => {}
            }
        }
        .ok_or(StationError::AuthFailed);
        // The firmware answered: nothing pending in it any more.
        self.connecting = false;
        let ind = ind?;
        if ind.status_code != 0 {
            return Err(if sae_failed {
                StationError::AuthFailed
            } else {
                StationError::Rejected(ind.status_code)
            });
        }
        self.sh.set_assoc(vif, ind.ap_idx);
        if let Some(w) = wpa.as_mut() {
            w.on_connect(&ind);
            let r = with_timeout(HANDSHAKE_TIMEOUT, Self::handshake(self.sh, w))
                .await
                .unwrap_or(Err(StationError::AuthFailed));
            if let Err(e) = r {
                // The firmware is still associated: leave before reporting.
                self.sh.clear_assoc();
                Self::send_disconnect(self.sh, vif).await;
                if reassoc {
                    self.lost();
                }
                return Err(e);
            }
        }
        self.assoc = Some(Assoc {
            bss,
            wpa,
            last_roam: reassoc.then(Instant::now),
        });
        self.net.set_link(true);
        Ok(())
    }

    /// The WPA2 / WPA3 state of an association with `bss` (`None` = open):
    /// SAE when the AP offers it and a seed is set (no PBKDF2), else PSK.
    async fn security(
        &mut self,
        bss: &Bss,
        passphrase: &str,
        mac: [u8; 6],
        snonce: [u8; 32],
        vif: u8,
    ) -> Result<Option<WpaStation>, StationError> {
        let ssid = bss.ssid.as_str();
        Ok(if bss.rsne.is_empty() {
            // Credentials never go to an open AP (an open twin).
            if !passphrase.is_empty() {
                return Err(StationError::Unsupported);
            }
            None
        } else {
            if !bss.psk_ok() {
                return Err(StationError::Unsupported);
            }
            let sae = self.sae_seed.is_some() && crate::wpa_sta::sae_offered(&bss.rsne);
            if !sae && !crate::wpa_sta::psk_supported(&bss.rsne) {
                // WPA3-only without an SAE seed.
                return Err(StationError::Unsupported);
            }
            // SAE: the PMK comes from the external authentication.
            let pmk = if sae {
                [0; 32]
            } else {
                self.pmk(ssid, passphrase).await?
            };
            let mut w =
                WpaStation::with_sae(pmk, mac, bss.bssid, Some(&bss.rsne), snonce, vif, sae);
            if w.sae() && bss.h2e {
                w.set_h2e(&bss.rsnxe);
            } else {
                // Message 3 brings the beacon's RSNXE back (none for none).
                w.expect_ap_rsnxe(&bss.rsnxe);
            }
            Some(w)
        })
    }

    /// `SM_EXTERNAL_AUTH_REQUIRED_IND`: SAE, the PMK to the 4-way, the result
    /// to the firmware (status 1 = unspecified failure: it gives up).
    /// `Ok(false)`: SAE failed.
    async fn external_auth(
        &mut self,
        vif: u8,
        mac: [u8; 6],
        bss: &Bss,
        passphrase: &str,
        params: &[u8],
        wpa: Option<&mut WpaStation>,
    ) -> Result<bool, StationError> {
        let ours = sta::ExternalAuthInd::parse(params).is_some_and(|ind| ind.bssid == bss.bssid);
        let pmk = match wpa {
            Some(station) if ours && station.sae() => {
                let pmk = self.external_sae(vif, mac, bss, passphrase).await;
                if let Some(key) = pmk {
                    station.set_pmk(key);
                }
                pmk
            }
            _ => None,
        };
        let rsp = sta::external_auth_rsp(vif, u16::from(pmk.is_none()));
        let mut out = [0u8; 4];
        self.sh
            .request(
                m::SM_EXTERNAL_AUTH_REQUIRED_RSP,
                task::SM,
                &rsp,
                m::SM_EXTERNAL_AUTH_REQUIRED_RSP_CFM,
                &mut out,
            )
            .await?;
        Ok(pmk.is_some())
    }

    /// SAE with the AP for the firmware (`cfg80211_external_auth_request`
    /// → `wpa_supplicant`): frames through the unknown-station queue, the
    /// AP's Authentication frames from the RX path. Returns the PMK.
    async fn external_sae(
        &mut self,
        vif: u8,
        mac: [u8; 6],
        bss: &Bss,
        password: &str,
    ) -> Option<[u8; 32]> {
        use longfred_80211::sme::{self as sme, SaeExchange, SaeStep, StaIn};
        let seed = self.sae_seed?;
        // PT and password element from the cache when computed before (S4).
        let pwe = self
            .sae_cache
            .pwe(
                bss.ssid.as_bytes(),
                password.as_bytes(),
                &mac,
                &bss.bssid,
                bss.h2e,
            )
            .ok()?;
        yield_now().await;
        let ctr = &mut self.sae_ctr;
        let mut random = || longfred_wpa::sae::drbg(&seed, ctr);
        let mut x = SaeExchange::new(&pwe, bss.h2e, mac, bss.bssid, &mut random).ok()?;
        self.sh.mgmt_rx.clear();
        // Commit with an H2E token container: 24 + 6 + 98 + 3 + 64 bytes.
        let mut out = [0u8; data::TX_HEADER + 224];
        let mut sent = 0u8;
        loop {
            if sent > sme::TRIES {
                log::warn!("aic: SAE: no answer from the AP");
                return None;
            }
            let k = {
                let mut frame = [0u8; 224];
                let n = x.frame(&mut frame)?;
                data::encode_mgmt_tx(&frame[..n], vif, sta::STA_IDX_GROUP, None, &mut out)?
            };
            self.sh.send_raw(&out[..k]).await;
            sent += 1;
            let step = with_timeout(SAE_WAIT, async {
                loop {
                    let f = self.sh.mgmt_rx.receive().await;
                    if f.get(4..10) != Some(&mac[..]) {
                        continue;
                    }
                    if let StaIn::Auth {
                        bssid,
                        alg: longfred_wpa::sae::ALG_SAE,
                        seq,
                        status,
                        ies,
                    } = sme::parse_sta(&f)
                        && bssid == bss.bssid
                    {
                        let st = x.on_auth(seq, status, ies);
                        if st != SaeStep::Ignore {
                            return st;
                        }
                    }
                }
            })
            .await;
            match step {
                Err(_) | Ok(SaeStep::Ignore | SaeStep::Again) => {}
                Ok(SaeStep::Next) => sent = 0,
                Ok(SaeStep::Done(pmk, _)) => return Some(pmk),
                Ok(s) => {
                    log::warn!("aic: SAE failed: {s:?}", s = Brief(&s));
                    return None;
                }
            }
        }
    }

    async fn send_keys(sh: &Shared, keys: &crate::wpa_sta::KeyInstall) -> Result<(), StationError> {
        let mut out = [0u8; 4];
        for k in [Some(&keys.pairwise), Some(&keys.group), keys.igtk.as_ref()]
            .into_iter()
            .flatten()
        {
            sh.request(m::MM_KEY_ADD_REQ, task::MM, k, m::MM_KEY_ADD_CFM, &mut out)
                .await?;
            if out[0] != 0 {
                return Err(StationError::Refused(out[0]));
            }
        }
        sh.request(
            m::ME_SET_CONTROL_PORT_REQ,
            task::ME,
            &keys.port,
            m::ME_SET_CONTROL_PORT_CFM,
            &mut out,
        )
        .await?;
        Ok(())
    }

    /// Messages 1–4, then keys and port (message 4 is confirmed by the dongle
    /// before the keys go in, so it leaves unencrypted).
    async fn handshake(sh: &Shared, w: &mut WpaStation) -> Result<(), StationError> {
        let mut out = [0u8; 300];
        loop {
            let frame = match select(sh.eapol_rx.receive(), sh.ind.receive()).await {
                Either::First(f) => f,
                Either::Second(i) if i.id == m::SM_DISCONNECT_IND => {
                    return Err(StationError::AuthFailed);
                }
                Either::Second(_) => continue,
            };
            match w.on_eth(&frame, &mut out) {
                Ok(Step::Reply(n)) => {
                    sh.send_eapol(&out[..n]).await;
                }
                Ok(Step::Completed { reply, keys }) => {
                    sh.send_eapol(&out[..reply]).await;
                    let _ = with_timeout(TX_CFM_WAIT, sh.tx_cfm.wait()).await;
                    return Self::send_keys(sh, &keys).await;
                }
                Ok(Step::GroupRekey { .. }) | Err(_) => {}
            }
        }
    }

    /// `SM_DISCONNECT_REQ` (reason 3, leaving), best effort.
    async fn send_disconnect(sh: &Shared, vif: u8) {
        let p = sta::sm_disconnect(vif, 3);
        let _ = sh
            .request(
                m::SM_DISCONNECT_REQ,
                task::SM,
                &p,
                m::SM_DISCONNECT_CFM,
                &mut [0u8; 4],
            )
            .await;
    }

    /// Leave the network.
    pub async fn disconnect(&mut self) {
        if self.assoc.is_none() {
            return;
        }
        if let Ok(vif) = self.vif() {
            Self::send_disconnect(self.sh, vif).await;
            let _ = with_timeout(Duration::from_secs(2), async {
                while self.sh.ind.receive().await.id != m::SM_DISCONNECT_IND {}
            })
            .await;
        }
        self.lost();
    }

    /// Serve the association until it drops: group rekeys, disconnect
    /// indication (also when the dongle goes away). No roaming.
    pub async fn wait_for_disconnect(&mut self) {
        let _ = self.serve(None, None).await;
    }

    /// Serve the association for up to `period` (`None` = until it drops):
    /// group rekeys, RSSI reports and — with `roam` = (passphrase, `SNonce`)
    /// — roaming to a stronger AP of the same SSID when the RSSI falls below
    /// [`ROAM_THRESHOLD`] (FT is not usable with this firmware: full
    /// reassociation, PMK from the cache, IP link kept up). A roam in
    /// progress finishes before returning. `true` when the association
    /// dropped.
    pub async fn serve(
        &mut self,
        period: Option<Duration>,
        roam: Option<(&str, [u8; 32])>,
    ) -> bool {
        let deadline = period.map(|p| Instant::now() + p);
        loop {
            if self.assoc.is_none() {
                return true;
            }
            let tick = async {
                match deadline {
                    Some(at) => Timer::at(at).await,
                    None => core::future::pending().await,
                }
            };
            match select3(self.sh.ind.receive(), self.sh.eapol_rx.receive(), tick).await {
                Either3::First(i) => match i.id {
                    m::SM_DISCONNECT_IND => {
                        log::info!("aic: disconnected");
                        // R4: the AP sent us away (or vanished): another AP
                        // of the network first at the rejoin.
                        if let Some(a) = &self.assoc {
                            self.blocked.block(a.bss.bssid, Instant::now());
                        }
                        self.lost();
                        return true;
                    }
                    m::MM_RSSI_STATUS_IND => {
                        let Some(r) = sta::RssiStatusInd::parse(&i.params) else {
                            continue;
                        };
                        if let Some(a) = self.assoc.as_mut() {
                            a.bss.rssi = r.rssi;
                        }
                        if r.low
                            && let Some((pass, snonce)) = roam
                            && let Err(e) = self.try_roam(pass, snonce).await
                        {
                            log::warn!("aic: roam failed: {e:?}", e = Brief(&e));
                        }
                    }
                    _ => {}
                },
                Either3::Second(frame) => self.on_rekey(&frame).await,
                Either3::Third(()) => return false,
            }
        }
    }

    async fn on_rekey(&mut self, frame: &[u8]) {
        let mut out = [0u8; 300];
        let step = self
            .assoc
            .as_mut()
            .and_then(|a| a.wpa.as_mut())
            .map(|w| w.on_eth(frame, &mut out));
        if let Some(Ok(Step::GroupRekey { reply, group, igtk })) = step {
            self.sh.send_eapol(&out[..reply]).await;
            for k in [Some(group), igtk].into_iter().flatten() {
                let _ = self
                    .sh
                    .request(
                        m::MM_KEY_ADD_REQ,
                        task::MM,
                        &k,
                        m::MM_KEY_ADD_CFM,
                        &mut [0u8; 4],
                    )
                    .await;
            }
        }
    }

    /// CQM RSSI monitor (`MM_CFG_RSSI_REQ`), best effort.
    async fn monitor_rssi(&mut self, vif: u8) {
        let p = sta::mm_cfg_rssi(vif, ROAM_THRESHOLD, ROAM_HYSTERESIS);
        if let Err(e) = self
            .sh
            .request(
                m::MM_CFG_RSSI_REQ,
                task::MM,
                &p,
                m::MM_CFG_RSSI_CFM,
                &mut [0u8; 4],
            )
            .await
        {
            log::warn!("aic: RSSI monitor not set: {e:?}", e = Brief(&e));
        }
    }

    /// Scan for the current SSID and reassociate to a clearly stronger AP.
    /// `Ok(true)` when roamed.
    async fn try_roam(&mut self, passphrase: &str, snonce: [u8; 32]) -> Result<bool, StationError> {
        let Some(a) = self.assoc.as_mut() else {
            return Ok(false);
        };
        if a.last_roam.is_some_and(|t| t.elapsed() < ROAM_BACKOFF) {
            return Ok(false);
        }
        a.last_roam = Some(Instant::now());
        let (ssid, current, rssi) = (a.bss.ssid.clone(), a.bss.bssid, a.bss.rssi);
        // The known channels of the network first (F3 as far as the
        // firmware's scan goes: one request, its own off-channel timing),
        // all channels when they hold no better AP (a new or moved one).
        let known = self.known.within(&CHANNELS);
        let mut passes: heapless::Vec<&[u8], 2> = heapless::Vec::new();
        if !known.is_empty() {
            let _ = passes.push(&known);
        }
        let _ = passes.push(&[]);
        let mut found = None;
        for chans in passes {
            self.scan_for(Some(ssid.as_str()), chans).await?;
            if self.assoc.is_none() {
                return Ok(false);
            }
            self.learn(&ssid, passphrase, false);
            let now = self
                .bss
                .iter()
                .find(|b| b.bssid == current)
                .map_or(rssi, |b| b.rssi);
            let best = self
                .bss
                .iter()
                .filter(|b| {
                    Self::candidate(b, &ssid, passphrase)
                        && b.bssid != current
                        && b.rssi >= now.saturating_add(ROAM_DELTA)
                })
                .filter(|b| b.rsne.is_empty() || b.psk_ok())
                .max_by_key(|b| b.rssi)
                .cloned();
            if let Some(b) = best {
                found = Some((b, now));
                break;
            }
        }
        let Some((best, now)) = found else {
            return Ok(false);
        };
        log::info!(
            "aic: roaming {current:02x?} ({now} dBm) -> {:02x?} ({} dBm)",
            best.bssid,
            best.rssi
        );
        let vif = self.vif()?;
        if let Err(e) = self.associate(best, passphrase, snonce, true).await {
            self.sh.clear_assoc();
            Self::send_disconnect(self.sh, vif).await;
            self.lost();
            return Err(e);
        }
        Ok(true)
    }

    /// Power save off (latency, plan 001 §4).
    ///
    /// # Errors
    /// [`StationError`].
    pub async fn power_save(&mut self, on: bool) -> Result<(), StationError> {
        let mode = if on { sta::PS_ON_DYN } else { sta::PS_OFF };
        self.sh
            .request(
                m::ME_SET_PS_MODE_REQ,
                task::ME,
                &[mode],
                m::ME_SET_PS_MODE_CFM,
                &mut [0u8; 4],
            )
            .await?;
        Ok(())
    }
}
