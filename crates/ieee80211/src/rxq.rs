//! Block Ack receive reordering of the station data path (mac80211's
//! reorder buffer, with the shared [`crate::reorder`] window):
//! per TID while a BA session is on, frames held in a small pool of
//! Ethernet frames (the ADDBA response asks for a buffer of
//! [`crate::sme::BA_BUFFER`]). An empty pool delivers at once
//! (order may suffer, nothing is lost); a stopped session or a timeout
//! flushes.
//!
//! Every frame leaves through the caller's `deliver` as a [`Released`] with
//! its TID and CCMP packet number: the replay check is done there, after
//! reordering (mac80211 decrypts after `ieee80211_rx_reorder_ampdu`, with a
//! counter per TID), never before.

use crate::net::MTU;
use crate::reorder::{ReorderWindow, TIMEOUT_MS, Timer};
use embassy_time::{Duration, Instant};

/// Frames held at once (all TIDs).
pub const POOL: usize = 4;

/// A frame leaving the reorder buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Released<'a> {
    pub tid: u8,
    /// CCMP packet number (`None` = unprotected frame): replay-check it
    /// against the counter of `tid` before passing the frame on.
    pub pn: Option<u64>,
    /// Ethernet frame.
    pub eth: &'a [u8],
}

/// Reordering state.
pub struct RxReorder {
    windows: [ReorderWindow<u8, POOL>; 8],
    on: u8,
    pool: [[u8; MTU]; POOL],
    lens: [u16; POOL],
    pns: [Option<u64>; POOL],
    used: u8,
    deadline: [Option<Instant>; 8],
}

impl Default for RxReorder {
    fn default() -> Self {
        Self::new()
    }
}

impl RxReorder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            windows: [const { ReorderWindow::new() }; 8],
            on: 0,
            pool: [[0; MTU]; POOL],
            lens: [0; POOL],
            pns: [None; POOL],
            used: 0,
            deadline: [None; 8],
        }
    }

    /// All sessions off, nothing held (new association; the pool stays).
    pub fn reset(&mut self) {
        self.windows = [const { ReorderWindow::new() }; 8];
        self.on = 0;
        self.used = 0;
        self.deadline = [None; 8];
    }

    /// BA session of `tid` on / off (off flushes).
    pub fn set(&mut self, tid: u8, on: bool, deliver: &mut impl FnMut(Released<'_>)) {
        let t = usize::from(tid & 7);
        if on {
            self.on |= 1 << t;
            self.windows[t] = ReorderWindow::new();
        } else {
            self.on &= !(1 << t);
            self.flush(t, deliver);
        }
    }

    /// Whether `tid` frames are reordered.
    #[must_use]
    pub fn active(&self, tid: u8) -> bool {
        self.on & 1 << (tid & 7) != 0
    }

    fn arm(&mut self, t: usize, timer: Timer) {
        match timer {
            Timer::Start if self.deadline[t].is_none() => {
                self.deadline[t] = Some(Instant::now() + Duration::from_millis(TIMEOUT_MS));
            }
            Timer::Stop => self.deadline[t] = None,
            Timer::Start => {}
        }
    }

    /// A data frame of `tid` with sequence number `seq` and CCMP packet
    /// number `pn` (`None` = unprotected; EAPOL never comes here).
    pub fn push(
        &mut self,
        tid: u8,
        seq: u16,
        eth: &[u8],
        pn: Option<u64>,
        deliver: &mut impl FnMut(Released<'_>),
    ) {
        let t = usize::from(tid & 7);
        let Some(slot) = (0..POOL).find(|&i| self.used & 1 << i == 0) else {
            deliver(Released { tid, pn, eth });
            return;
        };
        let n = eth.len().min(MTU);
        self.pool[slot][..n].copy_from_slice(&eth[..n]);
        self.lens[slot] = u16::try_from(n).unwrap_or(0);
        self.pns[slot] = pn;
        self.used |= 1 << slot;
        let Self {
            windows,
            pool,
            lens,
            pns,
            used,
            ..
        } = self;
        #[allow(clippy::cast_possible_truncation, reason = "slot < POOL")]
        let timer = windows[t].push(seq, slot as u8, &mut |s| {
            release(t, pool, lens, pns, used, usize::from(s), deliver);
        });
        self.arm(t, timer);
    }

    fn flush(&mut self, t: usize, deliver: &mut impl FnMut(Released<'_>)) {
        let Self {
            windows,
            pool,
            lens,
            pns,
            used,
            ..
        } = self;
        while windows[t].buffered() > 0 {
            let _ = windows[t].timeout(&mut |s| {
                release(t, pool, lens, pns, used, usize::from(s), deliver);
            });
        }
        self.deadline[t] = None;
    }

    /// Earliest reorder timer.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline.iter().flatten().min().copied()
    }

    /// Timers that expired by `now`: skip their gaps.
    pub fn on_timer(&mut self, now: Instant, deliver: &mut impl FnMut(Released<'_>)) {
        for t in 0..8 {
            if self.deadline[t].is_some_and(|d| d <= now) {
                self.deadline[t] = None;
                let Self {
                    windows,
                    pool,
                    lens,
                    pns,
                    used,
                    ..
                } = self;
                let timer = windows[t].timeout(&mut |s| {
                    release(t, pool, lens, pns, used, usize::from(s), deliver);
                });
                self.arm(t, timer);
            }
        }
    }
}

/// Hand pool slot `s` of TID `t` to `deliver` and free it.
fn release(
    t: usize,
    pool: &[[u8; MTU]],
    lens: &[u16],
    pns: &[Option<u64>],
    used: &mut u8,
    s: usize,
    deliver: &mut impl FnMut(Released<'_>),
) {
    #[allow(clippy::cast_possible_truncation, reason = "t < 8")]
    deliver(Released {
        tid: t as u8,
        pn: pns[s],
        eth: &pool[s][..usize::from(lens[s])],
    });
    *used &= !(1 << s);
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[test]
    fn reorders_flushes_and_never_loses() {
        let mut r = RxReorder::new();
        let mut out: Vec<u8> = Vec::new();
        let mut d = |e: Released<'_>| out.push(e.eth[0]);
        r.set(0, true, &mut d);
        r.push(0, 10, &[10], None, &mut d);
        r.push(0, 12, &[12], None, &mut d);
        r.push(0, 13, &[13], None, &mut d);
        assert!(r.next_deadline().is_some(), "gap at 11");
        r.push(0, 11, &[11], None, &mut d);
        assert_eq!(out, [10, 11, 12, 13]);
        out.clear();
        // Pool full (4): the fifth held frame goes out at once.
        for s in [20u8, 22, 23, 24, 25, 26] {
            r.push(0, u16::from(s), &[s], None, &mut |e: Released<'_>| {
                out.push(e.eth[0]);
            });
        }
        assert_eq!(out, [25, 26], "pool of 4 full: delivered at once");
        r.set(0, false, &mut |e: Released<'_>| out.push(e.eth[0]));
        out.sort_unstable();
        assert_eq!(out, [20, 22, 23, 24, 25, 26]);
    }

    /// W4: an A-MPDU subframe retransmitted after later ones (lower PN,
    /// earlier sequence number) passes the replay check made after
    /// reordering; a replay of a delivered frame does not.
    #[test]
    fn replay_check_after_reordering_keeps_retransmissions() {
        use crate::keys::{RxPn, StaKeys};
        use crate::sme::Key;
        let mut keys = StaKeys::default();
        keys.install(&Key::Pairwise([7; 16]));
        let mut r = RxReorder::new();
        let mut out: Vec<u8> = Vec::new();
        let mut d = |e: Released<'_>| {
            if e.pn
                .is_none_or(|pn| keys.accept(RxPn::Data(Some(e.tid)), pn))
            {
                out.push(e.eth[0]);
            }
        };
        r.set(3, true, &mut d);
        r.push(3, 100, &[100], Some(100), &mut d);
        r.push(3, 102, &[102], Some(102), &mut d);
        r.push(3, 101, &[101], Some(101), &mut d);
        // Replays: an old sequence number (delivered at once) and a PN
        // already seen.
        r.push(3, 101, &[201], Some(101), &mut d);
        r.push(3, 103, &[203], Some(102), &mut d);
        r.push(3, 104, &[104], Some(104), &mut d);
        assert_eq!(out, [100, 101, 102, 104]);
    }
}
