//! Wi-Fi as a single access point: scan, join, drop.
//!
//! The one network is WPA2 and takes one passphrase. A join with another
//! name or passphrase fails the way a handshake failure does, after the
//! association time, so the UI shows what it shows on the handset.

use embassy_time::{Duration, Timer};
use longfred_app::net::wifi::{ScanList, WifiControl};
use longfred_proto::network::{SsidInfo, WifiLink};

use super::BRIDGE;

/// Time a scan and an association take on the radio, roughly.
const SCAN_TIME: Duration = Duration::from_millis(1500);
const JOIN_TIME: Duration = Duration::from_millis(1200);

const RSSI: i8 = -48;
const CHANNEL: u8 = 6;
const BSSID: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];

#[derive(Debug)]
pub enum JoinError {
    /// The network is not in range.
    NotFound,
    /// The passphrase does not match.
    BadPassphrase,
}

pub struct FakeWifi {
    ssid: String,
    psk: String,
    /// What `configure_station` was given.
    wanted: Option<(String, String)>,
    joined: bool,
}

impl FakeWifi {
    pub fn new(ssid: String, psk: String) -> Self {
        Self {
            ssid,
            psk,
            wanted: None,
            joined: false,
        }
    }

    fn leave(&mut self) {
        self.joined = false;
        BRIDGE.set_link(false);
    }
}

impl WifiControl for FakeWifi {
    type Error = JoinError;

    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), JoinError> {
        self.wanted = Some((ssid.into(), password.into()));
        Ok(())
    }

    async fn connect(&mut self) -> Result<(), JoinError> {
        // A new association starts from none: a failed join must not leave
        // the previous link up.
        self.leave();
        Timer::after(JOIN_TIME).await;
        match &self.wanted {
            Some((ssid, _)) if *ssid != self.ssid => Err(JoinError::NotFound),
            Some((_, psk)) if *psk != self.psk => Err(JoinError::BadPassphrase),
            Some(_) => {
                self.joined = true;
                BRIDGE.set_link(true);
                Ok(())
            }
            None => Err(JoinError::NotFound),
        }
    }

    async fn disconnect(&mut self) {
        self.leave();
    }

    /// The access point never drops the station by itself.
    async fn wait_for_disconnect(&mut self) {
        core::future::pending::<()>().await;
    }

    async fn scan(&mut self, out: &mut ScanList) -> Result<(), JoinError> {
        Timer::after(SCAN_TIME).await;
        let mut ssid = heapless::String::new();
        let _ = ssid.push_str(&self.ssid);
        let _ = out.push(SsidInfo {
            ssid,
            rssi: RSSI,
            open: false,
        });
        Ok(())
    }

    fn link_info(&mut self) -> Option<WifiLink> {
        if !self.joined {
            return None;
        }
        let mut ssid = heapless::String::new();
        let _ = ssid.push_str(&self.ssid);
        Some(WifiLink {
            ssid,
            rssi: RSSI,
            bssid: BSSID,
            channel: CHANNEL,
        })
    }
}

#[cfg(test)]
mod tests {
    use core::task::{Context, Waker};

    use embassy_futures::block_on;
    use embassy_futures::select::select;
    use embassy_net::driver::{Driver, LinkState};
    use embassy_time::with_timeout;
    use longfred_app::net::wifi::run_connection;
    use longfred_app::net::{WIFI_CTRL, WifiCmd};

    use super::*;
    use crate::tests::serial;

    fn link_up() -> bool {
        let mut device = BRIDGE.device();
        device.link_state(&mut Context::from_waker(Waker::noop())) == LinkState::Up
    }

    async fn until(up: bool) {
        while link_up() != up {
            Timer::after(Duration::from_millis(20)).await;
        }
    }

    fn connect(ssid: &str, psk: &str) -> WifiCmd {
        WifiCmd::Connect {
            ssid: ssid.try_into().unwrap_or_default(),
            password: psk.try_into().unwrap_or_default(),
        }
    }

    /// Drive the real connection state machine over `FakeWifi`.
    fn scenario(script: impl AsyncFnOnce()) {
        let _turn = serial();
        let wifi = FakeWifi::new("test".into(), "12345678".into());
        BRIDGE.set_link(false);
        let outcome = block_on(select(run_connection(wifi), async {
            with_timeout(Duration::from_secs(30), script()).await
        }));
        assert!(matches!(
            outcome,
            embassy_futures::select::Either::Second(Ok(()))
        ));
    }

    #[test]
    fn the_link_follows_the_join_and_disable_drops_it() {
        scenario(async || {
            WIFI_CTRL.send(connect("test", "12345678")).await;
            until(true).await;
            WIFI_CTRL.send(WifiCmd::Disable).await;
            until(false).await;
            // Enable rejoins the network that was last asked for.
            WIFI_CTRL.send(WifiCmd::Enable).await;
            until(true).await;
        });
    }

    #[test]
    fn a_failed_join_to_new_credentials_leaves_no_link() {
        // The driver alone: the state machine of the app disconnects first,
        // and this must not depend on it.
        let _turn = serial();
        let mut wifi = FakeWifi::new("test".into(), "12345678".into());
        BRIDGE.set_link(false);
        assert!(wifi.configure_station("test", "12345678").is_ok());
        assert!(block_on(wifi.connect()).is_ok());
        assert!(link_up());
        assert!(wifi.link_info().is_some());
        assert!(wifi.configure_station("test", "wrong-passphrase").is_ok());
        assert!(matches!(
            block_on(wifi.connect()),
            Err(JoinError::BadPassphrase)
        ));
        assert!(!link_up());
        assert!(wifi.link_info().is_none());
    }
}
