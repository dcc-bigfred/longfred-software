//! LocoNet bus access rules, I/O-free (plan v1b §6.11, LocoNet PE timing).
//!
//! Time is passed in explicitly (µs for bit timing, ms for cable detection) so
//! the rules are host-tested without a clock. The async driver in
//! [`super::session`] feeds them from the UART.

use longfred_proto::loconet::{
    BIT_TIME_US, CD_BACKOFF_BITS, CONNECT_MS, DISCONNECT_MS, LnBytes, MASTER_DELAY_BITS,
    MAX_PRIORITY_DELAY_BITS,
};

/// Attempts per message before the bus is reported as unusable.
pub const MAX_ATTEMPTS: u32 = 25;
/// One UART byte on the wire (start + 8 data + stop) in µs.
pub const BYTE_TIME_US: u64 = 10 * BIT_TIME_US as u64;

/// Carrier detect and priority delay before a throttle may transmit.
///
/// The line must be quiet for CD backoff (20 bits) + master delay (6 bits) +
/// priority delay. The priority delay starts at the maximum (20 bits) and
/// drops by one bit after every collision, so a throttle that keeps losing
/// gets the line sooner.
#[derive(Clone, Debug)]
pub struct BusTiming {
    /// End of the last byte seen on the line (µs).
    last_activity_us: Option<u64>,
    priority_bits: u32,
}

impl Default for BusTiming {
    fn default() -> Self {
        Self::new()
    }
}

impl BusTiming {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_activity_us: None,
            priority_bits: MAX_PRIORITY_DELAY_BITS,
        }
    }

    /// A byte finished arriving at `at_us` (receive interrupt time ≈ stop bit).
    pub fn on_byte(&mut self, at_us: u64) {
        self.last_activity_us = Some(at_us);
    }

    /// Quiet time needed before transmitting, in µs.
    #[must_use]
    pub const fn quiet_needed_us(&self) -> u64 {
        (CD_BACKOFF_BITS + MASTER_DELAY_BITS + self.priority_bits) as u64 * BIT_TIME_US as u64
    }

    /// µs to wait from `now_us` before the line may be taken (0 = now).
    #[must_use]
    pub fn wait_us(&self, now_us: u64) -> u64 {
        let Some(last) = self.last_activity_us else {
            return 0;
        };
        let free_at = last.saturating_add(self.quiet_needed_us());
        free_at.saturating_sub(now_us)
    }

    /// Lost the line (echo mismatch / framing error): shorten the priority delay.
    pub fn on_collision(&mut self, at_us: u64) {
        self.priority_bits = self.priority_bits.saturating_sub(1);
        self.last_activity_us = Some(at_us);
    }

    /// Message went out: back to the default priority delay.
    pub fn on_sent(&mut self) {
        self.priority_bits = MAX_PRIORITY_DELAY_BITS;
    }

    /// Current priority delay in bit times.
    #[must_use]
    pub const fn priority_bits(&self) -> u32 {
        self.priority_bits
    }
}

/// Outcome of comparing one received byte with the message being sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Echo {
    /// Byte matched; more to come.
    Pending,
    /// Last byte matched: the message is on the line.
    Complete,
    /// Collision: another node drove the line.
    Collision,
}

/// Echo comparison of the message currently being transmitted.
#[derive(Clone, Debug)]
pub struct EchoCheck {
    msg: LnBytes,
    pos: usize,
}

impl EchoCheck {
    #[must_use]
    pub const fn new(msg: LnBytes) -> Self {
        Self { msg, pos: 0 }
    }

    /// Byte to transmit next, if any.
    #[must_use]
    pub fn next_tx(&self) -> Option<u8> {
        self.msg.get(self.pos).copied()
    }

    /// Feed the byte read back from the line.
    pub fn on_rx(&mut self, b: u8) -> Echo {
        match self.msg.get(self.pos) {
            Some(&expected) if expected == b => {
                self.pos += 1;
                if self.pos == self.msg.len() {
                    Echo::Complete
                } else {
                    Echo::Pending
                }
            }
            _ => Echo::Collision,
        }
    }

    /// The whole message (for a retry).
    #[must_use]
    pub fn message(&self) -> &LnBytes {
        &self.msg
    }
}

/// Cable presence from the idle line level (006 §3.4): the bus is pulled up
/// by the command station, an unplugged throttle sees its own pull-down.
#[derive(Clone, Debug, Default)]
pub struct CableDetector {
    present: bool,
    /// Since when the level differs from [`Self::present`] (ms).
    changing_since: Option<u64>,
}

impl CableDetector {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            present: false,
            changing_since: None,
        }
    }

    /// Debounced state.
    #[must_use]
    pub const fn present(&self) -> bool {
        self.present
    }

    /// Feed a line sample (`high` = MARK / idle); returns the new state on a change.
    ///
    /// Plugged: MARK for [`CONNECT_MS`]. Unplugged: SPACE for [`DISCONNECT_MS`]
    /// (traffic only pulls the line low for bytes, never that long).
    pub fn sample(&mut self, high: bool, now_ms: u64) -> Option<bool> {
        if high == self.present {
            self.changing_since = None;
            return None;
        }
        let since = *self.changing_since.get_or_insert(now_ms);
        let needed = if high { CONNECT_MS } else { DISCONNECT_MS };
        if now_ms.saturating_sub(since) >= u64::from(needed) {
            self.present = high;
            self.changing_since = None;
            return Some(high);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use longfred_proto::loconet::LnMsg;

    #[test]
    fn quiet_time_is_cd_plus_master_plus_priority() {
        let mut t = BusTiming::new();
        assert_eq!(t.wait_us(1_000), 0, "never saw traffic: free");
        t.on_byte(10_000);
        // (20 + 6 + 20) bits * 60 µs = 2760 µs.
        assert_eq!(t.quiet_needed_us(), 2_760);
        assert_eq!(t.wait_us(10_000), 2_760);
        assert_eq!(t.wait_us(12_000), 760);
        assert_eq!(t.wait_us(13_000), 0);
    }

    #[test]
    fn collisions_shorten_priority_until_sent() {
        let mut t = BusTiming::new();
        for _ in 0..5 {
            t.on_collision(0);
        }
        assert_eq!(t.priority_bits(), 15);
        for _ in 0..40 {
            t.on_collision(0);
        }
        assert_eq!(t.priority_bits(), 0, "saturates");
        t.on_sent();
        assert_eq!(t.priority_bits(), MAX_PRIORITY_DELAY_BITS);
    }

    #[test]
    fn echo_matches_or_detects_collision() {
        let msg = LnMsg::LocoAdr { addr: 3 }.encode();
        let mut e = EchoCheck::new(msg.clone());
        assert_eq!(e.next_tx(), Some(0xBF));
        assert_eq!(e.on_rx(0xBF), Echo::Pending);
        assert_eq!(e.on_rx(0x00), Echo::Pending);
        assert_eq!(e.on_rx(0x03), Echo::Pending);
        assert_eq!(e.on_rx(0x43), Echo::Complete);

        let mut c = EchoCheck::new(msg);
        assert_eq!(c.on_rx(0xBF), Echo::Pending);
        assert_eq!(c.on_rx(0x7F), Echo::Collision);
    }

    #[test]
    fn cable_needs_250ms_mark_and_100ms_space() {
        let mut d = CableDetector::new();
        assert_eq!(d.sample(true, 0), None);
        assert_eq!(d.sample(true, 249), None);
        assert_eq!(d.sample(true, 250), Some(true));
        assert!(d.present());
        // A byte pulls the line low briefly: no disconnect.
        assert_eq!(d.sample(false, 300), None);
        assert_eq!(d.sample(true, 301), None);
        assert_eq!(d.sample(false, 400), None);
        assert_eq!(d.sample(false, 499), None);
        assert_eq!(d.sample(false, 500), Some(false));
        assert!(!d.present());
        // Glitch high shorter than 250 ms is ignored.
        assert_eq!(d.sample(true, 600), None);
        assert_eq!(d.sample(false, 700), None);
        assert_eq!(d.sample(true, 800), None);
        assert_eq!(d.sample(true, 1_049), None);
        assert_eq!(d.sample(true, 1_050), Some(true));
    }
}
