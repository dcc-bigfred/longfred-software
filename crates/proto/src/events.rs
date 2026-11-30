use crate::model::*;

/// Function labels per [`ServerEvent::RosterFunctionLabels`] event.
pub const LABEL_CHUNK: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    HeartbeatConfig {
        seconds: u32,
    },
    Version(ShortText),
    ServerType(ShortText),
    ServerDescription(LongText),
    Message(LongText),
    Alert(LongText),
    WebPort(u16),
    TrackPower(TrackPower),

    Speed {
        throttle: char,
        speed: u8,
    },
    DirectionLead {
        throttle: char,
        dir: Direction,
    },
    DirectionLoco {
        throttle: char,
        addr: LocoAddr,
        dir: Direction,
    },
    FunctionState {
        throttle: char,
        func: u8,
        on: bool,
    },
    /// Function labels of one throttle in chunks of [`LABEL_CHUNK`] (keeps the
    /// event small: the firmware queues up to 96 events). `first` is the function
    /// number of `labels[0]`; the chunk with `first == 0` replaces all labels.
    RosterFunctionLabels {
        throttle: char,
        first: u8,
        labels: [ShortText; LABEL_CHUNK],
    },

    RosterEntriesCount(u16),
    RosterEntry {
        index: u16,
        name: ShortText,
        address: i32,
        length: char,
    },

    AddressAdded {
        throttle: char,
        addr: LocoAddr,
        entry: LongText,
    },
    AddressRemoved {
        throttle: char,
        addr: LocoAddr,
        entry: LongText,
    },
    StealNeeded {
        throttle: char,
        addr: LocoAddr,
        entry: LongText,
    },

    /// BigFred sentinel roster entry requests a six-digit pairing code.
    PairingRequired,
    /// BigFred accepted the pairing sequence.
    PairingSucceeded(ShortText),
    /// Pairing timed out; UI should ask for a fresh code.
    PairingFailed,

    Unknown(LongText),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The firmware keeps `PROTO_EVENTS_DEPTH` (96) of these in RAM.
    #[test]
    fn server_event_stays_small() {
        assert!(
            core::mem::size_of::<ServerEvent>() <= 192,
            "ServerEvent grew to {} bytes",
            core::mem::size_of::<ServerEvent>()
        );
    }
}
