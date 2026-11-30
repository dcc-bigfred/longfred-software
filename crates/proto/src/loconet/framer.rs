//! Byte stream → LocoNet messages.
//!
//! The bus is a shared half-duplex line: the receiver sees every byte, including
//! collisions and our own echo. The framer resynchronises on any opcode byte,
//! drops data bytes received outside a message, verifies the checksum and skips
//! messages longer than [`MAX_FRAME_LEN`] without storing them. It never panics
//! and never allocates.

use super::msg::{checksum_ok, fixed_len, is_opcode};

/// Longest message kept in full. Longer variable-length messages (e.g. expanded
/// slot data, peer transfers of other devices) are consumed and reported as
/// [`FrameEvent::Oversize`].
pub const MAX_FRAME_LEN: usize = 32;

/// One complete, checksum-verified message.
pub type Frame = heapless::Vec<u8, MAX_FRAME_LEN>;

/// What a byte completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameEvent {
    /// A complete message with a valid checksum.
    Message(Frame),
    /// A complete message whose checksum did not match.
    BadChecksum,
    /// A new opcode arrived before the previous message was complete.
    Truncated,
    /// A variable-length message longer than [`MAX_FRAME_LEN`] was skipped.
    Oversize,
    /// Invalid length byte in a variable-length message.
    BadLength,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Waiting for an opcode.
    Idle,
    /// Opcode received, collecting `expected` bytes in total.
    Collect { expected: usize },
    /// Variable-length opcode received, next byte is the length.
    NeedLength,
    /// Skipping an oversize message; `remaining` bytes left.
    Skip { remaining: usize },
}

/// Incremental LocoNet framer.
#[derive(Clone, Debug)]
pub struct LnFramer {
    state: State,
    buf: Frame,
}

impl Default for LnFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl LnFramer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            buf: heapless::Vec::new(),
        }
    }

    /// Drop any partial message (e.g. after a BREAK or a cable unplug).
    pub fn reset(&mut self) {
        self.state = State::Idle;
        self.buf.clear();
    }

    /// `true` while a message is partially received.
    #[must_use]
    pub const fn in_message(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Feed one received byte.
    ///
    /// When an opcode interrupts an unfinished message this returns
    /// [`FrameEvent::Truncated`] and starts the new message with that opcode;
    /// a following call may then complete it.
    pub fn push(&mut self, b: u8) -> Option<FrameEvent> {
        if is_opcode(b) {
            let interrupted = matches!(self.state, State::Collect { .. } | State::NeedLength);
            self.start(b);
            if interrupted {
                return Some(FrameEvent::Truncated);
            }
            // Two-byte messages complete on the opcode's checksum byte, never here.
            return None;
        }
        match self.state {
            State::Idle => None,
            State::Skip { remaining } => {
                if remaining <= 1 {
                    self.state = State::Idle;
                    Some(FrameEvent::Oversize)
                } else {
                    self.state = State::Skip {
                        remaining: remaining - 1,
                    };
                    None
                }
            }
            State::NeedLength => {
                let len = usize::from(b);
                // Opcode + length + checksum is the shortest valid message.
                if len < 3 {
                    self.reset();
                    return Some(FrameEvent::BadLength);
                }
                if len > MAX_FRAME_LEN {
                    // Opcode and length byte are already consumed.
                    self.buf.clear();
                    self.state = State::Skip { remaining: len - 2 };
                    return None;
                }
                let _ = self.buf.push(b);
                self.state = State::Collect { expected: len };
                None
            }
            State::Collect { expected } => {
                let _ = self.buf.push(b);
                if self.buf.len() < expected {
                    return None;
                }
                let ev = if checksum_ok(&self.buf) {
                    FrameEvent::Message(self.buf.clone())
                } else {
                    FrameEvent::BadChecksum
                };
                self.reset();
                Some(ev)
            }
        }
    }

    fn start(&mut self, opcode: u8) {
        self.buf.clear();
        let _ = self.buf.push(opcode);
        self.state = match fixed_len(opcode) {
            Some(n) => State::Collect { expected: n },
            None => State::NeedLength,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loconet::msg::{LnMsg, checksum};

    fn feed(f: &mut LnFramer, bytes: &[u8]) -> std::vec::Vec<FrameEvent> {
        bytes.iter().filter_map(|&b| f.push(b)).collect()
    }

    fn msg(m: &LnMsg) -> FrameEvent {
        let mut v = Frame::new();
        v.extend_from_slice(&m.encode()).unwrap();
        FrameEvent::Message(v)
    }

    #[test]
    fn frames_consecutive_messages() {
        let mut f = LnFramer::new();
        let a = LnMsg::GpOn;
        let b = LnMsg::LocoAdr { addr: 3 };
        let mut stream = std::vec::Vec::new();
        stream.extend_from_slice(&a.encode());
        stream.extend_from_slice(&b.encode());
        assert_eq!(feed(&mut f, &stream), vec![msg(&a), msg(&b)]);
        assert!(!f.in_message());
    }

    #[test]
    fn drops_leading_garbage_and_resyncs_on_opcode() {
        let mut f = LnFramer::new();
        let m = LnMsg::LocoSpd { slot: 2, spd: 9 };
        let mut stream = vec![0x01, 0x7F, 0xA0, 0x01];
        stream.extend_from_slice(&m.encode());
        assert_eq!(feed(&mut f, &stream), vec![FrameEvent::Truncated, msg(&m)]);
    }

    #[test]
    fn reports_bad_checksum() {
        let mut f = LnFramer::new();
        assert_eq!(
            feed(&mut f, &[0xBF, 0x00, 0x03, 0x44]),
            vec![FrameEvent::BadChecksum]
        );
    }

    #[test]
    fn variable_length_message() {
        let mut f = LnFramer::new();
        let m = LnMsg::RqSlData { slot: 1 };
        let rd = {
            use crate::loconet::slot::{SlotData, SlotStatus, SpeedSteps};
            LnMsg::SlRdData(SlotData {
                slot: 1,
                status: SlotStatus::Common,
                steps: SpeedSteps::S28,
                stat1_extra: 0,
                addr: 3,
                spd: 0,
                dirf: 0,
                trk: 1,
                ss2: 0,
                snd: 0,
                id: 0,
            })
        };
        let mut stream = std::vec::Vec::new();
        stream.extend_from_slice(&m.encode());
        stream.extend_from_slice(&rd.encode());
        assert_eq!(feed(&mut f, &stream), vec![msg(&m), msg(&rd)]);
    }

    #[test]
    fn skips_oversize_and_bad_length() {
        let mut f = LnFramer::new();
        // 0xE5 peer transfer claiming 40 bytes: opcode, len, 38 more bytes.
        let mut stream = vec![0xE5, 40];
        stream.extend(std::iter::repeat_n(0x11, 38));
        stream.extend_from_slice(&LnMsg::GpOff.encode());
        assert_eq!(
            feed(&mut f, &stream),
            vec![FrameEvent::Oversize, msg(&LnMsg::GpOff)]
        );
        assert_eq!(feed(&mut f, &[0xE7, 2]), vec![FrameEvent::BadLength]);
    }

    #[test]
    fn two_byte_message_with_bad_checksum() {
        let mut f = LnFramer::new();
        let good = [0x83, checksum(&[0x83])];
        assert_eq!(feed(&mut f, &good), vec![msg(&LnMsg::GpOn)]);
        assert_eq!(feed(&mut f, &[0x83, 0x00]), vec![FrameEvent::BadChecksum]);
    }

    #[test]
    fn arbitrary_bytes_never_panic_and_decode_is_total() {
        // Deterministic pseudo-random stream (xorshift) covering all byte values.
        let mut x: u32 = 0x1234_5678;
        let mut f = LnFramer::new();
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            if let Some(FrameEvent::Message(frame)) = f.push((x >> 24) as u8) {
                assert!(checksum_ok(&frame));
                let _ = LnMsg::decode(&frame);
            }
        }
    }
}
