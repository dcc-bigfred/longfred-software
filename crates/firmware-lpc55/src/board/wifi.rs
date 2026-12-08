//! Wi-Fi behind the shared state machine
//! ([`longfred_app::net::wifi::WifiControl`], plan v1b §9.3, §9.6) and the
//! programming-mode Soft-AP (W6, D23), for whichever dongle is plugged in
//! (D26): [`DongleWifi`] dispatches on [`active_chip`]. The dongle task
//! ([`super::dongle`]) runs the USB I/O; this side runs in the connection /
//! AP task.

use embassy_time::{Duration, Timer};
use longfred_aic8800::station::derive_pmk;
use longfred_app::net::WifiLink;
use longfred_app::net::wifi::{ScanList, WifiControl};
use longfred_proto::persist::is_valid_ap_psk;

use super::dongle::{Chip, active_chip, wait_for_chip};
use super::trng::Trng;

/// How long `connect` waits for the dongle to come up before `NoDongle`
/// (review S2): below the caller's connect limit, so a dongle that comes up
/// meanwhile is joined in the same attempt instead of after a backoff.
const DONGLE_WAIT: Duration = Duration::from_millis(
    longfred_app::config::network::SSID_CONNECTION_TIMEOUT_MS.saturating_sub(1000),
);

/// Wi-Fi failure of either chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiError {
    /// No dongle up (or its driver is not in this image).
    NoDongle,
    #[cfg(feature = "wifi-aic8800")]
    Aic(longfred_aic8800::station::StationError),
    #[cfg(feature = "wifi-rtl8821a")]
    Rtl(rtl::RtlError),
    #[cfg(feature = "wifi-rtl8852b")]
    Ax(ax::AxError),
}

#[cfg(feature = "wifi-aic8800")]
impl From<longfred_aic8800::station::StationError> for WifiError {
    fn from(e: longfred_aic8800::station::StationError) -> Self {
        Self::Aic(e)
    }
}

/// [`WifiControl`] of the plugged-in dongle.
pub struct DongleWifi {
    #[cfg(feature = "wifi-aic8800")]
    aic: aic::AicWifi,
    #[cfg(feature = "wifi-rtl8821a")]
    rtl: rtl::RtlWifi,
    #[cfg(feature = "wifi-rtl8852b")]
    ax: ax::AxWifi,
}

impl DongleWifi {
    #[must_use]
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "wifi-aic8800")]
            aic: aic::AicWifi::new(Trng::new()),
            #[cfg(feature = "wifi-rtl8821a")]
            rtl: rtl::RtlWifi::new(Trng::new()),
            #[cfg(feature = "wifi-rtl8852b")]
            ax: ax::AxWifi::new(Trng::new()),
        }
    }
}

impl Default for DongleWifi {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiControl for DongleWifi {
    type Error = WifiError;

    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), WifiError> {
        #[cfg(feature = "wifi-aic8800")]
        self.aic.configure_station(ssid, password)?;
        #[cfg(feature = "wifi-rtl8821a")]
        self.rtl.configure_station(ssid, password)?;
        #[cfg(feature = "wifi-rtl8852b")]
        self.ax.configure_station(ssid, password)?;
        let _ = (ssid, password);
        Ok(())
    }

    async fn connect(&mut self) -> Result<(), WifiError> {
        match wait_for_chip(DONGLE_WAIT).await {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => Ok(self.aic.connect().await?),
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => Ok(self.rtl.connect().await?),
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => Ok(self.ax.connect().await?),
            _ => Err(WifiError::NoDongle),
        }
    }

    async fn disconnect(&mut self) {
        #[cfg(feature = "wifi-aic8800")]
        if active_chip() == Some(Chip::Aic8800) {
            self.aic.disconnect().await;
        }
        #[cfg(feature = "wifi-rtl8821a")]
        if active_chip() == Some(Chip::Rtl8821a) {
            self.rtl.disconnect().await;
        }
        #[cfg(feature = "wifi-rtl8852b")]
        if active_chip() == Some(Chip::Rtl8852b) {
            self.ax.disconnect().await;
        }
    }

    async fn wait_for_disconnect(&mut self) {
        match active_chip() {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => self.aic.wait_for_disconnect().await,
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => self.rtl.wait_for_disconnect().await,
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => self.ax.wait_for_disconnect().await,
            _ => {}
        }
    }

    async fn serve_link(&mut self, period: Duration) -> bool {
        match active_chip() {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => self.aic.serve_link(period).await,
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => self.rtl.serve_link(period).await,
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => self.ax.serve_link(period).await,
            _ => {
                let _ = period;
                true
            }
        }
    }

    async fn scan(&mut self, out: &mut ScanList) -> Result<(), WifiError> {
        match active_chip() {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => Ok(self.aic.scan(out).await?),
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => Ok(self.rtl.scan(out).await?),
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => Ok(self.ax.scan(out).await?),
            _ => {
                let _ = out;
                Err(WifiError::NoDongle)
            }
        }
    }

    fn link_info(&mut self) -> Option<WifiLink> {
        match active_chip() {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => self.aic.link_info(),
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => self.rtl.link_info(),
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => self.ax.link_info(),
            _ => None,
        }
    }
}

/// Soft-AP channel (as the ESP32-C6 boards: esp-radio default; D30).
pub const AP_CHANNEL: u8 = 1;

/// Programming-mode access point on whichever dongle is up (opened with an
/// AP interface); again after a replug. An invalid stored passphrase gives an
/// open AP (as on ESP), logged.
pub async fn run_soft_ap(ssid: &str, psk: &str, mut rng: Trng) -> ! {
    let pmk = if is_valid_ap_psk(psk) {
        derive_pmk(psk, ssid).await
    } else {
        log::warn!("programming: no valid AP password in NVS, Soft-AP is OPEN");
        None
    };
    #[cfg(not(any(
        feature = "wifi-aic8800",
        feature = "wifi-rtl8821a",
        feature = "wifi-rtl8852b"
    )))]
    let _ = (&mut rng, pmk);
    loop {
        match active_chip() {
            #[cfg(feature = "wifi-aic8800")]
            Some(Chip::Aic8800) => aic::soft_ap_session(ssid, pmk, &mut rng).await,
            #[cfg(feature = "wifi-rtl8821a")]
            Some(Chip::Rtl8821a) => rtl::soft_ap_session(ssid, pmk, &mut rng).await,
            #[cfg(feature = "wifi-rtl8852b")]
            Some(Chip::Rtl8852b) => ax::soft_ap_session(ssid, pmk, &mut rng).await,
            _ => Timer::after(Duration::from_millis(200)).await,
        }
    }
}

#[cfg(feature = "wifi-rtl8821a")]
impl From<rtl::RtlError> for WifiError {
    fn from(e: rtl::RtlError) -> Self {
        Self::Rtl(e)
    }
}

#[cfg(feature = "wifi-rtl8852b")]
impl From<ax::AxError> for WifiError {
    fn from(e: ax::AxError) -> Self {
        Self::Ax(e)
    }
}

/// Station over the shared SME for the `SoftMAC` dongles (RTL8811AU, cecha
/// `wifi-rtl8821a`; RTL8852BU, cecha `wifi-rtl8852b`): open networks,
/// WPA2-PSK / PSK-SHA256 with PMF, WPA3-SAE, roaming with FT-PSK, 802.11k
/// neighbor reports and 802.11v steering — as far as the radio does keys
/// (RTL8852BU: CCMP keys from WX4; 2.4 GHz only until its 5 GHz channels).
#[cfg(any(feature = "wifi-rtl8821a", feature = "wifi-rtl8852b"))]
mod sme_wifi {
    use core::pin::pin;

    use embassy_futures::select::{Either, select};
    use embassy_time::{Duration, Instant, Timer};
    use heapless::{String, Vec};
    use longfred_80211::outline::outlined;
    use longfred_80211::policy::{
        self, Blocklist, CONNECT_CANDIDATES, CONNECT_RETRY_BUDGET, KnownChannels,
    };
    use longfred_80211::sme::{
        self, Auth, Bss, Candidates, ConnectError, LinkLoss, LinkState, Rsn, SaeCache, ScanTable,
    };
    use longfred_aic8800::station::derive_pmk;
    use longfred_app::brief::Brief;
    use longfred_app::net::roam::{Roaming, SME_ROAM};
    use longfred_app::net::wifi::{ScanList, WifiControl};
    use longfred_app::net::{SsidInfo, WifiLink};
    use longfred_app::storage::{
        PERSIST_LOADED, STORAGE_CTRL, StorageCmd, save_net_channels, stored_net_channels,
    };
    use longfred_app::ui::DISPLAY_ON;
    use longfred_proto::network::{RoamState, RoamStatus};
    use longfred_proto::persist::{NetChannels, PmkCacheEntry, net_channels_key, pmk_cache_key};

    use super::Trng;

    /// The dongle side: its radio handle over the shared SME.
    #[allow(async_fn_in_trait, reason = "single-threaded embassy executor")]
    pub(super) trait SmeDongle {
        type Error: core::fmt::Debug + Copy + PartialEq + Eq;
        type Radio: sme::Radio<Error = Self::Error>;
        /// Log prefix.
        const TAG: &'static str;
        /// Channels the radio tunes to: scans, roaming candidates.
        const CHANNELS: &'static [u8];
        /// SME side; `None` while no dongle is up.
        fn radio() -> Option<Self::Radio>;
        /// Leisure power save allowed / forbidden; `None` when the driver
        /// has none (stays awake).
        async fn power_save(r: &mut Self::Radio, on: bool) -> Option<Result<(), Self::Error>>;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SmeError<E> {
        NoDongle,
        Radio(E),
        /// No AP of the network whose security fits the credentials.
        NotFound,
        Connect(ConnectError<E>),
        TooLong,
        /// The BSS does not fit the credentials: open with a passphrase,
        /// RSN without one (W1).
        Security,
        /// WPA3-SAE refused: the TRNG is degraded (predictable scalars
        /// would reveal the password element).
        NoEntropy,
    }

    impl<E> From<E> for SmeError<E> {
        fn from(e: E) -> Self {
            Self::Radio(e)
        }
    }

    impl<E> SmeError<E> {
        /// Another AP of the network may work where this one failed (R2).
        const fn other_ap_may_work(&self) -> bool {
            matches!(self, Self::Connect(c) if c.other_ap_may_work())
        }
    }

    /// The current association.
    struct Assoc {
        bss: Bss,
        link: LinkState,
        rsn: Option<Rsn>,
    }

    /// Panel state as the power-save signal: the domain blanks it only when
    /// idle with no loco moving, so the dongle never sleeps while driving.
    type PanelRx = embassy_sync::watch::Receiver<
        'static,
        embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
        bool,
        2,
    >;

    /// Credentials and the current association.
    pub(super) struct SmeWifi<D> {
        ssid: String<32>,
        password: String<64>,
        assoc: Option<Assoc>,
        rng: Trng,
        /// PMK of the network (full reconnect while roaming).
        pmk: Option<[u8; 32]>,
        token: u8,
        /// Leisure power save allowed in the dongle.
        ps: bool,
        panel: Option<PanelRx>,
        /// Channels the network was seen on (S1; also in the persisted
        /// record).
        known: KnownChannels,
        /// APs that just sent us away (R4).
        blocked: Blocklist,
        /// PMKSA, PT and password elements of WPA3 (S4).
        sae: SaeCache,
        /// Signal average and roaming trigger (F2).
        roaming: Roaming,
        /// Roaming scans in a row that found no better AP: every other one
        /// also covers the band (a known list that misses a moved AP).
        roam_misses: u8,
        _dongle: core::marker::PhantomData<D>,
    }

    impl<D: SmeDongle> SmeWifi<D> {
        pub const fn new(rng: Trng) -> Self {
            Self {
                ssid: String::new(),
                password: String::new(),
                assoc: None,
                rng,
                pmk: None,
                token: 0,
                ps: false,
                panel: None,
                known: KnownChannels::new(),
                blocked: Blocklist::new(),
                sae: SaeCache::new(),
                roaming: Roaming::new(SME_ROAM),
                roam_misses: 0,
                _dongle: core::marker::PhantomData,
            }
        }

        /// Which APs may be joined with the credentials (W1).
        fn candidates(&self) -> Candidates<'_> {
            Candidates {
                ssid: self.ssid.as_str(),
                with_password: !self.password.is_empty(),
            }
        }

        /// Allow power save while the panel is blanked (idle), forbid it
        /// otherwise.
        async fn sync_power_save(&mut self) {
            let want = DISPLAY_ON.try_get() == Some(false);
            if want == self.ps {
                return;
            }
            let Some(mut radio) = D::radio() else {
                return;
            };
            match D::power_save(&mut radio, want).await {
                Some(Ok(())) => {
                    self.ps = want;
                    log::info!(
                        "{}: power save {}",
                        D::TAG,
                        if want { "allowed" } else { "off" }
                    );
                }
                Some(Err(e)) => log::warn!("{}: power save: {e:?}", D::TAG, e = Brief(&e)),
                None => self.ps = want,
            }
        }

        /// Learn the channels a scan saw the network on (S1); the flash
        /// gets them only when the list changed.
        fn learn(&mut self, table: &ScanTable, replace: bool) {
            let seen: Vec<u8, 24> = self.candidates().channels(table).collect();
            if !self.known.learn(seen, replace) {
                return;
            }
            log::info!("{}: network channels {:?}", D::TAG, self.known.as_slice());
            let entry = NetChannels {
                key: net_channels_key(&self.ssid),
                channels: Vec::from_slice(self.known.as_slice()).unwrap_or_default(),
            };
            if !save_net_channels(entry) {
                log::warn!("{}: storage busy, channels not saved", D::TAG);
            }
        }

        /// Up to [`CONNECT_CANDIDATES`] APs of `table` to try, best first,
        /// without `skip` (the current AP) and, while another one fits,
        /// without those that sent us away (R2, R4).
        fn targets(
            &self,
            table: &ScanTable,
            skip: Option<[u8; 6]>,
        ) -> Vec<Bss, CONNECT_CANDIDATES> {
            let now = Instant::now();
            let order: Vec<usize, 24> = self
                .candidates()
                .ranked(table, |b| Some(*b) == skip || self.blocked.blocked(*b, now));
            order
                .iter()
                .filter_map(|&i| table.get(i))
                .filter(|b| Some(b.bssid) != skip)
                .take(CONNECT_CANDIDATES)
                .cloned()
                .collect()
        }

        /// Channels of a roaming scan (F3): neighbor report, known
        /// channels, else (or every other miss) the band.
        fn roam_plan(&self) -> Vec<u8, { policy::ROAM_CHANNELS }> {
            let Some(a) = self.assoc.as_ref() else {
                return Vec::new();
            };
            policy::roam_channels(
                &a.link.neighbors,
                &self.known,
                a.bss.channel,
                D::CHANNELS,
                self.roam_misses % 2 == 1,
            )
        }

        /// A new association with `bss`: logged, neighbor report asked
        /// for, roaming average from zero.
        async fn joined(&mut self, radio: &mut D::Radio, bss: Bss, rsn: Option<Rsn>, t0: Instant) {
            log::info!(
                "{}: joined {} ({:02x?}) channel {}, {} dBm, {} in {} ms",
                D::TAG,
                bss.ssid,
                bss.bssid,
                bss.channel,
                bss.rssi,
                match &rsn {
                    None => "open",
                    Some(r) if r.sae() && r.ft_mdid().is_some() => "WPA3 FT-SAE",
                    Some(r) if r.sae() => "WPA3-SAE",
                    Some(r) if r.ft_mdid().is_some() => "WPA2 FT-PSK",
                    Some(r) if r.pmf => "WPA2 + PMF",
                    Some(_) => "WPA2",
                },
                t0.elapsed().as_millis()
            );
            self.token = self.token.wrapping_add(1);
            let _ = outlined(sme::request_neighbors(
                radio,
                &bss,
                rsn.as_ref(),
                self.token,
            ))
            .await;
            self.roaming.reset();
            self.assoc = Some(Assoc {
                link: LinkState::new(bss.rssi),
                bss,
                rsn,
            });
        }

        /// Roam to `target`: FT within the mobility domain, else a full
        /// connect. `false` = no association left.
        async fn roam_to(&mut self, target: Bss) -> bool {
            let Some(mut radio) = D::radio() else {
                self.assoc = None;
                return false;
            };
            let Some(mut a) = self.assoc.take() else {
                return false;
            };
            let t0 = Instant::now();
            let snonce = self.nonce();
            let ft = a
                .rsn
                .as_ref()
                .and_then(Rsn::ft_mdid)
                .is_some_and(|m| target.ft_mdid() == Some(m));
            if ft && let Some(rsn) = a.rsn.as_mut() {
                // Children awaited through `outlined`: FT, neighbor
                // request and the full join are siblings, not one frame.
                match outlined(sme::ft_roam(&mut radio, &a.bss, &target, rsn, snonce)).await {
                    Ok(_) => {
                        log::info!(
                            "{}: FT roam {:02x?} -> {:02x?} (channel {}, {} dBm) in {} ms",
                            D::TAG,
                            a.bss.bssid,
                            target.bssid,
                            target.channel,
                            target.rssi,
                            t0.elapsed().as_millis()
                        );
                        a.link = LinkState::new(target.rssi);
                        a.bss = target;
                        self.roaming.reset();
                        self.token = self.token.wrapping_add(1);
                        let _ = outlined(sme::request_neighbors(
                            &mut radio,
                            &a.bss,
                            a.rsn.as_ref(),
                            self.token,
                        ))
                        .await;
                        self.assoc = Some(a);
                        return true;
                    }
                    Err(e) => log::warn!(
                        "{}: FT roam failed ({e:?}), full reconnect",
                        D::TAG,
                        e = Brief(&e)
                    ),
                }
            }
            self.join_new(&mut radio, target, t0).await.is_ok()
        }

        /// Full connect to `bss` (no association before).
        async fn join_new(
            &mut self,
            radio: &mut D::Radio,
            bss: Bss,
            t0: Instant,
        ) -> Result<(), SmeError<D::Error>> {
            match outlined(self.secure_join(radio, &bss)).await {
                Ok(rsn) => {
                    self.joined(radio, bss, rsn, t0).await;
                    Ok(())
                }
                Err(e) => {
                    log::warn!(
                        "{}: join {:02x?} (channel {}) failed: {e:?}",
                        D::TAG,
                        bss.bssid,
                        bss.channel,
                        e = Brief(&e)
                    );
                    Err(e)
                }
            }
        }

        /// Roaming or steering scan of `channels` while associated (F3:
        /// in portions, home in between), then a move to the best other AP
        /// (`margin`: clearly stronger than the signal average, F2), the
        /// next one when that fails (R2). `false` = no association left.
        async fn roam_search(&mut self, channels: &[u8], margin: bool) -> bool {
            let Some(mut radio) = D::radio() else {
                self.assoc = None;
                return false;
            };
            let targets = {
                let Some(a) = self.assoc.as_mut() else {
                    return false;
                };
                let mut table = ScanTable::new();
                let r = outlined(sme::roam_scan(
                    &mut radio,
                    &a.bss,
                    &mut a.link,
                    a.rsn.as_mut(),
                    channels,
                    self.ssid.as_bytes(),
                    &mut table,
                ))
                .await;
                match r {
                    // A BTM request during the scan: move with what was
                    // found.
                    Ok(()) | Err(LinkLoss::Steered(_)) => {}
                    Err(why) => {
                        self.lost(&why);
                        return false;
                    }
                }
                self.learn(&table, false);
                let cur = self.assoc.as_ref().map(|a| a.bss.bssid);
                let mut t = self.targets(&table, cur);
                if margin {
                    t.retain(|b| self.roaming.worth(b.rssi));
                }
                t
            };
            if targets.is_empty() {
                self.roam_misses = self.roam_misses.wrapping_add(1);
                // `roam_scan` ended on the AP's channel, awake.
                return true;
            }
            self.roam_misses = 0;
            let t0 = Instant::now();
            for t in targets {
                if self.assoc.is_some() {
                    log::info!(
                        "{}: roaming to {:02x?} (channel {}, {} dBm, average {:?} dBm)",
                        D::TAG,
                        t.bssid,
                        t.channel,
                        t.rssi,
                        self.roaming.average()
                    );
                    if self.roam_to(t).await {
                        return true;
                    }
                } else if t0.elapsed() < CONNECT_RETRY_BUDGET {
                    // The first target failed: the association is gone; the
                    // next AP of the network with a full connect.
                    let Some(mut radio) = D::radio() else {
                        return false;
                    };
                    if self.join_new(&mut radio, t, t0).await.is_ok() {
                        return true;
                    }
                }
            }
            self.assoc.is_some()
        }

        /// The association ended (`why`): an AP that deauthenticated or
        /// disassociated us is avoided for a while (R4, steering by
        /// deauthentication: the caller rejoins at once, another AP of the
        /// network first).
        fn lost(&mut self, why: &LinkLoss<D::Error>) {
            if let Some(a) = self.assoc.take() {
                if matches!(why, LinkLoss::Kicked(_)) {
                    self.blocked.block(a.bss.bssid, Instant::now());
                }
                log::warn!(
                    "{}: link to {} ({:02x?}) lost: {why:?}",
                    D::TAG,
                    a.bss.ssid,
                    a.bss.bssid,
                    why = Brief(why)
                );
            }
        }

        /// RSSI-triggered roaming (between supervision periods, F2). `false`
        /// = no association left.
        async fn maybe_roam(&mut self) -> bool {
            let Some(a) = self.assoc.as_mut() else {
                return false;
            };
            let Some(mean) = a.link.take_mean() else {
                return true;
            };
            if !self.roaming.sample(mean, Instant::now()) {
                return true;
            }
            let chans = self.roam_plan();
            log::info!(
                "{}: signal {:?} dBm on average, roaming scan of {} channels",
                D::TAG,
                self.roaming.average(),
                chans.len()
            );
            self.roam_search(&chans, true).await
        }

        /// Security of `bss`: WPA3-SAE (FT-SAE) when the AP offers it, also
        /// on WPA2/WPA3 transition networks (no PBKDF2 then); else WPA2-PSK
        /// with the cached PMK, or open.
        async fn secure_join(
            &mut self,
            radio: &mut D::Radio,
            bss: &Bss,
        ) -> Result<Option<Rsn>, SmeError<D::Error>> {
            // The candidate rule once more where the credentials are used.
            if !self.candidates().fits(bss) {
                return Err(SmeError::Security);
            }
            // SAE scalars from a healthy TRNG only (W8): a seed checked
            // word by word, expanded by HMAC-SHA256.
            let sae_seed = if bss.wpa3() {
                let Some(seed) = self.rng.seed() else {
                    log::error!("{}: TRNG degraded, WPA3-SAE refused", D::TAG);
                    return Err(SmeError::NoEntropy);
                };
                Some(seed)
            } else {
                None
            };
            let snonce = self.nonce();
            if !bss.wpa3() && !bss.is_open() && self.pmk.is_none() {
                self.pmk = outlined(self.pmk()).await;
            }
            let mut random = sme::sae_random(sae_seed.unwrap_or_default());
            let auth = if sae_seed.is_some() {
                Auth::Sae(self.password.as_bytes(), &mut random, Some(&mut self.sae))
            } else if bss.is_open() {
                Auth::Psk(None)
            } else {
                Auth::Psk(self.pmk)
            };
            let rsn = outlined(sme::connect_auth(radio, bss, auth, snonce))
                .await
                .map_err(SmeError::Connect)?;
            Ok(rsn)
        }

        fn nonce(&mut self) -> [u8; 32] {
            let mut n = [0u8; 32];
            for c in n.chunks_exact_mut(4) {
                c.copy_from_slice(&self.rng.next_u32().to_le_bytes());
            }
            n
        }

        /// PMK from the NVS cache, else PBKDF2 (seconds; a 64-digit hex
        /// credential is the PSK itself, S7) and cache it.
        async fn pmk(&self) -> Option<[u8; 32]> {
            let (ssid, pass) = (self.ssid.as_str(), self.password.as_str());
            let key = pmk_cache_key(ssid, pass);
            if let Some(e) = PERSIST_LOADED
                .try_get()
                .and_then(|r| r.pmk_cache)
                .filter(|e| e.key == key)
            {
                return Some(e.pmk);
            }
            let pmk = derive_pmk(pass, ssid).await?;
            if STORAGE_CTRL
                .try_send(StorageCmd::SavePmkCache(PmkCacheEntry { key, pmk }))
                .is_err()
            {
                log::warn!("{}: storage busy, PMK not cached", D::TAG);
            }
            Some(pmk)
        }

        /// Scan for the network: the known channels first, all channels
        /// when they miss it (S1); the PMK is derived meanwhile when WPA2
        /// may need it (S7). Learns the channels.
        async fn find(
            &mut self,
            radio: &mut D::Radio,
        ) -> Result<Vec<Bss, CONNECT_CANDIDATES>, SmeError<D::Error>> {
            if self.known.is_empty()
                && let Some(n) = stored_net_channels(net_channels_key(&self.ssid))
            {
                self.known = KnownChannels::from_slice(&n.channels);
            }
            let known = self.known.within(D::CHANNELS);
            let first: &[u8] = if known.is_empty() {
                D::CHANNELS
            } else {
                &known
            };
            let mut table = ScanTable::new();
            let need_pmk = self.pmk.is_none() && !self.password.is_empty();
            let (full, pmk) = {
                // PBKDF2 runs while the scans do (S7); kept only when an AP
                // of the network needs WPA2 (not for SAE or open).
                let mut pmk_job = pin!(async {
                    if need_pmk {
                        outlined(self.pmk()).await
                    } else {
                        None
                    }
                });
                let (full, done) = {
                    let mut scans = pin!(async {
                        outlined(sme::scan(radio, first, self.ssid.as_bytes(), &mut table)).await?;
                        if known.is_empty() {
                            return Ok(true);
                        }
                        // A strong AP there keeps the fast path; a weak one
                        // (below the roam threshold) or none: all channels,
                        // the list learnt anew (S1).
                        let best = self.candidates().best(&table, None, i8::MIN);
                        let best = best.map(|b| b.rssi);
                        if policy::known_channels_enough(best, SME_ROAM.threshold) {
                            return Ok(false);
                        }
                        log::info!(
                            "{}: {} on its channels {:?}: {:?} dBm, full scan",
                            D::TAG,
                            self.ssid,
                            known.as_slice(),
                            best
                        );
                        table.clear();
                        outlined(sme::scan(
                            radio,
                            D::CHANNELS,
                            self.ssid.as_bytes(),
                            &mut table,
                        ))
                        .await
                        .map(|()| true)
                    });
                    match select(&mut scans, &mut pmk_job).await {
                        Either::First(r) => (r, None),
                        Either::Second(p) => (scans.await, Some(p)),
                    }
                };
                let full = full?;
                let wpa2 = table
                    .iter()
                    .any(|b| self.candidates().fits(b) && !b.wpa3() && !b.is_open());
                let pmk = match done {
                    Some(p) => p,
                    None if need_pmk && wpa2 => pmk_job.await,
                    None => None,
                };
                (full, pmk)
            };
            if pmk.is_some() {
                self.pmk = pmk;
            }
            self.learn(&table, full);
            Ok(self.targets(&table, None))
        }
    }

    impl<D: SmeDongle> WifiControl for SmeWifi<D> {
        type Error = SmeError<D::Error>;

        fn configure_station(
            &mut self,
            ssid: &str,
            password: &str,
        ) -> Result<(), SmeError<D::Error>> {
            if self.ssid != ssid || self.password != password {
                // Another network: what was learnt about this one goes.
                self.pmk = None;
                self.sae.clear();
                self.blocked.clear();
            }
            if self.ssid != ssid {
                // Loaded from the record for the new SSID at the connect.
                self.known.clear();
            }
            self.ssid.clear();
            self.password.clear();
            self.ssid.push_str(ssid).map_err(|_| SmeError::TooLong)?;
            self.password
                .push_str(password)
                .map_err(|_| SmeError::TooLong)?;
            Ok(())
        }

        async fn connect(&mut self) -> Result<(), SmeError<D::Error>> {
            let mut radio = D::radio().ok_or(SmeError::NoDongle)?;
            let t0 = Instant::now();
            let targets = outlined(self.find(&mut radio)).await?;
            let mut result = Err(SmeError::NotFound);
            // The strongest first, the next ones while the failure points
            // at the AP and time is left (R2).
            for (i, bss) in targets.into_iter().enumerate() {
                if i > 0 && t0.elapsed() >= CONNECT_RETRY_BUDGET {
                    break;
                }
                let bssid = bss.bssid;
                result = outlined(self.join_new(&mut radio, bss, t0)).await;
                match &result {
                    // The next connect starts with another AP when this one
                    // is all that time allowed (R2 across attempts).
                    Err(e) if e.other_ap_may_work() => self.blocked.block(bssid, Instant::now()),
                    _ => break,
                }
            }
            result?;
            // Start awake; `serve_link` allows power save when idle.
            self.ps = matches!(D::power_save(&mut radio, false).await, Some(Err(_)));
            Ok(())
        }

        async fn disconnect(&mut self) {
            if let (Some(a), Some(mut radio)) = (self.assoc.take(), D::radio()) {
                let _ = sme::disconnect(&mut radio, &a.bss, a.rsn.as_ref()).await;
            }
        }

        async fn wait_for_disconnect(&mut self) {
            let Some(a) = self.assoc.as_mut() else {
                return;
            };
            let Some(mut radio) = D::radio() else {
                self.assoc = None;
                return;
            };
            let why = sme::supervise(&mut radio, &a.bss, &mut a.link, a.rsn.as_mut()).await;
            self.lost(&why);
        }

        async fn serve_link(&mut self, period: Duration) -> bool {
            let Some(mut radio) = D::radio() else {
                self.assoc = None;
                return true;
            };
            if self.assoc.is_none() {
                return true;
            }
            self.sync_power_save().await;
            if self.panel.is_none() {
                self.panel = DISPLAY_ON.receiver();
            }
            let Some(a) = self.assoc.as_mut() else {
                return true;
            };
            // A panel change ends the period early: power save follows at once.
            let tick = async {
                match self.panel.as_mut() {
                    Some(p) => {
                        let _ = select(p.changed(), Timer::after(period)).await;
                    }
                    None => Timer::after(period).await,
                }
            };
            // The tick only races the wait for the next frame: a rekey,
            // SA Query, ADDBA or BTM response in progress is finished (F1).
            let sup = outlined(sme::supervise_until(
                &mut radio,
                &a.bss,
                &mut a.link,
                a.rsn.as_mut(),
                tick,
            ));
            match sup.await {
                Some(LinkLoss::Steered(candidates)) => {
                    // 802.11v, still associated: the candidates' channels;
                    // without candidates ("disassociation imminent") as an
                    // ordinary roaming scan (F7). Any better-than-nothing
                    // AP of the network: this one is about to let us go.
                    let mut chans: Vec<u8, { policy::ROAM_CHANNELS }> = Vec::new();
                    for c in &candidates {
                        if D::CHANNELS.contains(&c.channel) && !chans.contains(&c.channel) {
                            let _ = chans.push(c.channel);
                        }
                    }
                    if chans.is_empty() {
                        chans = self.roam_plan();
                    }
                    log::info!(
                        "{}: steered by the AP, {} candidates, scanning {} channels",
                        D::TAG,
                        candidates.len(),
                        chans.len()
                    );
                    !outlined(self.roam_search(&chans, false)).await
                }
                Some(why) => {
                    self.lost(&why);
                    true
                }
                None => !outlined(self.maybe_roam()).await,
            }
        }

        async fn scan(&mut self, out: &mut ScanList) -> Result<(), SmeError<D::Error>> {
            let mut radio = D::radio().ok_or(SmeError::NoDongle)?;
            let mut table = ScanTable::new();
            // While associated (the link supervision is paused for it): in
            // portions away from the AP and back, as a roaming scan.
            match self.assoc.as_mut() {
                Some(a) => {
                    let r = outlined(sme::roam_scan(
                        &mut radio,
                        &a.bss,
                        &mut a.link,
                        a.rsn.as_mut(),
                        D::CHANNELS,
                        b"",
                        &mut table,
                    ))
                    .await;
                    match r {
                        Ok(()) | Err(LinkLoss::Steered(_)) => {}
                        Err(why) => self.lost(&why),
                    }
                }
                None => outlined(sme::scan(&mut radio, D::CHANNELS, b"", &mut table)).await?,
            }
            longfred_80211::sort_desc_by_key(&mut table, |b| b.rssi);
            for b in &table {
                if b.ssid.is_empty() || out.iter().any(|s| s.ssid == b.ssid) {
                    continue;
                }
                let info = SsidInfo {
                    ssid: b.ssid.clone(),
                    rssi: b.rssi,
                    open: b.is_open(),
                };
                if out.push(info).is_err() {
                    break;
                }
            }
            Ok(())
        }

        fn link_info(&mut self) -> Option<WifiLink> {
            self.assoc.as_ref().map(|a| WifiLink {
                ssid: a.bss.ssid.clone(),
                rssi: a.link.rssi,
                rssi_live: true,
                bssid: a.bss.bssid,
                channel: a.bss.channel,
                roaming: RoamStatus {
                    r: RoamState::offered(a.rsn.as_ref().and_then(Rsn::ft_mdid).is_some()),
                    k: RoamState::offered(a.bss.rm_neighbor),
                    v: RoamState::offered(a.bss.bss_transition),
                },
            })
        }
    }
}

/// RTL8811AU: the radio of [`super::rtl_dongle`], power save, Soft-AP.
#[cfg(feature = "wifi-rtl8821a")]
mod rtl {
    use embassy_time::{Duration, Timer};
    use longfred_80211::sme::CHANNELS_EU;
    use longfred_80211::softap::SoftAp;
    use longfred_app::brief::Brief;
    use longfred_rtl8821a::runtime::{RadioError, RadioHandle};

    use super::super::rtl_dongle::RTL;
    use super::Trng;
    use super::sme_wifi::{SmeDongle, SmeError, SmeWifi};

    pub(super) struct Rtl;

    impl SmeDongle for Rtl {
        type Error = RadioError;
        type Radio = RadioHandle<'static>;
        const TAG: &'static str = "rtl";
        const CHANNELS: &'static [u8] = &CHANNELS_EU;

        fn radio() -> Option<RadioHandle<'static>> {
            RTL.radio()
        }

        async fn power_save(
            r: &mut RadioHandle<'static>,
            on: bool,
        ) -> Option<Result<(), RadioError>> {
            Some(r.power_save(on).await)
        }
    }

    pub(super) type RtlWifi = SmeWifi<Rtl>;
    pub(super) type RtlError = SmeError<RadioError>;

    /// One Soft-AP run on the RTL8811AU (programming mode, WR6) until the
    /// dongle goes away.
    pub(super) async fn soft_ap_session(ssid: &str, pmk: Option<[u8; 32]>, rng: &mut Trng) {
        let Some(mut radio) = RTL.radio() else {
            Timer::after(Duration::from_millis(200)).await;
            return;
        };
        match SoftAp::new::<RadioError>(ssid, super::AP_CHANNEL, pmk, || rng.next_u32()) {
            Ok(mut ap) => {
                let e = ap.run(&mut radio).await;
                log::warn!("programming: Soft-AP stopped ({e:?})", e = Brief(&e));
                Timer::after(Duration::from_secs(1)).await;
            }
            Err(e) => {
                log::error!("programming: Soft-AP config {e:?}", e = Brief(&e));
                Timer::after(Duration::from_secs(60)).await;
            }
        }
    }
}

/// RTL8852BU: the radio of [`super::ax_dongle`], Soft-AP (WX6; no power
/// save yet: WX7).
#[cfg(feature = "wifi-rtl8852b")]
mod ax {
    use embassy_time::{Duration, Timer};
    use longfred_80211::sme::CHANNELS_EU;
    use longfred_80211::softap::SoftAp;
    use longfred_app::brief::Brief;
    use longfred_rtl8852b::runtime::{RadioError, RadioHandle};

    use super::super::ax_dongle::AX;
    use super::Trng;
    use super::sme_wifi::{SmeDongle, SmeError, SmeWifi};

    pub(super) struct Ax;

    impl SmeDongle for Ax {
        type Error = RadioError;
        type Radio = RadioHandle<'static>;
        const TAG: &'static str = "ax";
        /// 2.4 GHz until the 5 GHz tables of the 8852B.
        const CHANNELS: &'static [u8] = CHANNELS_EU.split_at(13).0;

        fn radio() -> Option<RadioHandle<'static>> {
            AX.radio()
        }

        async fn power_save(
            r: &mut RadioHandle<'static>,
            on: bool,
        ) -> Option<Result<(), RadioError>> {
            Some(r.power_save(on).await)
        }
    }

    pub(super) type AxWifi = SmeWifi<Ax>;
    pub(super) type AxError = SmeError<RadioError>;

    /// One Soft-AP run on the RTL8852BU (programming mode, WX6) until the
    /// dongle goes away.
    pub(super) async fn soft_ap_session(ssid: &str, pmk: Option<[u8; 32]>, rng: &mut Trng) {
        let Some(mut radio) = AX.radio() else {
            Timer::after(Duration::from_millis(200)).await;
            return;
        };
        match SoftAp::new::<RadioError>(ssid, super::AP_CHANNEL, pmk, || rng.next_u32()) {
            Ok(mut ap) => {
                let e = ap.run(&mut radio).await;
                log::warn!("programming: Soft-AP stopped ({e:?})", e = Brief(&e));
                Timer::after(Duration::from_secs(1)).await;
            }
            Err(e) => {
                log::error!("programming: Soft-AP config {e:?}", e = Brief(&e));
                Timer::after(Duration::from_secs(60)).await;
            }
        }
    }
}

/// AIC8800 station and Soft-AP (cecha `wifi-aic8800`).
#[cfg(feature = "wifi-aic8800")]
mod aic {
    use embassy_time::{Duration, Timer};
    use heapless::String;
    use longfred_aic8800::softap::SoftAp;
    use longfred_aic8800::station::{Station, StationError};
    use longfred_app::brief::Brief;
    use longfred_app::net::wifi::{ScanList, WifiControl};
    use longfred_app::net::{SsidInfo, WifiLink};
    use longfred_app::storage::{
        PERSIST_LOADED, STORAGE_CTRL, StorageCmd, save_net_channels, stored_net_channels,
    };
    use longfred_proto::network::RoamStatus;
    use longfred_proto::persist::{NetChannels, PmkCacheEntry, net_channels_key, pmk_cache_key};

    use super::super::aic_dongle::SHARED;
    use super::super::dongle::{NET, NET_RX, NET_TX};
    use super::{AP_CHANNEL, Trng};

    /// Station + credentials of the network to join.
    pub(super) struct AicWifi {
        station: Station<'static, NET_RX, NET_TX>,
        ssid: String<32>,
        password: String<64>,
        rng: Trng,
    }

    impl AicWifi {
        #[must_use]
        pub fn new(rng: Trng) -> Self {
            Self {
                station: Station::new(&SHARED, &NET),
                ssid: String::new(),
                password: String::new(),
                rng,
            }
        }

        fn nonce(&mut self) -> [u8; 32] {
            let mut n = [0u8; 32];
            for c in n.chunks_exact_mut(4) {
                c.copy_from_slice(&self.rng.next_u32().to_le_bytes());
            }
            n
        }
    }

    impl WifiControl for AicWifi {
        type Error = StationError;

        fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), StationError> {
            if self.ssid != ssid || self.password != password {
                // Another network: its channels come from the record.
                self.station.forget_network();
            }
            self.ssid.clear();
            self.password.clear();
            self.ssid
                .push_str(ssid)
                .map_err(|_| StationError::NotFound)?;
            self.password
                .push_str(password)
                .map_err(|_| StationError::AuthFailed)?;
            Ok(())
        }

        async fn connect(&mut self) -> Result<(), StationError> {
            let snonce = self.nonce();
            // WPA3-SAE scalars: a separate TRNG draw (the SNonce goes out in
            // clear), only from a healthy TRNG (W8; WPA2 only otherwise).
            if let Some(seed) = self.rng.seed() {
                self.station.set_sae_seed(seed);
            } else {
                log::error!("aic: TRNG degraded, WPA3-SAE refused");
                self.station.forget_sae_seed();
            }
            let (ssid, password) = (self.ssid.as_str(), self.password.as_str());
            // PBKDF2 (4096 x 2 HMAC-SHA1) takes seconds here: reuse the stored PMK.
            let key = pmk_cache_key(ssid, password);
            let stored = PERSIST_LOADED
                .try_get()
                .and_then(|r| r.pmk_cache)
                .filter(|e| e.key == key);
            if let Some(e) = stored {
                self.station.preload_pmk(ssid, password, e.pmk);
            }
            // The channels of the network (S1), kept in the record.
            let ch_key = net_channels_key(ssid);
            if self.station.known_channels().is_empty()
                && let Some(n) = stored_net_channels(ch_key)
            {
                self.station.set_known_channels(&n.channels);
            }
            self.station.connect(ssid, password, snonce).await?;
            let entry = NetChannels {
                key: ch_key,
                channels: heapless::Vec::from_slice(self.station.known_channels())
                    .unwrap_or_default(),
            };
            if !entry.channels.is_empty() && !save_net_channels(entry) {
                log::warn!("aic: storage busy, channels not saved");
            }
            if let Some(pmk) = self.station.cached_pmk(ssid, password)
                && stored.is_none_or(|e| e.pmk != pmk)
            {
                let entry = PmkCacheEntry { key, pmk };
                if STORAGE_CTRL
                    .try_send(StorageCmd::SavePmkCache(entry))
                    .is_err()
                {
                    log::warn!("aic: storage busy, PMK not cached");
                }
            }
            // Latency first (plan 001 §4); a refusal only costs battery.
            if let Err(e) = self.station.power_save(false).await {
                log::warn!("aic: power save off refused: {e:?}", e = Brief(&e));
            }
            Ok(())
        }

        async fn disconnect(&mut self) {
            self.station.disconnect().await;
        }

        async fn wait_for_disconnect(&mut self) {
            self.station.wait_for_disconnect().await;
        }

        async fn serve_link(&mut self, period: Duration) -> bool {
            // Open networks roam too (the passphrase is then unused).
            let snonce = self.nonce();
            self.station
                .serve(Some(period), Some((self.password.as_str(), snonce)))
                .await
        }

        async fn scan(&mut self, out: &mut ScanList) -> Result<(), StationError> {
            for b in self.station.scan().await? {
                if b.ssid.is_empty() || out.iter().any(|s| s.ssid == b.ssid) {
                    continue;
                }
                let info = SsidInfo {
                    ssid: b.ssid.clone(),
                    rssi: b.rssi,
                    open: b.rsne.is_empty(),
                };
                if out.push(info).is_err() {
                    break;
                }
            }
            Ok(())
        }

        fn link_info(&mut self) -> Option<WifiLink> {
            // RSSI as seen in the scan; live RSSI (`MM_GET_STA_INFO`) later.
            self.station.link().map(|b| WifiLink {
                ssid: b.ssid.clone(),
                rssi: b.rssi,
                rssi_live: false,
                bssid: b.bssid,
                channel: b.channel(),
                roaming: RoamStatus::UNSUPPORTED,
            })
        }
    }

    /// One Soft-AP run on the AIC8800 (until the dongle goes away).
    pub(super) async fn soft_ap_session(ssid: &str, pmk: Option<[u8; 32]>, rng: &mut Trng) {
        if SHARED.vif().is_none() {
            Timer::after(Duration::from_millis(200)).await;
            return;
        }
        let mut ap = match SoftAp::new(&SHARED, &NET, ssid, AP_CHANNEL, pmk, || rng.next_u32()) {
            Ok(ap) => ap,
            Err(e) => {
                log::error!("programming: Soft-AP config {e:?}", e = Brief(&e));
                Timer::after(Duration::from_secs(60)).await;
                return;
            }
        };
        match ap.start().await {
            Ok(()) => {
                let e = ap.run().await;
                log::warn!("programming: Soft-AP stopped ({e:?})", e = Brief(&e));
            }
            Err(e) => {
                log::error!("programming: Soft-AP start failed: {e:?}", e = Brief(&e));
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    }
}
