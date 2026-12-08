//! Soft-AP programming mode shared by the boards (plan v1b D23, §11.1):
//! OLED wizard (SSID, password, join QR, page URL), HTTP provisioning
//! ([`http`]), DHCP server, leaving programming mode. The chip crate starts
//! the access point itself (ESP32-C6: esp-radio; LPC55: AIC8800 Soft-AP) and
//! spawns these tasks on the AP network stack.

pub mod http;

use crate::brief::Brief;
use embassy_futures::select::{Either, select};
use embassy_net::{Ipv4Address, Ipv4Cidr, Stack, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};
use heapless::String;
use log::{info, warn};
use longfred_proto::persist::{AP_PSK_LEN, HandsetUuid, PersistRecord};
use longfred_ui::qr::{QrView, wifi_join_payload};

use crate::board;
use crate::config;
use crate::input::{INPUT_CHANNEL, InputEvent, NavDir};
use crate::storage::{PERSIST_LOADED, STORAGE_ACK, STORAGE_CTRL, StorageCmd};
use crate::ui::UI_VIEW;
use crate::ui::i18n;
use crate::ui::view::{GridView, UiView};

const SSID_PREFIX: &str = "longfred_prog_";

/// Soft-AP address (`config::network::AP_IP`).
pub const AP_IP: Ipv4Address = Ipv4Address::new(
    config::network::AP_IP[0],
    config::network::AP_IP[1],
    config::network::AP_IP[2],
    config::network::AP_IP[3],
);

/// Static IPv4 configuration of the Soft-AP interface.
#[must_use]
pub fn static_ap_config() -> StaticConfigV4 {
    StaticConfigV4 {
        address: Ipv4Cidr::new(AP_IP, config::network::AP_PREFIX),
        gateway: Some(AP_IP),
        dns_servers: Default::default(),
    }
}

/// SSID `longfred_prog_XXXXXX` from the start of the UUID (v1b: the dongle, and
/// so its MAC, may change; the UUID stays).
#[must_use]
pub fn ap_ssid_from_uuid(uuid: &HandsetUuid) -> String<32> {
    let b = uuid.as_bytes();
    ap_ssid_from_mac(&[0, 0, 0, b[0], b[1], b[2]])
}

/// Build Soft-AP SSID `longfred_prog_XXXXXX` from the last 3 MAC octets (hex).
pub fn ap_ssid_from_mac(mac: &[u8; 6]) -> String<32> {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut s = String::<32>::new();
    let _ = s.push_str(SSID_PREFIX);
    for &b in &mac[3..6] {
        let _ = s.push(HEX[(b >> 4) as usize] as char);
        let _ = s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// Wizard pages: SSID + password text → join QR (128×64 only) → page URL.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PairingPage {
    Ask,
    Join,
    Url,
}

impl PairingPage {
    const fn next(self, qr_ok: bool) -> Self {
        match self {
            Self::Ask if qr_ok => Self::Join,
            Self::Ask | Self::Join | Self::Url => Self::Url,
        }
    }

    /// `None` on the first page: Left there leaves programming mode.
    const fn prev(self, qr_ok: bool) -> Option<Self> {
        match self {
            Self::Ask => None,
            Self::Join => Some(Self::Ask),
            Self::Url if qr_ok => Some(Self::Join),
            Self::Url => Some(Self::Ask),
        }
    }
}

/// Soft-AP credentials shown by the wizard.
struct ApCredentials {
    ssid: String<32>,
    psk: String<AP_PSK_LEN>,
}

fn ask_grid(ap: &ApCredentials) -> GridView {
    let tr = i18n::tr();
    let mut grid = GridView::new();
    grid.set(0, ap.ssid.as_str(), false);
    if !ap.psk.is_empty() {
        let mut line: String<32> = String::new();
        let _ = line.push_str(tr.msg_prog_password);
        let _ = line.push(' ');
        let _ = line.push_str(ap.psk.as_str());
        grid.set(1, line.as_str(), false);
    }
    grid.set(2, tr.msg_prog_connected, false);
    grid.set(5, tr.hint_prog_ask, false);
    grid
}

fn join_qr(ap: &ApCredentials) -> UiView {
    let tr = i18n::tr();
    let payload = wifi_join_payload(ap.ssid.as_str(), ap.psk.as_str()).unwrap_or_default();
    UiView::Qr(QrView::new(
        payload.as_str(),
        &[tr.msg_prog_scan, "", tr.msg_prog_password, ap.psk.as_str()],
    ))
}

fn url_grid(ssid: &str) -> GridView {
    let mut grid = GridView::new();
    grid.set(0, ssid, false);
    grid.set(2, config::network::PAIRING_HTTP_URL, false);
    grid.set(5, i18n::tr().hint_prog_back, false);
    grid
}

fn publish_pairing_page(page: PairingPage, ap: &ApCredentials, qr_ok: bool) {
    let view = match page {
        PairingPage::Ask => UiView::Grid(ask_grid(ap)),
        PairingPage::Join => join_qr(ap),
        PairingPage::Url if qr_ok => UiView::PairingQr,
        PairingPage::Url => UiView::Grid(url_grid(ap.ssid.as_str())),
    };
    UI_VIEW.sender().send(view);
}

/// OLED wizard + LED pairing; Stop / left-on-ask exits Soft-AP.
#[embassy_executor::task]
pub async fn pairing_ui_task(ssid: String<32>, psk: String<AP_PSK_LEN>) {
    let ap = ApCredentials { ssid, psk };
    let desc = board::platform::variant();
    let has_display = desc.has_oled();
    let qr_ok = desc.display.is_some_and(|d| d.height > 32);
    let mut page = PairingPage::Ask;

    if has_display {
        publish_pairing_page(page, &ap, qr_ok);
        info!("programming: display shows pairing wizard");
    } else {
        info!("programming: pairing active (no display)");
    }

    let rx = INPUT_CHANNEL.receiver();
    let mut was_busy = false;
    loop {
        match select(rx.receive(), Timer::after(Duration::from_millis(250))).await {
            Either::First(ev) => match ev {
                InputEvent::Stop | InputEvent::EStop => {
                    info!("programming: cancel via Stop/EStop");
                    exit_programming_mode(50).await;
                }
                InputEvent::Nav(NavDir::Left) => match page.prev(qr_ok) {
                    None => {
                        info!("programming: cancel via left");
                        exit_programming_mode(50).await;
                    }
                    Some(prev) => {
                        page = prev;
                        if has_display {
                            publish_pairing_page(page, &ap, qr_ok);
                        }
                    }
                },
                InputEvent::Nav(NavDir::Right) if page != PairingPage::Url => {
                    page = page.next(qr_ok);
                    if has_display {
                        publish_pairing_page(page, &ap, qr_ok);
                    }
                }
                _ => {}
            },
            Either::Second(()) => {
                let busy = crate::net::http_ota_busy();
                if was_busy && !busy && has_display {
                    publish_pairing_page(page, &ap, qr_ok);
                }
                was_busy = busy;
            }
        }
    }
}

#[embassy_executor::task]
pub async fn sync_persist_task(rec: &'static Mutex<CriticalSectionRawMutex, PersistRecord>) {
    let Some(mut rx) = PERSIST_LOADED.receiver() else {
        warn!("programming: persist watch has no free receiver");
        return;
    };
    loop {
        let updated = rx.changed().await;
        let mut guard = rec.lock().await;
        *guard = updated;
    }
}

/// Clear programming flag, ack storage, then reboot after `delay_ms`.
pub async fn exit_programming_mode(delay_ms: u64) -> ! {
    let tx = STORAGE_CTRL.sender();
    let _ = tx.try_send(StorageCmd::SetProgrammingMode(false));
    if !STORAGE_ACK.wait().await {
        warn!("programming: persist failed — resetting anyway");
    }
    Timer::after(Duration::from_millis(delay_ms)).await;
    crate::system::reset(crate::system::ResetReason::ProgrammingMode);
}

#[embassy_executor::task]
pub async fn dhcp_task(stack: Stack<'static>) {
    use esp_hal_dhcp_server::simple_leaser::SimpleDhcpLeaser;
    use esp_hal_dhcp_server::structs::DhcpServerConfig;
    use esp_hal_dhcp_server::{Ipv4Addr, run_dhcp_server};

    let ip = Ipv4Addr::new(
        config::network::AP_IP[0],
        config::network::AP_IP[1],
        config::network::AP_IP[2],
        config::network::AP_IP[3],
    );
    let gw = [ip];
    let dns = [ip];
    let dhcp_config = DhcpServerConfig {
        ip,
        lease_time: Duration::from_secs(3600),
        gateways: &gw,
        subnet: Some(Ipv4Addr::new(255, 255, 255, 0)),
        dns: &dns,
        use_captive_portal: false,
    };
    let mut leaser = SimpleDhcpLeaser {
        start: Ipv4Addr::new(
            config::network::AP_DHCP_START[0],
            config::network::AP_DHCP_START[1],
            config::network::AP_DHCP_START[2],
            config::network::AP_DHCP_START[3],
        ),
        end: Ipv4Addr::new(
            config::network::AP_DHCP_END[0],
            config::network::AP_DHCP_END[1],
            config::network::AP_DHCP_END[2],
            config::network::AP_DHCP_END[3],
        ),
        leases: Default::default(),
    };
    info!(
        "programming: DHCP pool {}.{}.{}.{}-{}.{}.{}.{}",
        config::network::AP_DHCP_START[0],
        config::network::AP_DHCP_START[1],
        config::network::AP_DHCP_START[2],
        config::network::AP_DHCP_START[3],
        config::network::AP_DHCP_END[0],
        config::network::AP_DHCP_END[1],
        config::network::AP_DHCP_END[2],
        config::network::AP_DHCP_END[3],
    );
    if let Err(e) = run_dhcp_server(stack, dhcp_config, &mut leaser).await {
        warn!("programming: DHCP server failed: {:?}", Brief(&e));
        loop {
            Timer::after(Duration::from_secs(60)).await;
        }
    }
}
