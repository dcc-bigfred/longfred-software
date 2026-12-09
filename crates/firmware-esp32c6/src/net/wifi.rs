//! ESP32-C6 Wi-Fi driver for the shared station state machine
//! ([`longfred_app::net::wifi`]): esp-radio `WifiController` behind `WifiControl`.
//!
//! esp-radio clears the 802.11k/v/r bits of the IDF station config, so the
//! IDF never roams by itself: [`EspWifi::serve_link`] does (review F6) with
//! the shared decision of [`longfred_app::net::roam`] — averaged RSSI below
//! a threshold, a scan for the SSID, a clearly stronger BSSID of the
//! network, at most one scan per interval. The move itself goes through
//! the caller's protected connect: `serve_link` leaves the AP and reports
//! the drop, the next `configure_station` / `connect` join the chosen BSSID
//! on its channel (a cancelled IDF connect would leave the radio busy).
//!
//! A roaming scan cut short (the caller drops `serve_link` for a command)
//! keeps running in the radio: esp-radio 1.0.0-beta.0 only frees the AP
//! list when `scan_async` is dropped, it does not stop the scan. Calling
//! the IDF meanwhile is unsafe: an error code esp-radio does not map
//! (`ESP_ERR_WIFI_STATE` for a radio that is busy) is a panic in
//! `WifiError::from_error_code`, not an `Err`; and the late `ScanDone` of
//! the old scan would end a new `scan_async` early. So every call that
//! reaches the radio first waits for that scan ([`EspWifi::settle_scan`]),
//! and `configure_station` (not async) leaves its settings to `connect`.

use embassy_futures::select::{Either, select};
use embassy_net::Runner;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_radio::wifi::{
    AuthenticationMethod, Config as WifiConfig, Interface, PowerSaveMode, Protocol, Protocols,
    WifiController, WifiError,
    event::EventInfo,
    scan::ScanConfig,
    sta::{ScanMethod, StationConfig},
};
use log::{info, warn};
use longfred_app::net::roam::{ESP_ROAM, Roaming, Seen};
pub use longfred_app::net::wifi::{
    ScanList, WifiControl, config_task, dhcp_config_with_hostname, run_connection, status_task,
};

use crate::config;
use crate::net::{SsidInfo, WifiLink};
use longfred_proto::network::RoamStatus;

/// embassy-net driver type provided by esp-radio (STA).
pub type NetDriver = Interface;

/// A scan of ours is over (`ScanDone` or not) this long after it started:
/// 13 channels of up to 20 ms active dwell, plus the returns to the AP's
/// channel while associated, with a wide margin.
const SCAN_SETTLE: Duration = Duration::from_millis(1500);
/// A user scan that the radio refused (a mapped error) is tried again
/// until this long after the first try.
const SCAN_RETRY: Duration = Duration::from_millis(2000);

/// esp-radio station controller.
pub struct EspWifi {
    controller: WifiController<'static>,
    ssid: heapless::String<32>,
    password: heapless::String<64>,
    roaming: Roaming,
    /// The BSSID and channel chosen by a roaming scan: the next connect
    /// joins it (once).
    roam_to: Option<([u8; 6], u8)>,
    /// Start of a scan of ours that may still run in the radio (its
    /// future was dropped before `ScanDone`).
    scan_started: Option<Instant>,
    /// `configure_station` came while such a scan might run: the
    /// settings go to the radio at the next `connect`.
    config_due: bool,
}

impl EspWifi {
    #[must_use]
    pub const fn new(controller: WifiController<'static>) -> Self {
        Self {
            controller,
            ssid: heapless::String::new(),
            password: heapless::String::new(),
            roaming: Roaming::new(ESP_ROAM),
            roam_to: None,
            scan_started: None,
            config_due: false,
        }
    }

    /// Wait until a scan of ours that was cut short is over: its
    /// `ScanDone`, or [`SCAN_SETTLE`] after it started (a `ScanDone` that
    /// came before we listened is not seen).
    async fn settle_scan(&mut self) {
        let Some(t0) = self.scan_started.take() else {
            return;
        };
        let Some(left) = (t0 + SCAN_SETTLE).checked_duration_since(Instant::now()) else {
            return;
        };
        info!("wifi: waiting for an unfinished scan");
        match self.controller.subscribe() {
            Ok(mut events) => {
                let _ = with_timeout(left, async {
                    while !matches!(events.next_event_pure().await, EventInfo::ScanDone { .. }) {}
                })
                .await;
            }
            Err(_) => Timer::after(left).await,
        }
    }

    /// Before a scan of ours: an unfinished one waited for, this one
    /// marked as running (cleared when `scan_async` returns; a scan cut
    /// short stays marked).
    async fn begin_scan(&mut self) {
        self.settle_scan().await;
        self.scan_started = Some(Instant::now());
    }

    /// Credentials, roam target, power save, protocols to the radio.
    fn apply_config(&mut self) -> Result<(), WifiError> {
        let cfg = self.station_config(self.roam_to);
        self.controller.set_config(&cfg)?;
        #[cfg(feature = "wifi-tx-limit")]
        if let Err(e) = self
            .controller
            .set_max_tx_power(crate::board::pins::WIFI_MAX_TX_POWER)
        {
            warn!("wifi set_max_tx_power error: {:?}", e);
        }
        if config::network::WIFI_FORCE_POWER_SAVE_NONE
            && let Err(e) = self.controller.set_power_saving(PowerSaveMode::None)
        {
            warn!("wifi set_power_saving error: {:?}", e);
        }
        if config::network::WIFI_ENABLE_11AX {
            let protocols = Protocols::default()
                .with_2_4(Protocol::B | Protocol::G | Protocol::N | Protocol::AX);
            if let Err(e) = self.controller.set_protocols(protocols) {
                warn!("wifi set_protocols error: {:?}", e);
            }
        }
        Ok(())
    }

    /// Station config for the credentials: every channel scanned and the
    /// strongest AP taken (not the first one found from channel 1), or
    /// `target` (BSSID and channel of a roam).
    fn station_config(&self, target: Option<([u8; 6], u8)>) -> WifiConfig {
        // The auth method is IDF's scan threshold: the default
        // (`Wpa2Personal`) never joins an open network. Open only without a
        // passphrase, WPA2 at least with one (no open twin, W1).
        let auth = if self.password.is_empty() {
            AuthenticationMethod::None
        } else {
            AuthenticationMethod::Wpa2Personal
        };
        let mut c = StationConfig::default()
            .with_ssid(self.ssid.as_str())
            .with_auth_method(auth)
            .with_password(self.password.as_str().into())
            .with_scan_method(ScanMethod::AllChannels);
        if let Some((bssid, channel)) = target {
            c = c.with_bssid(bssid).with_channel(channel);
        }
        WifiConfig::Station(c)
    }

    /// Roaming scan for the SSID; a target is kept for the next connect
    /// and the AP left. `true` = no association left.
    async fn roam(&mut self) -> bool {
        let current = self.controller.ap_info().ok().map(|a| a.bssid);
        let cfg = ScanConfig::default().with_ssid(self.ssid.as_str());
        self.begin_scan().await;
        let found = self.controller.scan_async(&cfg).await;
        self.scan_started = None;
        let found = match found {
            Ok(f) => f,
            Err(e) => {
                warn!("wifi roaming scan error: {:?}", e);
                return !self.controller.is_connected();
            }
        };
        let open = self.password.is_empty();
        let seen = found
            .iter()
            .filter(|ap| {
                ap.ssid.as_str() == self.ssid.as_str()
                    && (ap.auth_method == Some(AuthenticationMethod::None)) == open
            })
            .map(|ap| Seen {
                bssid: ap.bssid,
                channel: ap.channel,
                rssi: ap.signal_strength,
            });
        let Some(t) = self.roaming.pick(current, seen) else {
            return !self.controller.is_connected();
        };
        info!(
            "wifi: roaming to {:02x?} channel {} ({} dBm, average {:?} dBm)",
            t.bssid,
            t.channel,
            t.rssi,
            self.roaming.average()
        );
        self.roam_to = Some((t.bssid, t.channel));
        let _ = self.controller.disconnect_async().await;
        true
    }
}

impl WifiControl for EspWifi {
    type Error = WifiError;

    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), WifiError> {
        if self.ssid != ssid || self.password != password {
            self.roam_to = None;
        }
        self.ssid.clear();
        self.password.clear();
        self.ssid
            .push_str(ssid)
            .map_err(|_| WifiError::InvalidArguments)?;
        self.password
            .push_str(password)
            .map_err(|_| WifiError::InvalidArguments)?;
        if self.scan_started.is_some() {
            // Not while a cut-short scan may run: at the connect.
            self.config_due = true;
            return Ok(());
        }
        self.config_due = false;
        self.apply_config()
    }

    async fn connect(&mut self) -> Result<(), WifiError> {
        self.settle_scan().await;
        if core::mem::take(&mut self.config_due) {
            self.apply_config()?;
        }
        // A roam target counts once: a failure falls back to any AP of the
        // network at the next attempt (its `configure_station`).
        self.roam_to = None;
        self.roaming.reset();
        self.controller.connect_async().await.map(|_| ())
    }

    async fn disconnect(&mut self) {
        self.settle_scan().await;
        let _ = self.controller.disconnect_async().await;
    }

    async fn wait_for_disconnect(&mut self) {
        let _ = self.controller.wait_for_disconnect_async().await;
    }

    async fn serve_link(&mut self, period: Duration) -> bool {
        if let Either::First(_) = select(
            self.controller.wait_for_disconnect_async(),
            Timer::after(period),
        )
        .await
        {
            return true;
        }
        let Ok(rssi) = self.controller.rssi() else {
            return false;
        };
        let rssi = i8::try_from(rssi.clamp(i32::from(i8::MIN), i32::from(i8::MAX))).unwrap_or(0);
        if !self.roaming.sample(rssi, Instant::now()) {
            return false;
        }
        self.roam().await
    }

    async fn scan(&mut self, out: &mut ScanList) -> Result<(), WifiError> {
        // Waits for a cut-short roaming scan first; a refusal the radio
        // reports as an error is tried again for a while.
        let t0 = Instant::now();
        let found = loop {
            self.begin_scan().await;
            let r = self.controller.scan_async(&ScanConfig::default()).await;
            self.scan_started = None;
            match r {
                Ok(f) => break f,
                Err(e) if t0.elapsed() < SCAN_RETRY => {
                    warn!("wifi scan error {:?}, again", e);
                    Timer::after(Duration::from_millis(200)).await;
                }
                Err(e) => return Err(e),
            }
        };
        for ap in found {
            let mut ssid = heapless::String::new();
            let _ = ssid.push_str(ap.ssid.as_str());
            let info = SsidInfo {
                ssid,
                rssi: ap.signal_strength,
                open: ap.auth_method == Some(AuthenticationMethod::None),
            };
            if out.push(info).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn link_info(&mut self) -> Option<WifiLink> {
        let mut link = WifiLink {
            ssid: heapless::String::new(),
            rssi: 0,
            rssi_live: true,
            bssid: [0; 6],
            channel: 0,
            roaming: RoamStatus::UNSUPPORTED,
        };
        if let Ok(ap) = self.controller.ap_info() {
            let _ = link.ssid.push_str(ap.ssid.as_str());
            link.bssid = ap.bssid;
            link.channel = ap.channel;
            link.rssi = ap.signal_strength;
        }
        if let Ok(rssi) = self.controller.rssi() {
            link.rssi = rssi.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8;
        }
        if link.ssid.is_empty() && link.rssi == 0 && link.channel == 0 {
            None
        } else {
            Some(link)
        }
    }
}

/// Station connection task (scan / connect / disable via `WIFI_CTRL`).
#[embassy_executor::task]
pub async fn connection(controller: WifiController<'static>) {
    run_connection(EspWifi::new(controller)).await
}

/// embassy-net stack task (packet handling / DHCP).
#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, NetDriver>) -> ! {
    runner.run().await
}
