//! Block Ack receive reordering of the station data path (mac80211's
//! reorder buffer, with the shared [`crate::reorder`] window):
//! per TID while a BA session is on, frames held in a small pool of
//! Ethernet frames (the ADDBA response asks for a buffer of
//! [`crate::sme::BA_BUFFER`]). An empty pool delivers at once
//! (order may suffer, nothing is lost); a stopped session or a timeout
//! flushes.

use crate::net::MTU;
use crate::reorder::{ReorderWindow, TIMEOUT_MS, Timer};
use embassy_time::{Duration, Instant};

/// Frames held at once (all TIDs).
pub const POOL: usize = 4;

/// Reordering state.
pub struct RxReorder {
    windows: [ReorderWindow<u8, POOL>; 8],
    on: u8,
    pool: [[u8; MTU]; POOL],
    lens: [u16; POOL],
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
    pub fn set(&mut self, tid: u8, on: bool, deliver: &mut impl FnMut(&[u8])) {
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

    /// A data frame of `tid` with sequence number `seq` (EAPOL never comes
    /// here).
    pub fn push(&mut self, tid: u8, seq: u16, eth: &[u8], deliver: &mut impl FnMut(&[u8])) {
        let t = usize::from(tid & 7);
        let Some(slot) = (0..POOL).find(|&i| self.used & 1 << i == 0) else {
            deliver(eth);
            return;
        };
        let n = eth.len().min(MTU);
        self.pool[slot][..n].copy_from_slice(&eth[..n]);
        self.lens[slot] = u16::try_from(n).unwrap_or(0);
        self.used |= 1 << slot;
        let Self {
            windows,
            pool,
            lens,
            used,
            ..
        } = self;
        #[allow(clippy::cast_possible_truncation, reason = "slot < POOL")]
        let timer = windows[t].push(seq, slot as u8, &mut |s| {
            let s = usize::from(s);
            deliver(&pool[s][..usize::from(lens[s])]);
            *used &= !(1 << s);
        });
        self.arm(t, timer);
    }

    fn flush(&mut self, t: usize, deliver: &mut impl FnMut(&[u8])) {
        let Self {
            windows,
            pool,
            lens,
            used,
            ..
        } = self;
        while windows[t].buffered() > 0 {
            let _ = windows[t].timeout(&mut |s| {
                let s = usize::from(s);
                deliver(&pool[s][..usize::from(lens[s])]);
                *used &= !(1 << s);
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
    pub fn on_timer(&mut self, now: Instant, deliver: &mut impl FnMut(&[u8])) {
        for t in 0..8 {
            if self.deadline[t].is_some_and(|d| d <= now) {
                self.deadline[t] = None;
                let Self {
                    windows,
                    pool,
                    lens,
                    used,
                    ..
                } = self;
                let timer = windows[t].timeout(&mut |s| {
                    let s = usize::from(s);
                    deliver(&pool[s][..usize::from(lens[s])]);
                    *used &= !(1 << s);
                });
                self.arm(t, timer);
            }
        }
    }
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
        let mut d = |e: &[u8]| out.push(e[0]);
        r.set(0, true, &mut d);
        r.push(0, 10, &[10], &mut d);
        r.push(0, 12, &[12], &mut d);
        r.push(0, 13, &[13], &mut d);
        assert!(r.next_deadline().is_some(), "gap at 11");
        r.push(0, 11, &[11], &mut d);
        assert_eq!(out, [10, 11, 12, 13]);
        out.clear();
        // Pool full (4): the fifth held frame goes out at once.
        for s in [20u8, 22, 23, 24, 25, 26] {
            r.push(0, u16::from(s), &[s], &mut |e: &[u8]| out.push(e[0]));
        }
        assert_eq!(out, [25, 26], "pool of 4 full: delivered at once");
        r.set(0, false, &mut |e: &[u8]| out.push(e[0]));
        out.sort_unstable();
        assert_eq!(out, [20, 22, 23, 24, 25, 26]);
    }
}
