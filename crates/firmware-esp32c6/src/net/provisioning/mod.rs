//! Soft-AP programming / pairing mode on ESP32-C6: esp-radio access point and
//! OTA slot writer; wizard, HTTP and DHCP come from
//! [`longfred_app::net::provisioning`].

pub mod ota;

use longfred_app::net::provisioning::{self as app_prov, http};
pub use longfred_app::net::provisioning::{ap_ssid_from_mac, exit_programming_mode};

use embassy_net::{Config as NetConfig, Ipv4Address, Stack, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};
use esp_hal::efuse::{self, InterfaceMacAddress};
use esp_radio::wifi::{
    AuthenticationMethod, Config as WifiConfig, ControllerConfig, Interface, WifiController,
    ap::AccessPointConfig,
};
use log::{error, info, warn};
use longfred_proto::persist::{PersistRecord, is_valid_ap_psk};
use static_cell::StaticCell;

use crate::config::{self, sizes};
use crate::storage::SharedFlash;
use crate::ui::i18n;

const AP_IP: Ipv4Address = app_prov::AP_IP;
const AP_PREFIX: u8 = config::network::AP_PREFIX;

static PROG_REC: StaticCell<Mutex<CriticalSectionRawMutex, PersistRecord>> = StaticCell::new();
static STA_REC: StaticCell<Mutex<CriticalSectionRawMutex, PersistRecord>> = StaticCell::new();

fn static_ap_config() -> NetConfig {
    NetConfig::ipv4_static(app_prov::static_ap_config())
}

/// Configure Soft-AP and return (controller, embassy-net interface).
///
/// `psk` is the persisted WPA2 passphrase (D23). An invalid one (corrupt NVS)
/// falls back to an open AP with a warning rather than leaving the handset
/// without a provisioning path.
///
/// Prefer calling with a fresh `WifiController`; on failure returns `None` after logging.
pub fn start_ap(
    wifi: esp_hal::peripherals::WIFI<'static>,
    psk: &str,
) -> Option<(WifiController<'static>, Interface)> {
    let mac = efuse::interface_mac_address(InterfaceMacAddress::AccessPoint);
    let mut mac_bytes = [0u8; 6];
    mac_bytes.copy_from_slice(mac.as_bytes());
    let ssid = ap_ssid_from_mac(&mac_bytes);
    info!("programming: Soft-AP SSID={}", ssid.as_str());

    let ap_cfg = AccessPointConfig::default().with_ssid(ssid.as_str());
    let ap_cfg = if is_valid_ap_psk(psk) {
        ap_cfg
            .with_auth_method(AuthenticationMethod::Wpa2Personal)
            .with_password(psk.into())
    } else {
        warn!("programming: no valid AP password in NVS, Soft-AP is OPEN");
        ap_cfg
    };
    let ctrl_cfg = ControllerConfig::default().with_initial_config(WifiConfig::AccessPoint(ap_cfg));

    match WifiController::new(wifi, ctrl_cfg) {
        Ok(controller) => {
            let iface = Interface::access_point();
            info!(
                "programming: Soft-AP started, static IP {}/{}",
                AP_IP, AP_PREFIX
            );
            Some((controller, iface))
        }
        Err(e) => {
            warn!("programming: Soft-AP start failed: {:?} — stub mode", e);
            None
        }
    }
}

/// Hold the Wi-Fi controller so Soft-AP stays up.
#[embassy_executor::task]
pub async fn ap_hold_task(controller: WifiController<'static>) {
    let _controller = controller;
    loop {
        Timer::after(Duration::from_secs(60)).await;
    }
}

/// Spawn Soft-AP stack + HTTP server. Returns `false` if AP could not be created
/// and no interface is available (caller should fall back or hang).
pub fn spawn_programming_net(
    spawner: &embassy_executor::Spawner,
    wifi: esp_hal::peripherals::WIFI<'static>,
    seed: u64,
    initial: PersistRecord,
    flash: &'static SharedFlash,
) -> bool {
    let mac = efuse::interface_mac_address(InterfaceMacAddress::AccessPoint);
    let mut mac_bytes = [0u8; 6];
    mac_bytes.copy_from_slice(mac.as_bytes());
    let ssid = ap_ssid_from_mac(&mac_bytes);
    i18n::set_language(initial.language);

    let psk = initial.ap_psk.clone();
    let Some((controller, iface)) = start_ap(wifi, psk.as_str()) else {
        error!("programming: no Soft-AP interface");
        return false;
    };

    static RESOURCES: StaticCell<StackResources<{ sizes::PROG_NET_SOCKETS }>> = StaticCell::new();
    let resources = RESOURCES.init(StackResources::new());
    let (stack, runner) = embassy_net::new(iface, static_ap_config(), resources, seed);

    let rec = PROG_REC.init(Mutex::new(initial));

    crate::spawn_or_reset!(spawner, ap_hold_task(controller), "ap-hold");
    crate::spawn_or_reset!(spawner, crate::net::wifi::net_task(runner), "prog-net");
    crate::spawn_or_reset!(spawner, http_ap_task(stack, rec, flash), "prog-http");
    crate::spawn_or_reset!(spawner, app_prov::dhcp_task(stack), "prog-dhcp");
    crate::spawn_or_reset!(spawner, app_prov::pairing_ui_task(ssid, psk), "prog-ui");
    crate::spawn_or_warn!(spawner, app_prov::sync_persist_task(rec), "prog-persist");

    true
}

/// Used by HTTP server / tests: re-export stack type.
pub type ProgStack = Stack<'static>;

/// STA HTTP OTA + mDNS announce (gated by [`crate::net::HTTP_OTA_ENABLE`]).
pub fn spawn_sta_http(
    spawner: &embassy_executor::Spawner,
    stack: Stack<'static>,
    initial: PersistRecord,
    flash: &'static SharedFlash,
) {
    let rec = STA_REC.init(Mutex::new(initial));
    crate::spawn_or_reset!(spawner, http_sta_task(stack, rec, flash), "sta-http");
    crate::spawn_or_warn!(spawner, app_prov::sync_persist_task(rec), "sta-persist");
    crate::spawn_or_warn!(
        spawner,
        crate::net::mdns::ota_announce_task(stack),
        "ota-mdns"
    );
}

/// OTA slot writer behind the shared HTTP server.
struct EspOta(&'static SharedFlash);

impl http::FirmwareSink for EspOta {
    async fn flash_from_socket(
        &mut self,
        sock: &mut embassy_net::tcp::TcpSocket<'_>,
        already: &[u8],
        content_len: usize,
    ) -> Result<(), &'static str> {
        let mut g = self.0.lock().await;
        ota::flash_from_socket(&mut g, sock, already, content_len).await
    }
}

#[embassy_executor::task]
async fn http_ap_task(
    stack: Stack<'static>,
    rec: &'static Mutex<CriticalSectionRawMutex, PersistRecord>,
    flash: &'static SharedFlash,
) {
    http::serve_ap(stack, rec, &mut EspOta(flash)).await;
}

#[embassy_executor::task]
async fn http_sta_task(
    stack: Stack<'static>,
    rec: &'static Mutex<CriticalSectionRawMutex, PersistRecord>,
    flash: &'static SharedFlash,
) {
    http::serve_sta(stack, rec, &mut EspOta(flash)).await;
}
