//! LocoNet message encoding and decoding (Digitrax *LocoNet Personal Use Edition 1.0*).
//!
//! Every message starts with an opcode byte (bit 7 set) followed by data bytes
//! (bit 7 clear) and ends with a checksum chosen so that the XOR of all bytes is
//! `0xFF`. The length follows from the opcode: `0x80–0x9F` two bytes, `0xA0–0xBF`
//! four, `0xC0–0xDF` six, `0xE0–0xFF` variable (second byte is the total length).

use super::slot::SlotData;

/// Largest message this crate encodes (`OPC_SL_RD_DATA` / `OPC_WR_SL_DATA`).
pub const MAX_ENCODED_LEN: usize = 14;

/// Encoded message bytes.
pub type LnBytes = heapless::Vec<u8, MAX_ENCODED_LEN>;

/// Opcodes used by the throttle (subset of the LocoNet opcode table).
pub mod opc {
    /// Master busy.
    pub const BUSY: u8 = 0x81;
    /// Global power off.
    pub const GPOFF: u8 = 0x82;
    /// Global power on.
    pub const GPON: u8 = 0x83;
    /// Force idle state: broadcast emergency stop.
    pub const IDLE: u8 = 0x85;
    /// Set slot speed.
    pub const LOCO_SPD: u8 = 0xA0;
    /// Set slot direction and F0–F4.
    pub const LOCO_DIRF: u8 = 0xA1;
    /// Set slot F5–F8.
    pub const LOCO_SND: u8 = 0xA2;
    /// Long acknowledge.
    pub const LONG_ACK: u8 = 0xB4;
    /// Write slot STAT1.
    pub const SLOT_STAT1: u8 = 0xB5;
    /// Move slot `src` to `dst` (`src == dst`: NULL MOVE, marks the slot IN_USE).
    pub const MOVE_SLOTS: u8 = 0xBA;
    /// Request slot data.
    pub const RQ_SL_DATA: u8 = 0xBB;
    /// Request a slot for a locomotive address.
    pub const LOCO_ADR: u8 = 0xBF;
    /// Slot data read (reply / broadcast).
    pub const SL_RD_DATA: u8 = 0xE7;
    /// Send an immediate DCC packet.
    pub const IMM_PACKET: u8 = 0xED;
    /// Write slot data.
    pub const WR_SL_DATA: u8 = 0xEF;
}

/// Total message length implied by `opcode`, or `None` for variable-length
/// opcodes (`0xE0–0xFF`, length is in the second byte) and non-opcode bytes.
#[must_use]
pub const fn fixed_len(opcode: u8) -> Option<usize> {
    match opcode {
        0x80..=0x9F => Some(2),
        0xA0..=0xBF => Some(4),
        0xC0..=0xDF => Some(6),
        _ => None,
    }
}

/// `true` when `b` is an opcode byte (bit 7 set).
#[must_use]
pub const fn is_opcode(b: u8) -> bool {
    b & 0x80 != 0
}

/// Checksum byte for `body` (all bytes except the checksum itself).
#[must_use]
pub fn checksum(body: &[u8]) -> u8 {
    !body.iter().fold(0u8, |acc, b| acc ^ b)
}

/// `true` when the XOR of every byte of `msg` (checksum included) is `0xFF`.
#[must_use]
pub fn checksum_ok(msg: &[u8]) -> bool {
    msg.iter().fold(0u8, |acc, b| acc ^ b) == 0xFF
}

/// Immediate DCC packet sent through `OPC_IMM_PACKET`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImmPacket {
    /// DCC packet bytes **without** the DCC error-detection byte (1–5 bytes).
    pub dcc: heapless::Vec<u8, 5>,
    /// Repeat count (0–7).
    pub repeats: u8,
}

/// Decoded LocoNet message. Opcodes the throttle does not act on decode to
/// [`LnMsg::Other`] so the caller can ignore them without a parse error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LnMsg {
    Busy,
    GpOff,
    GpOn,
    Idle,
    /// Request a slot for `addr` (14-bit DCC address).
    LocoAdr {
        addr: u16,
    },
    RqSlData {
        slot: u8,
    },
    MoveSlots {
        src: u8,
        dst: u8,
    },
    SlotStat1 {
        slot: u8,
        stat1: u8,
    },
    LocoSpd {
        slot: u8,
        spd: u8,
    },
    LocoDirf {
        slot: u8,
        dirf: u8,
    },
    LocoSnd {
        slot: u8,
        snd: u8,
    },
    /// Long acknowledge. `lopc` is the acknowledged opcode with bit 7 cleared.
    LongAck {
        lopc: u8,
        ack1: u8,
    },
    SlRdData(SlotData),
    WrSlData(SlotData),
    ImmPacket(ImmPacket),
    /// Any other well-formed message (fast clock, sensors, switches, …).
    Other {
        opcode: u8,
    },
}

impl LnMsg {
    /// Encode to wire bytes, checksum included. Data bytes are masked to 7 bits.
    #[must_use]
    pub fn encode(&self) -> LnBytes {
        let mut out = LnBytes::new();
        let mut push = |b: u8| {
            let _ = out.push(b);
        };
        match self {
            Self::Busy => push(opc::BUSY),
            Self::GpOff => push(opc::GPOFF),
            Self::GpOn => push(opc::GPON),
            Self::Idle => push(opc::IDLE),
            Self::Other { opcode } => push(*opcode),
            Self::LocoAdr { addr } => {
                push(opc::LOCO_ADR);
                push(((addr >> 7) & 0x7F) as u8);
                push((addr & 0x7F) as u8);
            }
            Self::RqSlData { slot } => {
                push(opc::RQ_SL_DATA);
                push(slot & 0x7F);
                push(0);
            }
            Self::MoveSlots { src, dst } => {
                push(opc::MOVE_SLOTS);
                push(src & 0x7F);
                push(dst & 0x7F);
            }
            Self::SlotStat1 { slot, stat1 } => {
                push(opc::SLOT_STAT1);
                push(slot & 0x7F);
                push(stat1 & 0x7F);
            }
            Self::LocoSpd { slot, spd } => {
                push(opc::LOCO_SPD);
                push(slot & 0x7F);
                push(spd & 0x7F);
            }
            Self::LocoDirf { slot, dirf } => {
                push(opc::LOCO_DIRF);
                push(slot & 0x7F);
                push(dirf & 0x7F);
            }
            Self::LocoSnd { slot, snd } => {
                push(opc::LOCO_SND);
                push(slot & 0x7F);
                push(snd & 0x7F);
            }
            Self::LongAck { lopc, ack1 } => {
                push(opc::LONG_ACK);
                push(lopc & 0x7F);
                push(ack1 & 0x7F);
            }
            Self::SlRdData(s) | Self::WrSlData(s) => {
                push(if matches!(self, Self::SlRdData(_)) {
                    opc::SL_RD_DATA
                } else {
                    opc::WR_SL_DATA
                });
                push(14);
                for b in s.to_wire() {
                    push(b & 0x7F);
                }
            }
            Self::ImmPacket(p) => {
                push(opc::IMM_PACKET);
                push(11);
                push(0x7F);
                let len = p.dcc.len().min(5) as u8;
                push(((len & 0x07) << 4) | (p.repeats & 0x07));
                let mut dhi = 0u8;
                for (i, b) in p.dcc.iter().enumerate() {
                    if b & 0x80 != 0 {
                        dhi |= 1 << i;
                    }
                }
                // LocoNet PE: <DHI> = <0,0,1,IM5b7,IM4b7,IM3b7,IM2b7,IM1b7>.
                // [DO WERYFIKACJI] with a JMRI LocoNet monitor on a DCS (JMRI may send 0x00|bits).
                push(0x20 | dhi);
                for i in 0..5 {
                    push(p.dcc.get(i).map_or(0, |b| b & 0x7F));
                }
            }
        }
        let cks = checksum(&out);
        let _ = out.push(cks);
        out
    }

    /// Decode a complete message (as produced by the framer). Returns `None` when
    /// the checksum is wrong or the length does not match the opcode.
    #[must_use]
    pub fn decode(msg: &[u8]) -> Option<Self> {
        let (&opcode, _) = msg.split_first()?;
        if !is_opcode(opcode) || !checksum_ok(msg) {
            return None;
        }
        let expected = match fixed_len(opcode) {
            Some(n) => n,
            None => usize::from(*msg.get(1)?),
        };
        if msg.len() != expected || msg[1..msg.len() - 1].iter().any(|&b| is_opcode(b)) {
            return None;
        }
        let d = |i: usize| msg.get(i).copied().unwrap_or(0);
        Some(match opcode {
            opc::BUSY => Self::Busy,
            opc::GPOFF => Self::GpOff,
            opc::GPON => Self::GpOn,
            opc::IDLE => Self::Idle,
            opc::LOCO_ADR => Self::LocoAdr {
                addr: (u16::from(d(1)) << 7) | u16::from(d(2)),
            },
            opc::RQ_SL_DATA => Self::RqSlData { slot: d(1) },
            opc::MOVE_SLOTS => Self::MoveSlots {
                src: d(1),
                dst: d(2),
            },
            opc::SLOT_STAT1 => Self::SlotStat1 {
                slot: d(1),
                stat1: d(2),
            },
            opc::LOCO_SPD => Self::LocoSpd {
                slot: d(1),
                spd: d(2),
            },
            opc::LOCO_DIRF => Self::LocoDirf {
                slot: d(1),
                dirf: d(2),
            },
            opc::LOCO_SND => Self::LocoSnd {
                slot: d(1),
                snd: d(2),
            },
            opc::LONG_ACK => Self::LongAck {
                lopc: d(1),
                ack1: d(2),
            },
            opc::SL_RD_DATA | opc::WR_SL_DATA if msg.len() == 14 => {
                let mut wire = [0u8; 11];
                wire.copy_from_slice(&msg[2..13]);
                let s = SlotData::from_wire(&wire);
                if opcode == opc::SL_RD_DATA {
                    Self::SlRdData(s)
                } else {
                    Self::WrSlData(s)
                }
            }
            opc::IMM_PACKET if msg.len() == 11 && d(2) == 0x7F => {
                let reps = d(3);
                let len = usize::from((reps >> 4) & 0x07).min(5);
                let dhi = d(4);
                let mut dcc = heapless::Vec::new();
                for i in 0..len {
                    let hi = if dhi & (1 << i) != 0 { 0x80 } else { 0 };
                    let _ = dcc.push(d(5 + i) | hi);
                }
                Self::ImmPacket(ImmPacket {
                    dcc,
                    repeats: reps & 0x07,
                })
            }
            _ => Self::Other { opcode },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loconet::slot::{SlotStatus, SpeedSteps};

    fn hex(v: &[u8]) -> std::string::String {
        v.iter()
            .map(|b| format!("{b:02X}"))
            .collect::<std::vec::Vec<_>>()
            .join(" ")
    }

    #[test]
    fn known_vectors() {
        assert_eq!(hex(&LnMsg::GpOn.encode()), "83 7C");
        assert_eq!(hex(&LnMsg::GpOff.encode()), "82 7D");
        assert_eq!(hex(&LnMsg::Idle.encode()), "85 7A");
        // LocoNet PE example: request slot for address 3.
        assert_eq!(hex(&LnMsg::LocoAdr { addr: 3 }.encode()), "BF 00 03 43");
        assert_eq!(
            hex(&LnMsg::LocoSpd { slot: 1, spd: 0x20 }.encode()),
            "A0 01 20 7E"
        );
        // Long address 1234 = 0x4D2 → hi 0x09, lo 0x52.
        assert_eq!(hex(&LnMsg::LocoAdr { addr: 1234 }.encode()), "BF 09 52 1B");
    }

    #[test]
    fn checksum_property() {
        for m in [
            LnMsg::LocoDirf {
                slot: 5,
                dirf: 0x30,
            },
            LnMsg::MoveSlots { src: 7, dst: 7 },
            LnMsg::RqSlData { slot: 9 },
            LnMsg::LongAck {
                lopc: 0x3F,
                ack1: 0,
            },
        ] {
            let b = m.encode();
            assert!(checksum_ok(&b));
            assert_eq!(LnMsg::decode(&b), Some(m));
        }
    }

    #[test]
    fn slot_data_roundtrip() {
        let s = SlotData {
            slot: 4,
            status: SlotStatus::InUse,
            steps: SpeedSteps::S128,
            stat1_extra: 0,
            addr: 1234,
            spd: 42,
            dirf: 0x31,
            trk: 0x07,
            ss2: 0,
            snd: 0x05,
            id: 0x1ABC,
        };
        let rd = LnMsg::SlRdData(s);
        let bytes = rd.encode();
        assert_eq!(bytes.len(), 14);
        assert_eq!(bytes[0], opc::SL_RD_DATA);
        assert_eq!(bytes[1], 14);
        assert_eq!(LnMsg::decode(&bytes), Some(rd));
        let wr = LnMsg::WrSlData(s);
        assert_eq!(LnMsg::decode(&wr.encode()), Some(wr));
    }

    #[test]
    fn imm_packet_dhi_and_roundtrip() {
        let mut dcc = heapless::Vec::new();
        dcc.extend_from_slice(&[0x03, 0xA1]).unwrap();
        let m = LnMsg::ImmPacket(ImmPacket { dcc, repeats: 4 });
        let b = m.encode();
        // ED 0B 7F, REPS = (2 << 4) | 4, DHI = 0x20 | bit1 (0xA1 has bit 7), IM1..IM5.
        assert_eq!(
            &b[..10],
            &[0xED, 0x0B, 0x7F, 0x24, 0x22, 0x03, 0x21, 0, 0, 0]
        );
        assert!(checksum_ok(&b));
        assert_eq!(LnMsg::decode(&b), Some(m));
    }

    #[test]
    fn decode_rejects_bad_checksum_and_length() {
        assert_eq!(LnMsg::decode(&[0xBF, 0x00, 0x03, 0x44]), None);
        assert_eq!(LnMsg::decode(&[0xBF, 0x00, 0x43]), None);
        assert_eq!(LnMsg::decode(&[0x03, 0x7C]), None);
        assert_eq!(LnMsg::decode(&[]), None);
        // Data byte with bit 7 set inside a message.
        let mut bad = [0xA0, 0x81, 0x20, 0];
        bad[3] = checksum(&bad[..3]);
        assert_eq!(LnMsg::decode(&bad), None);
    }

    #[test]
    fn unknown_opcode_decodes_as_other() {
        // OPC_INPUT_REP (0xB2) — a sensor report.
        let mut m = [0xB2, 0x10, 0x50, 0];
        m[3] = checksum(&m[..3]);
        assert_eq!(LnMsg::decode(&m), Some(LnMsg::Other { opcode: 0xB2 }));
    }
}
