//! Wi-Fi station state machine over a [`WifiControl`] driver (plan v1b §9.3).
//!
//! The chip crate implements [`WifiControl`] (ESP32-C6: esp-radio; LPC55: the
//! AIC8800 USB dongle) and runs [`run_connection`] in an embassy task. The
//! domain talks to it only through [`WIFI_CTRL`] / [`STATE`] / [`WIFI_SCAN`] /
//! [`WIFI_LINK`]. [`WifiCmd::Disable`] parks the radio for LocoNet mode (D5):
//! no auto-rejoin until [`WifiCmd::Enable`].

use crate::brief::Brief;
use core::pin::pin;

use embassy_futures::select::{Either, select};
use embassy_net::{ConfigV4, DhcpConfig, Ipv4Address, Ipv4Cidr, Stack, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Receiver;
use embassy_time::{Duration, Instant, Timer};
use heapless::String;
use log::{error, info, warn};

use crate::config;
use crate::config::sizes;
use crate::net::{
    NET_CONFIG_CTRL, NetStatus, STA_NET, STATE, SsidInfo, StaNet, WIFI_CTRL, WIFI_CTRL_DEPTH,
    WIFI_HOSTNAME, WIFI_LINK, WIFI_SCAN, WifiCmd, WifiLink,
};

/// Scan results buffer.
pub type ScanList = heapless::Vec<SsidInfo, { sizes::MAX_FOUND_SSIDS }>;

/// Station-mode radio driver.
#[allow(async_fn_in_trait)]
pub trait WifiControl {
    /// Driver error (logged only).
    type Error: core::fmt::Debug;

    /// Set SSID / passphrase and the latency options (power save off, 11ax).
    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), Self::Error>;

    /// Associate (and run the WPA handshake). The future may be polled again
    /// after a timeout; dropping it mid-connect may leave the radio connecting.
    async fn connect(&mut self) -> Result<(), Self::Error>;

    /// Leave the network.
    async fn disconnect(&mut self);

    /// Resolve when the association drops.
    async fn wait_for_disconnect(&mut self);

    /// Keep the association for up to `period`; `true` when it dropped.
    /// Drivers that roam (AIC8800) do it here and finish a roam in progress
    /// before returning, so the caller's periodic link refresh never cancels
    /// a handshake halfway.
    async fn serve_link(&mut self, period: Duration) -> bool {
        matches!(
            select(self.wait_for_disconnect(), Timer::after(period)).await,
            Either::First(())
        )
    }

    /// Scan for networks (empty SSIDs are filtered by the caller).
    async fn scan(&mut self, out: &mut ScanList) -> Result<(), Self::Error>;

    /// Current AP, RSSI, channel; `None` when not associated.
    fn link_info(&mut self) -> Option<WifiLink>;

    /// Power the radio down (LocoNet mode). Default: nothing beyond disconnect.
    async fn power_down(&mut self) {}

    /// Power the radio back up after [`Self::power_down`].
    async fn power_up(&mut self) {}
}

/// A driver kept in a `static` (its scan table and station state stay out
/// of the task future).
impl<T: WifiControl> WifiControl for &mut T {
    type Error = T::Error;
    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), Self::Error> {
        (**self).configure_station(ssid, password)
    }
    async fn connect(&mut self) -> Result<(), Self::Error> {
        (**self).connect().await
    }
    async fn disconnect(&mut self) {
        (**self).disconnect().await;
    }
    async fn wait_for_disconnect(&mut self) {
        (**self).wait_for_disconnect().await;
    }
    async fn serve_link(&mut self, period: Duration) -> bool {
        (**self).serve_link(period).await
    }
    async fn scan(&mut self, out: &mut ScanList) -> Result<(), Self::Error> {
        (**self).scan(out).await
    }
    fn link_info(&mut self) -> Option<WifiLink> {
        (**self).link_info()
    }
    async fn power_down(&mut self) {
        (**self).power_down().await;
    }
    async fn power_up(&mut self) {
        (**self).power_up().await;
    }
}

type CtrlRx = Receiver<'static, CriticalSectionRawMutex, WifiCmd, WIFI_CTRL_DEPTH>;

/// Last credentials, re-used after [`WifiCmd::Enable`].
#[derive(Clone)]
struct Credentials {
    ssid: String<32>,
    password: String<64>,
}

/// Connection task body: serves [`WIFI_CTRL`] forever.
pub async fn run_connection(mut wifi: impl WifiControl) -> ! {
    let ctrl_rx = WIFI_CTRL.receiver();
    let mut pending: Option<WifiCmd> = None;
    let mut last: Option<Credentials> = None;

    loop {
        let cmd = match pending.take() {
            Some(c) => c,
            None => ctrl_rx.receive().await,
        };
        match cmd {
            WifiCmd::Scan => publish_scan(&mut wifi).await,
            WifiCmd::Enable => wifi.power_up().await,
            WifiCmd::Disable => {
                pending = park(&mut wifi, &ctrl_rx, &mut last).await;
            }
            WifiCmd::Connect { ssid, password } => {
                last = Some(Credentials {
                    ssid: ssid.clone(),
                    password: password.clone(),
                });
                let stable = Duration::from_millis(config::network::WIFI_LINK_STABLE_MS);
                pending =
                    stay_connected(&mut wifi, &ctrl_rx, ssid, password, &mut last, stable).await;
            }
        }
    }
}

/// Radio off until [`WifiCmd::Enable`]; then rejoin the last network.
async fn park(
    wifi: &mut impl WifiControl,
    ctrl_rx: &CtrlRx,
    last: &mut Option<Credentials>,
) -> Option<WifiCmd> {
    info!("wifi: disabled (radio parked)");
    wifi.disconnect().await;
    WIFI_LINK.sender().send(None);
    STATE.sender().send(NetStatus::Disconnected);
    wifi.power_down().await;
    loop {
        match ctrl_rx.receive().await {
            WifiCmd::Enable => break,
            WifiCmd::Connect { ssid, password } => {
                // Remember for Enable; do not touch the parked radio.
                *last = Some(Credentials { ssid, password });
            }
            WifiCmd::Scan => WIFI_SCAN.signal(ScanList::new()),
            WifiCmd::Disable => {}
        }
    }
    info!("wifi: enabled");
    wifi.power_up().await;
    last.clone().map(|c| WifiCmd::Connect {
        ssid: c.ssid,
        password: c.password,
    })
}

/// Join `ssid`, keep the association, rejoin with backoff. Returns the command
/// that ended this phase.
///
/// The backoff follows failed attempts only (review S3): a link that lasted
/// `link_stable` is rejoined at once when it drops (a kick by the AP is
/// steering, R4); one that dropped sooner backs off like a failed attempt,
/// so an AP that keeps sending us away does not get a tight loop.
async fn stay_connected(
    wifi: &mut impl WifiControl,
    ctrl_rx: &CtrlRx,
    mut ssid: String<32>,
    mut password: String<64>,
    last: &mut Option<Credentials>,
    link_stable: Duration,
) -> Option<WifiCmd> {
    let state_tx = STATE.sender();
    // Per request: a new `Connect` retries at the shortest interval again.
    let mut rejoin_fails: u32 = 0;
    loop {
        state_tx.send(NetStatus::Connecting);
        if let Err(e) = wifi.configure_station(ssid.as_str(), password.as_str()) {
            warn!("wifi configure error: {:?}", Brief(&e));
            state_tx.send(NetStatus::Disconnected);
            if let Some(next) = backoff_or_cmd(ctrl_rx, &mut rejoin_fails).await {
                return Some(next);
            }
            continue;
        }
        info!("wifi connecting to SSID={}", ssid.as_str());
        let timeout = Duration::from_millis(config::network::SSID_CONNECTION_TIMEOUT_MS);
        let associated = connect_with_settle(wifi, timeout).await;
        if !associated {
            state_tx.send(NetStatus::Disconnected);
        }
        if let Ok(next) = ctrl_rx.try_receive() {
            match next {
                WifiCmd::Connect {
                    ssid: next_ssid,
                    password: next_password,
                } if associated && next_ssid == ssid && next_password == password => {
                    // The domain asked for the network we just joined (the
                    // boot-time request raced the first attempt): keep it.
                    info!("wifi: repeated Connect ignored (already associated)");
                }
                WifiCmd::Connect {
                    ssid: next_ssid,
                    password: next_password,
                } => {
                    if associated {
                        wifi.disconnect().await;
                    }
                    *last = Some(Credentials {
                        ssid: next_ssid.clone(),
                        password: next_password.clone(),
                    });
                    ssid = next_ssid;
                    password = next_password;
                    rejoin_fails = 0;
                    continue;
                }
                WifiCmd::Enable => {}
                other @ (WifiCmd::Scan | WifiCmd::Disable) => return Some(other),
            }
        }
        if !associated {
            if let Some(next) = backoff_or_cmd(ctrl_rx, &mut rejoin_fails).await {
                return Some(next);
            }
            continue;
        }
        info!("wifi connected");
        let up_since = Instant::now();
        state_tx.send(NetStatus::WifiConnected);
        publish_link(wifi);
        loop {
            match serve_period(wifi, ctrl_rx).await {
                Served::Dropped => {
                    WIFI_LINK.sender().send(None);
                    warn!("wifi disconnected");
                    state_tx.send(NetStatus::Disconnected);
                    break;
                }
                Served::Period => publish_link(wifi),
                Served::Cmd(WifiCmd::Scan) => publish_scan(wifi).await,
                Served::Cmd(WifiCmd::Enable) => {}
                Served::Cmd(next @ (WifiCmd::Connect { .. } | WifiCmd::Disable)) => {
                    info!("wifi: leaving network");
                    wifi.disconnect().await;
                    WIFI_LINK.sender().send(None);
                    return Some(next);
                }
            }
        }
        if up_since.elapsed() >= link_stable {
            // A link that lasted: rejoin at once (a command first).
            rejoin_fails = 0;
            match ctrl_rx.try_receive() {
                Ok(WifiCmd::Enable) | Err(_) => {}
                Ok(next) => return Some(next),
            }
        } else if let Some(next) = backoff_or_cmd(ctrl_rx, &mut rejoin_fails).await {
            // Dropped right after joining: back off as after a failure.
            return Some(next);
        }
    }
}

/// What ended one period of the association in [`stay_connected`].
enum Served {
    /// The association dropped.
    Dropped,
    /// The period ended, still associated.
    Period,
    /// A command that needs the radio.
    Cmd(WifiCmd),
}

/// One period of [`WifiControl::serve_link`] (1 s) raced with the commands.
/// A command without effect here ([`WifiCmd::Enable`]) does not cancel it:
/// a roam or rekey in progress inside goes on.
async fn serve_period(wifi: &mut impl WifiControl, ctrl_rx: &CtrlRx) -> Served {
    let mut serve = pin!(wifi.serve_link(Duration::from_secs(1)));
    loop {
        match select(&mut serve, ctrl_rx.receive()).await {
            Either::First(true) => return Served::Dropped,
            Either::First(false) => return Served::Period,
            Either::Second(WifiCmd::Enable) => {}
            Either::Second(cmd) => return Served::Cmd(cmd),
        }
    }
}

/// Wait for `connect` to finish so a later scan cannot hit a busy radio
/// (esp-radio panics on IDF `ESP_ERR_WIFI_STATE`).
///
/// Do not drop this future early: a cancelled connect can leave the station
/// connecting. The settle timeout bounds how long a wedged radio is waited for
/// so the task can still serve [`WIFI_CTRL`].
async fn connect_with_settle(wifi: &mut impl WifiControl, timeout: Duration) -> bool {
    let settle = Duration::from_millis(config::network::WIFI_SETTLE_TIMEOUT_MS);
    let mut connect = pin!(wifi.connect());
    match select(&mut connect, Timer::after(timeout)).await {
        Either::First(Ok(())) => true,
        Either::First(Err(e)) => {
            warn!("wifi connect error: {:?}", Brief(&e));
            false
        }
        Either::Second(()) => {
            warn!("wifi connect timeout; waiting for radio to settle");
            match select(&mut connect, Timer::after(settle)).await {
                Either::First(Ok(())) => true,
                Either::First(Err(e)) => {
                    warn!("wifi connect error after timeout: {:?}", Brief(&e));
                    false
                }
                Either::Second(()) => {
                    error!("wifi connect wedged after settle timeout; radio unresponsive");
                    false
                }
            }
        }
    }
}

async fn backoff_or_cmd(ctrl_rx: &CtrlRx, fails: &mut u32) -> Option<WifiCmd> {
    let backoff = (config::network::RECONNECT_MIN_MS << (*fails).min(4))
        .min(config::network::RECONNECT_MAX_MS);
    match select(
        Timer::after(Duration::from_millis(backoff)),
        ctrl_rx.receive(),
    )
    .await
    {
        Either::First(()) => {
            *fails = fails.saturating_add(1);
            None
        }
        Either::Second(cmd) => Some(cmd),
    }
}

async fn publish_scan(wifi: &mut impl WifiControl) {
    info!("wifi scan requested");
    let mut found = ScanList::new();
    if let Err(e) = wifi.scan(&mut found).await {
        warn!("wifi scan error: {:?}", Brief(&e));
    }
    found.retain(|s| !s.ssid.is_empty());
    for s in &found {
        info!("wifi scan ssid='{}' rssi={}", s.ssid.as_str(), s.rssi);
    }
    WIFI_SCAN.signal(found);
}

fn publish_link(wifi: &mut impl WifiControl) {
    WIFI_LINK.sender().send(wifi.link_info());
}

/// DHCP configuration carrying the persisted hostname.
#[must_use]
pub fn dhcp_config_with_hostname() -> ConfigV4 {
    let mut dhcp = DhcpConfig::default();
    if let Some(host) = WIFI_HOSTNAME.sender().try_get()
        && !host.is_empty()
    {
        let mut hostname = heapless::String::<32>::new();
        let _ = hostname.push_str(host.as_str());
        dhcp.hostname = Some(hostname);
    }
    ConfigV4::Dhcp(dhcp)
}

/// Task waiting for link-up + IP; publishes [`NetStatus::Ready`].
#[embassy_executor::task]
pub async fn status_task(stack: Stack<'static>) {
    let sender = STATE.sender();
    loop {
        stack.wait_link_up().await;
        stack.wait_config_up().await;
        if let Some(cfg) = stack.config_v4() {
            info!("net ready: ip={}", cfg.address);
            sender.send(NetStatus::Ready);
            let oct = cfg.address.address().octets();
            crate::net::STA_IPV4.sender().send(Some(oct));
            let mac = match stack.hardware_address() {
                embassy_net::HardwareAddress::Ethernet(addr) => addr.0,
            };
            STA_NET.sender().send(Some(StaNet {
                ip: oct,
                prefix: cfg.address.prefix_len(),
                gateway: cfg.gateway.map(|g| g.octets()),
                dns: cfg.dns_servers.first().map(|d| d.octets()),
                mac,
            }));
        }
        stack.wait_link_down().await;
        warn!("net link down");
        sender.send(NetStatus::Disconnected);
        crate::net::STA_IPV4.sender().send(None);
        STA_NET.sender().send(None);
        crate::net::HTTP_OTA_ENABLE.sender().send(false);
    }
}

/// Apply live IPv4 configuration from [`NET_CONFIG_CTRL`].
#[embassy_executor::task]
pub async fn config_task(stack: Stack<'static>) {
    loop {
        let cfg = NET_CONFIG_CTRL.wait().await;
        let v4 = if cfg.dhcp {
            dhcp_config_with_hostname()
        } else {
            let mut static_cfg = StaticConfigV4 {
                address: Ipv4Cidr::new(
                    Ipv4Address::new(cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3]),
                    cfg.prefix_len,
                ),
                gateway: cfg
                    .gateway
                    .map(|g| Ipv4Address::new(g[0], g[1], g[2], g[3])),
                dns_servers: Default::default(),
            };
            if let Some(d) = cfg.dns {
                let _ = static_cfg
                    .dns_servers
                    .push(Ipv4Address::new(d[0], d[1], d[2], d[3]));
            }
            ConfigV4::Static(static_cfg)
        };
        stack.set_config_v4(v4);
        info!("net config applied: dhcp={}", cfg.dhcp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;
    use embassy_sync::channel::Channel;

    /// Counts started and finished `serve_link` periods (a roam inside
    /// takes `ms`).
    struct Roaming {
        started: Cell<u32>,
        finished: Cell<u32>,
        ms: u64,
    }

    impl WifiControl for Roaming {
        type Error = ();
        fn configure_station(&mut self, _: &str, _: &str) -> Result<(), ()> {
            Ok(())
        }
        async fn connect(&mut self) -> Result<(), ()> {
            Ok(())
        }
        async fn disconnect(&mut self) {}
        async fn wait_for_disconnect(&mut self) {
            core::future::pending::<()>().await;
        }
        async fn serve_link(&mut self, _period: Duration) -> bool {
            self.started.set(self.started.get() + 1);
            Timer::after_millis(self.ms).await;
            self.finished.set(self.finished.get() + 1);
            false
        }
        async fn scan(&mut self, _: &mut ScanList) -> Result<(), ()> {
            Ok(())
        }
        fn link_info(&mut self) -> Option<WifiLink> {
            None
        }
    }

    /// F1: `Enable` while associated changes nothing and must not cut the
    /// period (and a roam in it) short; a real command still ends it.
    #[test]
    fn enable_does_not_cancel_the_link_period() {
        static CH: Channel<CriticalSectionRawMutex, WifiCmd, WIFI_CTRL_DEPTH> = Channel::new();
        let rx = CH.receiver();
        let mut w = Roaming {
            started: Cell::new(0),
            finished: Cell::new(0),
            ms: 30,
        };
        let r = embassy_futures::block_on(async {
            let send = async {
                Timer::after_millis(5).await;
                CH.send(WifiCmd::Enable).await;
                core::future::pending::<()>().await;
            };
            match select(serve_period(&mut w, &rx), send).await {
                Either::First(s) => s,
                Either::Second(()) => unreachable!(),
            }
        });
        assert!(matches!(r, Served::Period));
        assert_eq!((w.started.get(), w.finished.get()), (1, 1));
        let r = embassy_futures::block_on(async {
            let send = async {
                Timer::after_millis(5).await;
                CH.send(WifiCmd::Disable).await;
                core::future::pending::<()>().await;
            };
            match select(serve_period(&mut w, &rx), send).await {
                Either::First(s) => s,
                Either::Second(()) => unreachable!(),
            }
        });
        assert!(matches!(r, Served::Cmd(WifiCmd::Disable)));
        assert_eq!((w.started.get(), w.finished.get()), (2, 1), "cancelled");
    }

    /// Every connect succeeds; every association drops after `link_ms`.
    struct Flaky {
        link_ms: u64,
        connects: heapless::Vec<Instant, 16>,
    }

    impl WifiControl for Flaky {
        type Error = ();
        fn configure_station(&mut self, _: &str, _: &str) -> Result<(), ()> {
            Ok(())
        }
        async fn connect(&mut self) -> Result<(), ()> {
            let _ = self.connects.push(Instant::now());
            Ok(())
        }
        async fn disconnect(&mut self) {}
        async fn wait_for_disconnect(&mut self) {}
        async fn serve_link(&mut self, _period: Duration) -> bool {
            Timer::after_millis(self.link_ms).await;
            true
        }
        async fn scan(&mut self, _: &mut ScanList) -> Result<(), ()> {
            Ok(())
        }
        fn link_info(&mut self) -> Option<WifiLink> {
            None
        }
    }

    /// Gaps (ms) between the drop of each association and the next connect.
    fn rejoin_gaps(link_ms: u64, run_ms: u64) -> heapless::Vec<u64, 16> {
        static CH: Channel<CriticalSectionRawMutex, WifiCmd, WIFI_CTRL_DEPTH> = Channel::new();
        let rx = CH.receiver();
        let mut w = Flaky {
            link_ms,
            connects: heapless::Vec::new(),
        };
        let mut last = None;
        let stable = Duration::from_millis(100);
        embassy_futures::block_on(async {
            let run = stay_connected(&mut w, &rx, String::new(), String::new(), &mut last, stable);
            let _ = select(run, Timer::after_millis(run_ms)).await;
        });
        w.connects
            .windows(2)
            .map(|p| (p[1] - p[0]).as_millis().saturating_sub(link_ms))
            .collect()
    }

    /// S3: a link that lasted is rejoined at once when it drops (no 500 ms
    /// pause first); R4: one that drops right after joining (an AP that
    /// keeps kicking) backs off, more each time.
    #[test]
    fn rejoin_at_once_after_a_lasting_link_backoff_after_short_ones() {
        let gaps = rejoin_gaps(150, 700);
        assert!(gaps.len() >= 3, "{gaps:?}");
        assert!(gaps.iter().all(|&g| g < 50), "immediate: {gaps:?}");
        let gaps = rejoin_gaps(5, 1700);
        assert!(gaps.len() >= 2, "{gaps:?}");
        let min = config::network::RECONNECT_MIN_MS;
        assert!(gaps[0] >= min - 20, "backoff: {gaps:?}");
        assert!(gaps[1] >= 2 * min - 20, "growing: {gaps:?}");
    }
}
