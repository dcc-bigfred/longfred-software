//! ESP32-C6 Wi-Fi driver for the shared station state machine
//! ([`longfred_app::net::wifi`]): esp-radio `WifiController` behind `WifiControl`.

use embassy_net::Runner;
use esp_radio::wifi::{
    AuthenticationMethod, Config as WifiConfig, Interface, PowerSaveMode, Protocol, Protocols,
    WifiController, WifiError, scan::ScanConfig, sta::StationConfig,
};
use log::warn;
pub use longfred_app::net::wifi::{
    ScanList, WifiControl, config_task, dhcp_config_with_hostname, run_connection, status_task,
};

use crate::config;
use crate::net::{SsidInfo, WifiLink};

/// embassy-net driver type provided by esp-radio (STA).
pub type NetDriver = Interface;

/// esp-radio station controller.
pub struct EspWifi {
    controller: WifiController<'static>,
}

impl EspWifi {
    #[must_use]
    pub const fn new(controller: WifiController<'static>) -> Self {
        Self { controller }
    }
}

impl WifiControl for EspWifi {
    type Error = WifiError;

    fn configure_station(&mut self, ssid: &str, password: &str) -> Result<(), WifiError> {
        let cfg = WifiConfig::Station(
            StationConfig::default()
                .with_ssid(ssid)
                .with_password(password.into()),
        );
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

    async fn connect(&mut self) -> Result<(), WifiError> {
        self.controller.connect_async().await.map(|_| ())
    }

    async fn disconnect(&mut self) {
        let _ = self.controller.disconnect_async().await;
    }

    async fn wait_for_disconnect(&mut self) {
        let _ = self.controller.wait_for_disconnect_async().await;
    }

    async fn scan(&mut self, out: &mut ScanList) -> Result<(), WifiError> {
        let found = self.controller.scan_async(&ScanConfig::default()).await?;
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
            bssid: [0; 6],
            channel: 0,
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
