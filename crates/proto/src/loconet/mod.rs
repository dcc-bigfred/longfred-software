//! LocoNet (Digitrax) throttle protocol: message codec, framer and slot model.
//!
//! The bus itself (UART at 16 666 baud, carrier detect, collision handling) lives
//! in firmware; this module is I/O-free and host-tested. Plan:
//! `docs/plans/v1b/software.md` §6.11 and §8.

use crate::caps::{LocoSourceMask, Probe, ProtocolCaps, ProtocolInfo, ProtocolSpec, Transport};

pub mod adapter;
pub mod framer;
pub mod msg;
pub mod slot;

pub use adapter::{LnAdapter, split_messages};
pub use framer::{Frame, FrameEvent, LnFramer};
pub use msg::{ImmPacket, LnBytes, LnMsg};
pub use slot::{SlotData, SlotStatus, SpeedSteps};

/// Bus bit rate (LocoNet PE: 16.66 kbaud ±1.5 %).
pub const BAUD: u32 = 16_666;
/// One bit time in microseconds (60 µs).
pub const BIT_TIME_US: u32 = 60;
/// Carrier-detect backoff after the last line activity: 20 bit times.
pub const CD_BACKOFF_BITS: u32 = 20;
/// Master delay added before a throttle transmits: 6 bit times.
pub const MASTER_DELAY_BITS: u32 = 6;
/// Maximum priority delay: 20 bit times.
pub const MAX_PRIORITY_DELAY_BITS: u32 = 20;
/// BREAK length after a collision: 15 bit times.
pub const BREAK_BITS: u32 = 15;
/// A line held in SPACE (low) longer than this means DISCONNECT.
pub const DISCONNECT_MS: u32 = 100;
/// The line must be MARK (high) this long before the cable counts as plugged.
pub const CONNECT_MS: u32 = 250;

/// Marker type that carries LocoNet's [`ProtocolSpec`].
///
/// LocoNet has no server roster (static roster and address entry only), supports
/// stealing a slot but asks the operator first (`steal_confirm`, D11), and runs on
/// the wired bus instead of an IP socket.
pub struct LocoNet;

impl ProtocolSpec for LocoNet {
    const INFO: ProtocolInfo = ProtocolInfo {
        caps: ProtocolCaps {
            loco_sources: LocoSourceMask::SHARED,
            steal: true,
            steal_confirm: true,
            dead_man_switch: false,
            function_labels: false,
            pairing: false,
            transport: Transport::LocoNetBus,
            default_port: 0,
            mdns_service: "",
        },
        probe: Probe::None,
        display_name: "LocoNet",
        glyph: 'L',
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::LocoSource;

    #[test]
    fn loconet_caps() {
        let caps = LocoNet::INFO.caps;
        assert!(!caps.supports_source(LocoSource::ServerRoster));
        assert!(caps.supports_source(LocoSource::StaticRoster));
        assert!(caps.supports_source(LocoSource::AddressOnly));
        assert!(caps.supports_steal());
        assert!(caps.steal_confirm);
        assert!(!caps.supports_pairing());
        assert_eq!(caps.transport, Transport::LocoNetBus);
        assert_eq!(LocoNet::INFO.glyph, 'L');
    }
}
