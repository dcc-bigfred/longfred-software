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

use super::dongle::{Chip, active_chip};
use super::trng::Trng;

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
        match active_chip() {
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
    use embassy_futures::select::{Either, select};
    use embassy_time::{Duration, Instant, Timer};
    use heapless::{String, Vec};
    use longfred_80211::outline::outlined;
    use longfred_80211::roam::Neighbors;
    use longfred_80211::sme::{
        self, Auth, Bss, ConnectError, LinkLoss, LinkState, Rsn, ScanTable, is_dfs,
    };
    use longfred_aic8800::station::derive_pmk;
    use longfred_app::brief::Brief;
    use longfred_app::net::wifi::{ScanList, WifiControl};
    use longfred_app::net::{SsidInfo, WifiLink};
    use longfred_app::storage::{PERSIST_LOADED, STORAGE_CTRL, StorageCmd};
    use longfred_app::ui::DISPLAY_ON;
    use longfred_proto::persist::{PmkCacheEntry, pmk_cache_key};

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
        NotFound,
        Connect(ConnectError<E>),
        TooLong,
    }

    impl<E> From<E> for SmeError<E> {
        fn from(e: E) -> Self {
            Self::Radio(e)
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

    /// Roam below this beacon RSSI (dBm), to an AP at least `ROAM_DELTA`
    /// stronger, at most every `ROAM_BACKOFF` (as the AIC8800 station).
    const ROAM_THRESHOLD: i8 = -70;
    const ROAM_DELTA: i8 = 8;
    const ROAM_BACKOFF: Duration = Duration::from_secs(10);

    /// Credentials and the current association.
    pub(super) struct SmeWifi<D> {
        ssid: String<32>,
        password: String<64>,
        assoc: Option<Assoc>,
        rng: Trng,
        /// PMK of the network (full reconnect while roaming).
        pmk: Option<[u8; 32]>,
        last_roam: Option<Instant>,
        token: u8,
        /// Leisure power save allowed in the dongle.
        ps: bool,
        panel: Option<PanelRx>,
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
                last_roam: None,
                token: 0,
                ps: false,
                panel: None,
                _dongle: core::marker::PhantomData,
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

        /// Channels for a roaming scan: the neighbor report, else the
        /// current band without DFS (short absence from the AP); only those
        /// the radio tunes to.
        fn roam_channels(cur: &Bss, n: &Neighbors) -> Vec<u8, 16> {
            let mut v: Vec<u8, 16> = Vec::new();
            if n.is_empty() {
                for &c in D::CHANNELS
                    .iter()
                    .filter(|&&c| (c > 14) == cur.is_5g() && !is_dfs(c))
                {
                    let _ = v.push(c);
                }
                return v;
            }
            for c in n
                .iter()
                .map(|x| x.channel)
                .chain(core::iter::once(cur.channel))
            {
                if D::CHANNELS.contains(&c) && !v.contains(&c) {
                    let _ = v.push(c);
                }
            }
            v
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
            self.last_roam = Some(t0);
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
            match outlined(self.secure_join(&mut radio, &target)).await {
                Ok(rsn) => {
                    log::info!(
                        "{}: roamed to {:02x?} (channel {}) in {} ms",
                        D::TAG,
                        target.bssid,
                        target.channel,
                        t0.elapsed().as_millis()
                    );
                    self.assoc = Some(Assoc {
                        link: LinkState::new(target.rssi),
                        bss: target,
                        rsn,
                    });
                    true
                }
                Err(e) => {
                    log::warn!(
                        "{}: roam to {:02x?} failed: {e:?}",
                        D::TAG,
                        target.bssid,
                        e = Brief(&e)
                    );
                    false
                }
            }
        }

        /// Scan `channels` for the best AP of our SSID other than the
        /// current one, at least `min_rssi` strong. `linked`: still
        /// associated (the AP buffers our frames meanwhile, the caller
        /// returns to it unless it roams); else the AP was left.
        async fn find_target(
            &mut self,
            channels: &[u8],
            min_rssi: i8,
            linked: bool,
        ) -> Option<Bss> {
            let mut radio = D::radio()?;
            let a = self.assoc.as_ref()?;
            let cur = a.bss.bssid;
            let mut table = ScanTable::new();
            let ssid = self.ssid.as_bytes();
            let r = if linked {
                outlined(sme::scan_away(
                    &mut radio, &a.bss, channels, ssid, &mut table,
                ))
                .await
            } else {
                outlined(sme::scan(&mut radio, channels, ssid, &mut table)).await
            };
            if r.is_err() {
                return None;
            }
            table
                .into_iter()
                .filter(|b| b.ssid == self.ssid && b.bssid != cur && b.rssi >= min_rssi)
                .max_by_key(|b| b.rssi)
        }

        /// RSSI-triggered roaming (between supervision periods). `false` =
        /// no association left.
        async fn maybe_roam(&mut self) -> bool {
            let Some(a) = self.assoc.as_ref() else {
                return false;
            };
            if a.link.rssi >= ROAM_THRESHOLD
                || self.last_roam.is_some_and(|t| t.elapsed() < ROAM_BACKOFF)
            {
                return true;
            }
            self.last_roam = Some(Instant::now());
            let chans = Self::roam_channels(&a.bss, &a.link.neighbors);
            let min = a.link.rssi.saturating_add(ROAM_DELTA);
            if let Some(t) = self.find_target(&chans, min, true).await {
                return self.roam_to(t).await;
            }
            // No better AP: back to the current one's channel.
            let (Some(mut radio), Some(a)) = (D::radio(), self.assoc.as_mut()) else {
                return false;
            };
            outlined(sme::return_to(&mut radio, &a.bss, &mut a.link))
                .await
                .is_ok()
        }

        /// Security of `bss`: WPA3-SAE (FT-SAE) when the AP offers it, also
        /// on WPA2/WPA3 transition networks (no PBKDF2 then); else WPA2-PSK
        /// with the cached PMK, or open.
        async fn secure_join(
            &mut self,
            radio: &mut D::Radio,
            bss: &Bss,
        ) -> Result<Option<Rsn>, SmeError<D::Error>> {
            let snonce = self.nonce();
            if !bss.wpa3() && !bss.is_open() && self.pmk.is_none() {
                self.pmk = outlined(self.pmk()).await;
            }
            let rng = &mut self.rng;
            let mut random = || {
                let mut n = [0u8; 32];
                for c in n.chunks_exact_mut(4) {
                    c.copy_from_slice(&rng.next_u32().to_le_bytes());
                }
                n
            };
            let auth = if bss.wpa3() {
                Auth::Sae(self.password.as_bytes(), &mut random)
            } else {
                Auth::Psk(self.pmk)
            };
            outlined(sme::connect_auth(radio, bss, auth, snonce))
                .await
                .map_err(SmeError::Connect)
        }

        fn nonce(&mut self) -> [u8; 32] {
            let mut n = [0u8; 32];
            for c in n.chunks_exact_mut(4) {
                c.copy_from_slice(&self.rng.next_u32().to_le_bytes());
            }
            n
        }

        /// PMK from the NVS cache, else PBKDF2 (seconds) and cache it.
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
    }

    impl<D: SmeDongle> WifiControl for SmeWifi<D> {
        type Error = SmeError<D::Error>;

        fn configure_station(
            &mut self,
            ssid: &str,
            password: &str,
        ) -> Result<(), SmeError<D::Error>> {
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
            let mut table = ScanTable::new();
            outlined(sme::scan(
                &mut radio,
                D::CHANNELS,
                self.ssid.as_bytes(),
                &mut table,
            ))
            .await?;
            let best = table
                .iter()
                .filter(|b| b.ssid == self.ssid)
                .max_by_key(|b| b.rssi)
                .cloned()
                .ok_or(SmeError::NotFound)?;
            self.pmk = None;
            let rsn = outlined(self.secure_join(&mut radio, &best)).await?;
            log::info!(
                "{}: joined {} ({:02x?}) channel {}, {} dBm, {}",
                D::TAG,
                best.ssid,
                best.bssid,
                best.channel,
                best.rssi,
                match &rsn {
                    None => "open",
                    Some(r) if r.sae() && r.ft_mdid().is_some() => "WPA3 FT-SAE",
                    Some(r) if r.sae() => "WPA3-SAE",
                    Some(r) if r.ft_mdid().is_some() => "WPA2 FT-PSK",
                    Some(r) if r.pmf => "WPA2 + PMF",
                    Some(_) => "WPA2",
                }
            );
            self.token = self.token.wrapping_add(1);
            let _ = outlined(sme::request_neighbors(
                &mut radio,
                &best,
                rsn.as_ref(),
                self.token,
            ))
            .await;
            // Start awake; `serve_link` allows power save when idle.
            self.ps = matches!(D::power_save(&mut radio, false).await, Some(Err(_)));
            let link = LinkState::new(best.rssi);
            self.assoc = Some(Assoc {
                bss: best,
                link,
                rsn,
            });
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
            log::warn!(
                "{}: link to {} lost: {why:?}",
                D::TAG,
                a.bss.ssid,
                why = Brief(&why)
            );
            self.assoc = None;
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
            let sup = outlined(sme::supervise(
                &mut radio,
                &a.bss,
                &mut a.link,
                a.rsn.as_mut(),
            ));
            // A panel change ends the period early: power save follows at once.
            let tick = async {
                match self.panel.as_mut() {
                    Some(p) => {
                        let _ = select(p.changed(), Timer::after(period)).await;
                    }
                    None => Timer::after(period).await,
                }
            };
            match select(sup, tick).await {
                Either::First(LinkLoss::Steered(candidates)) => {
                    // 802.11v: scan the candidates' channels, take the best.
                    let mut chans: Vec<u8, 16> = Vec::new();
                    for c in &candidates {
                        if D::CHANNELS.contains(&c.channel) && !chans.contains(&c.channel) {
                            let _ = chans.push(c.channel);
                        }
                    }
                    log::info!(
                        "{}: steered by the AP, {} candidates",
                        D::TAG,
                        candidates.len()
                    );
                    // `supervise` left the AP: a plain scan.
                    if let Some(t) = self.find_target(&chans, i8::MIN, false).await {
                        !self.roam_to(t).await
                    } else {
                        // `supervise` already left the AP.
                        self.assoc = None;
                        true
                    }
                }
                Either::First(why) => {
                    if let Some(a) = self.assoc.take() {
                        log::warn!(
                            "{}: link to {} lost: {why:?}",
                            D::TAG,
                            a.bss.ssid,
                            why = Brief(&why)
                        );
                    }
                    true
                }
                Either::Second(()) => !self.maybe_roam().await,
            }
        }

        async fn scan(&mut self, out: &mut ScanList) -> Result<(), SmeError<D::Error>> {
            let mut radio = D::radio().ok_or(SmeError::NoDongle)?;
            let mut table = ScanTable::new();
            // While associated (the link supervision is paused for it):
            // away from the AP and back, as a roaming scan.
            let r = match self.assoc.as_ref() {
                Some(a) => {
                    outlined(sme::scan_away(
                        &mut radio,
                        &a.bss,
                        D::CHANNELS,
                        b"",
                        &mut table,
                    ))
                    .await
                }
                None => outlined(sme::scan(&mut radio, D::CHANNELS, b"", &mut table)).await,
            };
            if let Some(a) = self.assoc.as_mut() {
                outlined(sme::return_to(&mut radio, &a.bss, &mut a.link)).await?;
            }
            r?;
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
                bssid: a.bss.bssid,
                channel: a.bss.channel,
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
    use longfred_app::storage::{PERSIST_LOADED, STORAGE_CTRL, StorageCmd};
    use longfred_proto::persist::{PmkCacheEntry, pmk_cache_key};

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
            // WPA3-SAE scalars: a separate TRNG draw (the SNonce goes out in clear).
            let seed = self.nonce();
            self.station.set_sae_seed(seed);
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
            self.station.connect(ssid, password, snonce).await?;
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
                bssid: b.bssid,
                channel: b.channel(),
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
