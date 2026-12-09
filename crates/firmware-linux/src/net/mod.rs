//! The IP side: one `embassy-net` stack over a bridge device.
//!
//! The link follows [`wifi::FakeWifi`]. On the other end is [`passt`] and
//! the mDNS relay, or nothing: without them the frames the stack transmits
//! are dropped and the handset never gets an address.
//!
//! Programming mode has no Wi-Fi: the same stack has a fixed address and an
//! open link, and `passt` hands a loopback port of the host to the settings
//! page of the handset.

mod mdns;
mod passt;
pub mod wifi;

use std::path::Path;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};

use embassy_executor::Spawner;
use embassy_net::{Ipv4Address, Ipv4Cidr, Runner, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};
use longfred_80211::net::{MTU, NetBridge, NetDevice};
use longfred_app::config::sizes::NET_SOCKETS;
use longfred_app::net::provisioning::{self as prov, http};
use longfred_app::net::wifi::dhcp_config_with_hostname;
use longfred_app::net::{HTTP_OTA_ENABLE, SERVER, ServerEndpoint, sta_ipv4};
use longfred_app::spawn_or_reset;
use longfred_proto::persist::PersistRecord;
use static_cell::StaticCell;

pub use passt::{HOST_IP, StartError, stop as stop_uplink};

/// Where the settings page of programming mode is, once `passt` forwards it.
/// The window title shows it.
pub static PROG_URL: OnceLock<String> = OnceLock::new();

/// Frames in flight in each direction.
const QUEUE: usize = 8;

/// Locally administered unicast MAC of the emulated station.
const MAC: [u8; 6] = [0x02, 0x4C, 0x46, 0x00, 0x00, 0x01];

pub static BRIDGE: NetBridge<QUEUE, QUEUE> = NetBridge::new();

type Device = NetDevice<'static, QUEUE, QUEUE>;

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Device>) -> ! {
    runner.run().await
}

/// Frames queued for `passt` before the next ones are dropped, as a full
/// transmit ring would.
const UPLINK_QUEUE: usize = 64;

/// What the uplink is for.
#[derive(Clone, Copy, Debug)]
pub enum UplinkMode {
    /// Station: the outside world, and mDNS to find command stations.
    Station,
    /// Programming mode: only this host port, to the settings page.
    Programming { port: u16 },
}

/// What is on the far side of the stack's transmit queue.
#[derive(Default)]
pub struct Uplink {
    to_passt: Option<SyncSender<Vec<u8>>>,
    mdns: Option<mdns::Relay>,
}

impl Uplink {
    /// `passt` (the given binary or the one in `PATH`) and, for a station,
    /// the mDNS relay.
    pub fn start(binary: Option<&Path>, mode: UplinkMode) -> Result<Self, passt::StartError> {
        let forward = match mode {
            UplinkMode::Station => None,
            UplinkMode::Programming { port } => Some(port),
        };
        let stream = passt::start(binary, forward)?;
        let mut writer = stream
            .try_clone()
            .map_err(|e| passt::StartError::Failed(format!("passt socket: {e}")))?;
        let (tx, rx) = sync_channel::<Vec<u8>>(UPLINK_QUEUE);
        std::thread::spawn(move || {
            while let Ok(frame) = rx.recv() {
                if let Err(e) = passt::write_frame(&mut writer, &frame) {
                    if !passt::stopping() {
                        log::warn!("network: passt write: {e}");
                    }
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            let mut buf = [0u8; MTU];
            let mut from = &stream;
            loop {
                match passt::read_frame(&mut from, &mut buf) {
                    Ok(Some(passt::Frame::Data(n))) => {
                        // A full queue drops the frame, like a full ring.
                        let _ = BRIDGE.deliver(&buf[..n]);
                    }
                    Ok(Some(passt::Frame::TooLong(n))) => {
                        log::warn!("network: dropped a frame of {n} bytes from passt");
                    }
                    Ok(None) => break,
                    Err(e) => {
                        if !passt::stopping() {
                            log::warn!("network: passt read: {e}");
                        }
                        break;
                    }
                }
            }
            // A reset or a quit stops it on purpose; anything else is news.
            if !passt::stopping() {
                log::error!("network: passt has ended; there is no network until the next start");
            }
        });
        let mdns = match mode {
            UplinkMode::Station => start_relay(),
            UplinkMode::Programming { .. } => None,
        };
        Ok(Self {
            to_passt: Some(tx),
            mdns,
        })
    }

    /// Like [`Uplink::start`], but a failure is a warning and the result is
    /// an uplink that goes nowhere.
    pub fn start_or_none(binary: Option<&Path>, mode: UplinkMode) -> Self {
        Self::start(binary, mode).unwrap_or_else(|e| {
            log::warn!(
                "network: {e}; running without a network (install passt, or give its path with --passt)"
            );
            Self::default()
        })
    }
}

fn start_relay() -> Option<mdns::Relay> {
    match mdns::Relay::multicast() {
        Ok(relay) => match relay.listen(|frame| {
            let _ = BRIDGE.deliver(frame);
        }) {
            Ok(()) => Some(relay),
            Err(e) => {
                log::warn!("mdns: {e}; servers will not be found by name");
                None
            }
        },
        Err(e) => {
            log::warn!("mdns: {e}; servers will not be found by name");
            None
        }
    }
}

/// Sends what the stack transmits to where it goes.
#[embassy_executor::task]
async fn tx_task(uplink: Uplink) -> ! {
    loop {
        let frame = BRIDGE.next_tx().await;
        if let Some(dns) = mdns::query_payload(&frame) {
            if let Some(relay) = &uplink.mdns {
                relay.send(dns);
            }
        } else if let Some(tx) = &uplink.to_passt {
            let _ = tx.try_send(frame.to_vec());
        }
    }
}

/// How long the app is given to select the server it saved.
const SAVED_SERVER_GRACE: Duration = Duration::from_secs(1);

/// Select `server` once the stack has an address, as the user would from
/// the list the mDNS task fills in.
#[embassy_executor::task]
async fn server_task(server: ServerEndpoint) {
    while sta_ipv4().is_none() {
        Timer::after(Duration::from_millis(200)).await;
    }
    // The app selects its saved server when the network comes up. Give it
    // a moment, then do not select what is selected: the session would
    // connect twice.
    Timer::after(SAVED_SERVER_GRACE).await;
    if let Some(Some(current)) = SERVER.try_get()
        && current.ip == server.ip
        && current.port == server.port
    {
        log::info!("server: --server is already the selected one");
        return;
    }
    log::info!(
        "server: selecting {}.{}.{}.{}:{} ({:?}) from --server",
        server.ip[0],
        server.ip[1],
        server.ip[2],
        server.ip[3],
        server.port,
        server.protocol
    );
    SERVER.sender().send(Some(server));
}

/// OTA over HTTP needs the flash writer of the chip; the menu entry works
/// and nothing listens.
#[embassy_executor::task]
async fn ota_task() {
    note_ota().await;
}

const OTA_NOTE: &str = "OTA over HTTP was switched on in the menu; it is not emulated";

async fn note_ota() {
    let Some(mut enabled) = HTTP_OTA_ENABLE.receiver() else {
        return;
    };
    loop {
        if enabled.changed().await {
            log::info!("{OTA_NOTE}");
        }
    }
}

#[embassy_executor::task]
async fn wifi_task(wifi: &'static mut wifi::FakeWifi) -> ! {
    longfred_app::net::wifi::run_connection(wifi).await
}

/// Station mode, as on the ESP boards: Wi-Fi state machine, stack, and the
/// network tasks of `longfred-app`.
pub fn spawn_station(
    spawner: Spawner,
    seed: u64,
    wifi: wifi::FakeWifi,
    uplink: Uplink,
    server: Option<ServerEndpoint>,
) {
    static WIFI: StaticCell<wifi::FakeWifi> = StaticCell::new();
    static RESOURCES: StaticCell<StackResources<NET_SOCKETS>> = StaticCell::new();

    BRIDGE.set_mac(MAC);
    let mut config = embassy_net::Config::default();
    config.ipv4 = dhcp_config_with_hostname();
    let (stack, runner) = embassy_net::new(
        BRIDGE.device(),
        config,
        RESOURCES.init(StackResources::new()),
        seed,
    );
    spawn_or_reset!(spawner, wifi_task(WIFI.init(wifi)), "wifi");
    spawn_or_reset!(spawner, net_task(runner), "net");
    spawn_or_reset!(spawner, tx_task(uplink), "net-tx");
    spawn_or_reset!(spawner, ota_task(), "ota-note");
    if let Some(server) = server {
        spawn_or_reset!(spawner, server_task(server), "server");
    }
    spawn_or_reset!(
        spawner,
        longfred_app::net::wifi::status_task(stack),
        "net-status"
    );
    spawn_or_reset!(
        spawner,
        longfred_app::net::wifi::config_task(stack),
        "net-config"
    );
    spawn_or_reset!(spawner, longfred_app::net::session::task(stack), "session");
    spawn_or_reset!(
        spawner,
        longfred_app::net::handset_http::task(stack),
        "pairing-http"
    );
    spawn_or_reset!(spawner, longfred_app::net::mdns::task(stack, ""), "mdns");
    spawn_or_reset!(spawner, longfred_app::net::ping::task(stack), "ping");
}

/// First port tried for the settings page, and how many follow it.
const PROG_PORT: u16 = 8080;
const PROG_PORT_TRIES: u16 = 20;

fn port_is_free(port: u16) -> bool {
    // A listener on every address of the host takes this one as well.
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// Start `passt` with a loopback port of the host forwarded to the settings
/// page: the requested one, or the first free one from 8080.
///
/// `Err` is a request that cannot be met (the port asked for is taken) and
/// ends the program. `Ok(None)` is no `passt`, or no port to be had: a
/// warning has been given and the handset's own screen still works.
///
/// A free port can be taken between the check and `passt` binding it, so a
/// refusal by `passt` moves on to the next port too.
pub fn start_programming(
    binary: Option<&Path>,
    requested: Option<u16>,
) -> Result<Option<(Uplink, u16)>, String> {
    let ports: Vec<u16> = match requested {
        Some(port) => vec![port],
        None => (PROG_PORT..PROG_PORT + PROG_PORT_TRIES).collect(),
    };
    for port in ports {
        if !port_is_free(port) {
            if requested.is_some() {
                return Err(format!("port {port} (--prog-port) is in use"));
            }
            continue;
        }
        match Uplink::start(binary, UplinkMode::Programming { port }) {
            Ok(uplink) => {
                std::thread::spawn(move || announce_page(port));
                return Ok(Some((uplink, port)));
            }
            Err(StartError::Failed(e)) => {
                // `passt` leaves the port as it found it. Still free: the
                // port was not what it failed on, and the next one would
                // fail the same way.
                if port_is_free(port) {
                    let reason = format!("passt failed: {e}");
                    if requested.is_some() {
                        return Err(reason);
                    }
                    log::warn!("programming mode: {reason}; the settings page is not available");
                    return Ok(None);
                }
                if requested.is_some() {
                    return Err(format!("port {port} (--prog-port): {e}"));
                }
                log::debug!("programming mode: port {port} was taken meanwhile: {e}");
            }
            Err(e @ StartError::Missing(_)) => {
                log::warn!(
                    "programming mode: {e}; the settings page is not available (install passt, or give its path with --passt)"
                );
                return Ok(None);
            }
        }
    }
    log::warn!(
        "programming mode: no free port from {PROG_PORT}; the settings page is not available (try --prog-port)"
    );
    Ok(None)
}

/// How long the settings page may take to answer after the start.
const PAGE_START: std::time::Duration = std::time::Duration::from_secs(10);

/// Tell the user where the settings page is, once it is there: `passt` takes
/// connections before the handset's stack listens, and those are refused.
fn announce_page(port: u16) {
    let url = format!("http://127.0.0.1:{port}/");
    let end = std::time::Instant::now() + PAGE_START;
    while !page_answers(port) {
        if std::time::Instant::now() >= end {
            log::warn!("programming mode: the settings page at {url} does not answer");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    log::info!("programming mode: {url}");
    let _ = PROG_URL.set(url);
}

fn page_answers(port: u16) -> bool {
    use std::io::{Read, Write};
    let ask = || {
        let mut page = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
        page.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
        page.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut answer = Vec::new();
        // To the end, so the page is done with this connection.
        page.read_to_end(&mut answer)?;
        std::io::Result::Ok(answer.starts_with(b"HTTP/"))
    };
    ask().unwrap_or(false)
}

/// Connections the settings page takes at once. One serves one request at a
/// time and listens only while it is idle, so a browser that opens several
/// connections, or holds one idle, needs more than one.
const HTTP_TASKS: usize = 4;

/// Sockets of the programming-mode stack: one per page task, and a spare for
/// the stack's own use.
const PROG_SOCKETS: usize = HTTP_TASKS + 2;

/// One listener of the settings page.
#[embassy_executor::task(pool_size = HTTP_TASKS)]
async fn http_task(
    stack: embassy_net::Stack<'static>,
    rec: &'static Mutex<CriticalSectionRawMutex, PersistRecord>,
) {
    http::serve_ap(stack, rec, &mut http::NoFirmwareUpdate).await;
}

/// Programming mode, as `spawn_programming_net` of the ESP image has it, but
/// the stack has a fixed address on an open link, and the way in is a port
/// of the host's loopback. No station tasks, no DHCP server, no domain.
pub fn spawn_programming(spawner: Spawner, seed: u64, record: PersistRecord, uplink: Uplink) {
    static RESOURCES: StaticCell<StackResources<PROG_SOCKETS>> = StaticCell::new();
    static RECORD: StaticCell<Mutex<CriticalSectionRawMutex, PersistRecord>> = StaticCell::new();

    longfred_app::ui::i18n::set_language(record.language);
    let ssid = prov::ap_ssid_from_uuid(&record.device.uuid);
    let psk = record.ap_psk.clone();
    BRIDGE.set_mac(MAC);
    let config = embassy_net::Config::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(Ipv4Address::from_octets(passt::GUEST_IP), 24),
        gateway: Some(Ipv4Address::from_octets(HOST_IP)),
        dns_servers: heapless::Vec::new(),
    });
    let (stack, runner) = embassy_net::new(
        BRIDGE.device(),
        config,
        RESOURCES.init(StackResources::new()),
        seed,
    );
    let record = RECORD.init(Mutex::new(record));
    // There is no radio to join: the link is up.
    BRIDGE.set_link(true);
    spawn_or_reset!(spawner, net_task(runner), "prog-net");
    spawn_or_reset!(spawner, tx_task(uplink), "prog-tx");
    for _ in 0..HTTP_TASKS {
        spawn_or_reset!(spawner, http_task(stack, record), "prog-http");
    }
    spawn_or_reset!(spawner, prov::pairing_ui_task(ssid, psk), "prog-ui");
    spawn_or_reset!(spawner, prov::sync_persist_task(record), "prog-persist");
}

#[cfg(test)]
mod tests {
    use embassy_futures::block_on;
    use embassy_futures::select::select;
    use longfred_app::net::set_http_ota_enabled;

    use super::*;
    use crate::tests::{capture_logs, logged, serial};

    #[test]
    fn switching_ota_on_leaves_a_note_and_switching_it_off_does_not() {
        let _turn = serial();
        capture_logs();
        let before = logged(OTA_NOTE);
        block_on(select(note_ota(), async {
            set_http_ota_enabled(true);
            Timer::after(Duration::from_millis(100)).await;
            set_http_ota_enabled(false);
            Timer::after(Duration::from_millis(100)).await;
        }));
        assert_eq!(logged(OTA_NOTE), before + 1);
    }
}
