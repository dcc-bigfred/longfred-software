//! Driving lock-out after electrical disturbances (plan v1b §8.5, 002 §5.6).
//!
//! Drivers call [`report`] on an I²C error, expander re-configuration, USB
//! loss, BOD or a burst of LocoNet framing errors. For [`QUIET`] afterwards
//! the domain ignores speed and direction changes, so a glitch that corrupts
//! an input read cannot move a train. Stop and `EStop` always pass.

use crate::domain::actions::Action;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant};

/// Lock-out after the last disturbance.
pub const QUIET: Duration = Duration::from_millis(100);

/// Time of the most recent disturbance (drivers → domain).
pub static DISTURBANCE: Signal<CriticalSectionRawMutex, Instant> = Signal::new();

/// Report a disturbance now (any task, any time).
pub fn report() {
    DISTURBANCE.signal(Instant::now());
}

/// What the lock-out does with an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Drop,
    /// Stop part only (reverse-through-zero shortcuts).
    StopOnly,
}

/// Lock-out window state (owned by the domain).
#[derive(Clone, Copy, Debug, Default)]
pub struct Gate {
    until: Option<Instant>,
}

impl Gate {
    /// Extend the window to `at + QUIET`.
    pub fn note(&mut self, at: Instant) {
        let end = at + QUIET;
        if self.until.is_none_or(|u| u < end) {
            self.until = Some(end);
        }
    }

    /// Take a pending [`DISTURBANCE`] report, if any.
    pub fn poll_signal(&mut self) {
        if let Some(at) = DISTURBANCE.try_take() {
            self.note(at);
        }
    }

    #[must_use]
    pub fn active(&self, now: Instant) -> bool {
        self.until.is_some_and(|u| now < u)
    }

    /// Classify `action` at `now`.
    #[must_use]
    pub fn check(&self, action: Action, now: Instant) -> Verdict {
        if !self.active(now) {
            return Verdict::Pass;
        }
        match action {
            Action::SpeedUp
            | Action::SpeedUpFast
            | Action::SpeedDown
            | Action::SpeedDownFast
            | Action::DirectionToggle
            | Action::DirectionForward
            | Action::DirectionReverse => Verdict::Drop,
            Action::SpeedSet(v) if v > 0 => Verdict::Drop,
            Action::SpeedStopThenToggleDirection => Verdict::StopOnly,
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_blocks_driving_but_not_stops() {
        let t0 = Instant::from_millis(1_000);
        let mut g = Gate::default();
        assert_eq!(g.check(Action::SpeedUp, t0), Verdict::Pass);
        g.note(t0);
        let inside = t0 + Duration::from_millis(50);
        for a in [
            Action::SpeedUp,
            Action::SpeedDownFast,
            Action::SpeedSet(40),
            Action::DirectionForward,
            Action::DirectionToggle,
        ] {
            assert_eq!(g.check(a, inside), Verdict::Drop, "{a:?}");
        }
        for a in [
            Action::SpeedStop,
            Action::SpeedSet(0),
            Action::EStop,
            Action::EStopCurrentLoco,
        ] {
            assert_eq!(g.check(a, inside), Verdict::Pass, "{a:?}");
        }
        assert_eq!(
            g.check(Action::SpeedStopThenToggleDirection, inside),
            Verdict::StopOnly
        );
        assert_eq!(g.check(Action::SpeedUp, t0 + QUIET), Verdict::Pass);
    }

    #[test]
    fn later_report_extends_earlier_does_not_shorten() {
        let t0 = Instant::from_millis(5_000);
        let mut g = Gate::default();
        g.note(t0 + Duration::from_millis(80));
        g.note(t0);
        assert!(g.active(t0 + Duration::from_millis(150)));
        assert!(!g.active(t0 + Duration::from_millis(180)));
    }
}
