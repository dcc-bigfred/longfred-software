//! Network / session status types shared by firmware and the host-testable UI.

use serde::Serialize;

use crate::command::Protocol;

/// Network connection status published to UI / logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetStatus {
    Disconnected,
    Connecting,
    WifiConnected,
    /// Stack has an IPv4 address (DHCP complete).
    Ready,
}

/// Selected command-station endpoint (address + port + protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerEndpoint {
    pub ip: [u8; 4],
    pub port: u16,
    pub protocol: Protocol,
}

/// Command-station session connection status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Disconnected,
    Connecting,
    Connected,
}

/// One Wi-Fi scan result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsidInfo {
    pub ssid: heapless::String<32>,
    pub rssi: i8,
    pub open: bool,
}

/// STA IPv4 config + MAC (Diagnostics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaNet {
    pub ip: [u8; 4],
    pub prefix: u8,
    pub gateway: Option<[u8; 4]>,
    pub dns: Option<[u8; 4]>,
    pub mac: [u8; 6],
}

/// One of 802.11r, k and v on the current link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoamState {
    /// The radio or its driver cannot do it.
    Unsupported,
    /// The AP does not offer it.
    Off,
    On,
}

impl RoamState {
    /// State on a driver that supports the feature.
    #[must_use]
    pub const fn offered(by_ap: bool) -> Self {
        if by_ap { Self::On } else { Self::Off }
    }
}

/// Help the AP gives for roaming: fast transition, neighbour reports, BSS
/// transition management.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RoamStatus {
    pub r: RoamState,
    pub k: RoamState,
    pub v: RoamState,
}

impl RoamStatus {
    /// A driver that does none of them.
    pub const UNSUPPORTED: Self = Self {
        r: RoamState::Unsupported,
        k: RoamState::Unsupported,
        v: RoamState::Unsupported,
    };
}

/// Associated AP (RSSI / BSSID / channel).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiLink {
    pub ssid: heapless::String<32>,
    pub rssi: i8,
    /// `false` when `rssi` is from the last scan, not from the link.
    pub rssi_live: bool,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub roaming: RoamStatus,
}

/// ICMP echo to the selected command station.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PingStatus {
    Idle,
    Ms(u16),
    Timeout,
}
