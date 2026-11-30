//! Block-Ack receive reordering as `aic8800_fdrv` does it on the host
//! (`reord_process_unit`, `reord_need_check`, `reord_rxframes_process`,
//! `reord_timeout_worker`; window 64, timeout 50 ms). Generic over a frame
//! handle so the frames themselves can stay in a caller-owned pool.
//!
//! Driver behaviour kept on purpose:
//! - EAPOL is never held back (handled by the caller: do not push it here);
//! - a frame older than the window start is delivered, not dropped;
//! - a duplicate of a buffered sequence number is dropped;
//! - a frame beyond the window end slides the window
//!   (`ind_sn = seq - (wsize - 1)`), the timer then flushes what is stuck.
//!
//! (The driver's RTP heuristic for old frames is not ported.)

use heapless::Vec;

/// `AICWF_REORDER_WINSIZE`.
pub const WINDOW: u16 = 64;
/// `REORDER_UPDATE_TIME` (ms).
pub const TIMEOUT_MS: u64 = 50;

/// `SN_LESS(a, b)`: `a` precedes `b` modulo 4096.
#[must_use]
pub const fn sn_less(a: u16, b: u16) -> bool {
    a.wrapping_sub(b) & 0x800 != 0
}

/// What the caller does with its reorder timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// Arm (if not running) for [`TIMEOUT_MS`].
    Start,
    /// Stop it.
    Stop,
}

/// One (station, TID) reorder window holding up to `N` frames.
pub struct ReorderWindow<T, const N: usize> {
    /// Next expected sequence number; `None` before the first frame.
    ind_sn: Option<u16>,
    /// Buffered frames sorted by sequence number.
    pending: Vec<(u16, T), N>,
}

impl<T, const N: usize> Default for ReorderWindow<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> ReorderWindow<T, N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ind_sn: None,
            pending: Vec::new(),
        }
    }

    /// Frames waiting for a gap to fill.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.pending.len()
    }

    /// `reord_need_check`: `true` → deliver `seq` at once.
    fn pass_through(&mut self, seq: u16) -> bool {
        let ind = *self.ind_sn.get_or_insert(seq);
        if sn_less(seq, ind) {
            return true;
        }
        let wend = (ind + WINDOW - 1) & 0xFFF;
        if seq == ind {
            self.ind_sn = Some((ind + 1) & 0xFFF);
        } else if sn_less(wend, seq) {
            self.ind_sn = Some(if seq >= WINDOW - 1 {
                seq - (WINDOW - 1)
            } else {
                0xFFF - (WINDOW - (seq + 1)) + 1
            });
        }
        false
    }

    /// `reord_rxframes_process`: advance `ind_sn` over consecutive frames;
    /// `true` when frames remain behind a gap.
    fn advance(&mut self, forced: bool) -> bool {
        if forced && let Some((sn, _)) = self.pending.first() {
            self.ind_sn = Some(*sn);
        }
        let Some(mut ind) = self.ind_sn else {
            return false;
        };
        let mut stuck = false;
        for (sn, _) in &self.pending {
            if sn_less(ind, *sn) {
                stuck = true;
                break;
            }
            if *sn == ind {
                ind = (ind + 1) & 0xFFF;
            }
        }
        self.ind_sn = Some(ind);
        stuck
    }

    /// `reord_rxframes_ind`: deliver every frame not after `ind_sn`.
    fn release(&mut self, deliver: &mut impl FnMut(T)) {
        let Some(ind) = self.ind_sn else {
            return;
        };
        let n = self
            .pending
            .iter()
            .take_while(|(sn, _)| !sn_less(ind, *sn))
            .count();
        // Remove the first `n` keeping order.
        let rest: Vec<(u16, T), N> = self.pending.drain(n..).collect();
        for (_, f) in core::mem::replace(&mut self.pending, rest) {
            deliver(f);
        }
    }

    /// A frame with `need_reord`. Returns the timer action. When the window
    /// is full the frame is delivered at once (never lost).
    pub fn push(&mut self, seq: u16, frame: T, deliver: &mut impl FnMut(T)) -> Timer {
        let seq = seq & 0xFFF;
        if self.pass_through(seq) {
            deliver(frame);
            return if self.pending.is_empty() {
                Timer::Stop
            } else {
                Timer::Start
            };
        }
        let pos = self.pending.iter().position(|(sn, _)| !sn_less(*sn, seq));
        match pos {
            Some(i) if self.pending[i].0 == seq => {} // duplicate: dropped
            Some(i) => {
                if let Err((_, f)) = self.pending.insert(i, (seq, frame)) {
                    deliver(f);
                }
            }
            None => {
                if let Err((_, f)) = self.pending.push((seq, frame)) {
                    deliver(f);
                }
            }
        }
        let stuck = self.advance(false);
        self.release(deliver);
        if stuck { Timer::Start } else { Timer::Stop }
    }

    /// Timer expired (`reord_timeout_worker`): skip the gap, deliver what
    /// follows. `Timer::Start` when another gap remains.
    pub fn timeout(&mut self, deliver: &mut impl FnMut(T)) -> Timer {
        let stuck = self.advance(true);
        self.release(deliver);
        if stuck { Timer::Start } else { Timer::Stop }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec as StdVec;

    use super::*;

    fn run(w: &mut ReorderWindow<u16, 16>, seqs: &[u16]) -> StdVec<u16> {
        let mut out = StdVec::new();
        for &s in seqs {
            w.push(s, s, &mut |f| out.push(f));
        }
        out
    }

    #[test]
    fn in_order_passes_straight_through() {
        let mut w = ReorderWindow::<u16, 16>::new();
        assert_eq!(run(&mut w, &[10, 11, 12]), [10, 11, 12]);
        assert_eq!(w.buffered(), 0);
    }

    #[test]
    fn gap_is_filled_then_released_in_order() {
        let mut w = ReorderWindow::<u16, 16>::new();
        let mut out = StdVec::new();
        for s in [100, 102, 103] {
            let t = w.push(s, s, &mut |f| out.push(f));
            if s == 102 {
                assert_eq!(t, Timer::Start);
            }
        }
        assert_eq!(out, [100]);
        assert_eq!(w.push(101, 101, &mut |f| out.push(f)), Timer::Stop);
        assert_eq!(out, [100, 101, 102, 103]);
    }

    #[test]
    fn timeout_skips_a_lost_frame() {
        let mut w = ReorderWindow::<u16, 16>::new();
        let mut out = StdVec::new();
        for s in [5, 7, 8] {
            w.push(s, s, &mut |f| out.push(f));
        }
        assert_eq!(w.timeout(&mut |f| out.push(f)), Timer::Stop);
        assert_eq!(out, [5, 7, 8]);
        // Next in-order frame continues from 9.
        w.push(9, 9, &mut |f| out.push(f));
        assert_eq!(out.last(), Some(&9));
    }

    #[test]
    fn old_frames_delivered_duplicates_dropped_wrap_and_jump() {
        let mut w = ReorderWindow::<u16, 16>::new();
        let mut out = StdVec::new();
        for s in [4094, 4095, 0, 1] {
            w.push(s, s, &mut |f| out.push(f));
        }
        assert_eq!(out, [4094, 4095, 0, 1], "wrap at 4096");
        w.push(3, 3, &mut |f| out.push(f));
        w.push(3, 33, &mut |f| out.push(f)); // duplicate of buffered 3
        w.push(1, 1, &mut |f| out.push(f)); // old: delivered (driver)
        assert_eq!(out[4..], [1]);
        // Jump beyond the window: window slides, 3 is now old and released.
        w.push(200, 200, &mut |f| out.push(f));
        w.timeout(&mut |f| out.push(f));
        assert_eq!(out[5..], [3, 200]);
    }

    #[test]
    fn full_window_never_loses_frames() {
        let mut w = ReorderWindow::<u16, 2>::new();
        let mut out = StdVec::new();
        for s in [0, 2, 3, 4] {
            w.push(s, s, &mut |f| out.push(f));
        }
        assert_eq!(out.len() + w.buffered(), 4);
    }
}
