//! Memory of the last selected locomotive (plan `common/fast-boot.md` B6-B9).
//!
//! I/O-free: the domain feeds it the current slot and the time, it says what
//! to store and which locomotive must never be taken over without asking.

use longfred_proto::command::LocoId;
use longfred_proto::model::{MAX_THROTTLES, throttle_char};
use longfred_proto::persist::SavedLoco;

use super::state::parse_acquire_addr;

/// The selection must stay this long before it is stored (scrolling the
/// list must not wear the flash).
pub const SAVE_DELAY_MS: u64 = 2_000;

/// Canonical `S3` / `L1234` text.
type Addr = heapless::String<8>;

/// A saved or selected address as a locomotive; none for address 0.
#[must_use]
pub fn parse_saved(addr: &str) -> Option<LocoId> {
    parse_acquire_addr(addr).filter(|l| l.addr > 0)
}

fn canonical(addr: &str) -> Option<Addr> {
    parse_saved(addr).map(LocoId::to_wire)
}

/// State of the last-locomotive feature.
#[derive(Debug, Default)]
pub struct LastLoco {
    /// What NVS holds (known once, from the first loaded record).
    saved: Option<Addr>,
    saved_known: bool,
    /// Lead locomotive of the current slot and since when it is selected.
    candidate: Option<(Addr, u64)>,
    /// The restore was tried in this run.
    restore_done: bool,
    /// Restored locomotive that must not be taken over without asking.
    restoring: Option<(usize, Addr)>,
    /// A take-over of this throttle's locomotive is undecided.
    steal_open: [bool; MAX_THROTTLES],
}

impl LastLoco {
    /// The record just loaded from NVS. Only the first one counts: later ones
    /// may predate a store that is still in flight.
    pub fn loaded(&mut self, locos: &[SavedLoco]) {
        if !self.saved_known {
            self.saved_known = true;
            self.saved = locos.first().and_then(|l| canonical(l.addr.as_str()));
        }
    }

    /// The saved locomotive to restore.
    #[must_use]
    pub fn saved_loco(locos: &[SavedLoco]) -> Option<LocoId> {
        locos.first().and_then(|l| parse_saved(l.addr.as_str()))
    }

    /// `true` once per run: the first connection may restore.
    pub fn begin_restore(&mut self) -> bool {
        !core::mem::replace(&mut self.restore_done, true)
    }

    /// Entry to store for the lead locomotive of the current slot, once it
    /// has been selected for [`SAVE_DELAY_MS`], differs from the stored one,
    /// the session is up and no take-over is undecided.
    pub fn track(
        &mut self,
        lead: Option<&str>,
        throttle: usize,
        connected: bool,
        now_ms: u64,
    ) -> Option<SavedLoco> {
        let Some(addr) = lead.and_then(canonical) else {
            self.candidate = None;
            return None;
        };
        let since = match &self.candidate {
            Some((a, since)) if *a == addr => *since,
            _ => {
                self.candidate = Some((addr.clone(), now_ms));
                now_ms
            }
        };
        let open = self.steal_open.get(throttle).copied().unwrap_or(false);
        if !connected || open || now_ms.saturating_sub(since) < SAVE_DELAY_MS {
            return None;
        }
        if self.saved.as_ref() == Some(&addr) {
            return None;
        }
        Some(SavedLoco {
            throttle: throttle_char(throttle) as u8,
            slot: 0,
            addr,
        })
    }

    /// `loco` went to the storage task.
    pub fn stored(&mut self, loco: &SavedLoco) {
        self.saved = canonical(loco.addr.as_str());
    }

    /// `addr` on `throttle` came from the restore.
    pub fn set_restoring(&mut self, throttle: usize, loco: LocoId) {
        self.restoring = Some((throttle, loco.to_wire()));
    }

    /// The restored locomotive is the one in question.
    #[must_use]
    pub fn is_restoring(&self, throttle: usize, addr: &str) -> bool {
        self.restoring
            .as_ref()
            .is_some_and(|(t, a)| *t == throttle && canonical(addr).is_some_and(|c| c == *a))
    }

    /// Operator's choice, acquired or gone: the restore no longer applies.
    pub fn clear_restoring(&mut self, throttle: usize) {
        if self.restoring.as_ref().is_some_and(|(t, _)| *t == throttle) {
            self.restoring = None;
        }
    }

    /// The server asked about a take-over on `throttle`.
    pub fn open_steal(&mut self, throttle: usize) {
        if let Some(open) = self.steal_open.get_mut(throttle) {
            *open = true;
        }
    }

    /// Decided, acquired or gone.
    pub fn close_steal(&mut self, throttle: usize) {
        if let Some(open) = self.steal_open.get_mut(throttle) {
            *open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(addr: &str) -> SavedLoco {
        let mut a = Addr::new();
        let _ = a.push_str(addr);
        SavedLoco {
            throttle: b'0',
            slot: 0,
            addr: a,
        }
    }

    #[test]
    fn stores_after_the_delay_only() {
        let mut m = LastLoco::default();
        assert!(m.track(Some("S3"), 0, true, 1_000).is_none());
        assert!(
            m.track(Some("S3"), 0, true, 1_000 + SAVE_DELAY_MS - 1)
                .is_none()
        );
        let s = m.track(Some("S3"), 0, true, 1_000 + SAVE_DELAY_MS);
        let s = s.unwrap();
        assert_eq!((s.throttle, s.addr.as_str()), (b'0', "S3"));
    }

    #[test]
    fn scrolling_restarts_the_delay() {
        let mut m = LastLoco::default();
        assert!(m.track(Some("S3"), 0, true, 0).is_none());
        assert!(m.track(Some("S4"), 0, true, 1_500).is_none());
        assert!(m.track(Some("S4"), 0, true, 2_000).is_none());
        assert!(m.track(Some("S4"), 0, true, 3_500).is_some());
    }

    #[test]
    fn the_stored_address_is_not_stored_again() {
        let mut m = LastLoco::default();
        m.loaded(&[saved("S3")]);
        assert!(m.track(Some("S3"), 0, true, 0).is_none());
        assert!(m.track(Some("S3"), 0, true, 9_000).is_none());
        let s = m.track(Some("S4"), 0, true, 9_000);
        assert!(s.is_none());
        let s = m.track(Some("S4"), 0, true, 11_000);
        m.stored(&s.unwrap());
        assert!(m.track(Some("S4"), 0, true, 20_000).is_none());
    }

    #[test]
    fn a_later_record_does_not_forget_what_was_stored() {
        let mut m = LastLoco::default();
        m.loaded(&[]);
        m.stored(&saved("S4"));
        m.loaded(&[]);
        assert!(m.track(Some("S4"), 0, true, 9_000).is_none());
    }

    #[test]
    fn nothing_is_stored_without_a_session_or_with_an_open_steal() {
        let mut m = LastLoco::default();
        assert!(m.track(Some("S3"), 0, false, 0).is_none());
        assert!(m.track(Some("S3"), 0, false, 5_000).is_none());
        m.open_steal(0);
        assert!(m.track(Some("S3"), 0, true, 6_000).is_none());
        m.close_steal(0);
        assert!(m.track(Some("S3"), 0, true, 6_050).is_some());
    }

    #[test]
    fn losing_the_loco_keeps_the_stored_one() {
        let mut m = LastLoco::default();
        m.loaded(&[saved("S3")]);
        assert!(m.track(None, 0, true, 0).is_none());
        assert_eq!(m.saved.as_ref().map(|a| a.as_str()), Some("S3"));
    }

    #[test]
    fn long_address_keeps_its_letter() {
        let mut m = LastLoco::default();
        let _ = m.track(Some("L100"), 0, true, 0);
        let s = m.track(Some("L100"), 0, true, SAVE_DELAY_MS);
        assert_eq!(s.map(|s| s.addr.as_str().len()), Some(4));
    }

    #[test]
    fn restore_runs_once() {
        let mut m = LastLoco::default();
        assert!(m.begin_restore());
        assert!(!m.begin_restore());
    }

    #[test]
    fn old_digit_entries_parse() {
        assert_eq!(
            LastLoco::saved_loco(&[saved("3")]).map(|l| (l.addr, l.long)),
            Some((3, false))
        );
        assert_eq!(
            LastLoco::saved_loco(&[saved("1234")]).map(|l| (l.addr, l.long)),
            Some((1234, true))
        );
        assert_eq!(
            LastLoco::saved_loco(&[saved("L100")]).map(|l| (l.addr, l.long)),
            Some((100, true))
        );
        assert!(LastLoco::saved_loco(&[saved("0")]).is_none());
    }
}
