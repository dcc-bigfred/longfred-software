//! Battery thresholds for the USB Wi-Fi dongle (plan v1b §6.6, 002 §4.1).
//!
//! The dongle draws up to ~300 mA from the boost converter; below 3.35 V under
//! load the cell is nearly empty and the boost may brown out the board.
//! Switching the port on is harder on the cell than running it: charging the
//! port capacitors takes `/SYS` from a 3.2–3.3 V cell down to ~2.5 V
//! (simulation, plan v1b 010 §6.4). So the port is switched on only from
//! 3.5 V, or when charging, and a running port is cut below 3.35 V. Between
//! the two it stays as it is.
//!
//! The decision uses the median of the last three samples (one sagging sample
//! does not cut Wi-Fi). LocoNet keeps working on a low battery.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;

/// Cut a running port below this median (mV, under load).
pub const CUT_MV: u16 = 3350;
/// Switch the port on only from this median (mV).
pub const START_MV: u16 = 3500;

/// What the cell allows the expansion port to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortBattery {
    /// Not measured yet: do not switch the port on.
    #[default]
    Unknown,
    /// Below [`CUT_MV`]: the port has to be off.
    Low,
    /// Between the thresholds: a running port stays on, but none is started.
    Hold,
    /// From [`START_MV`], or charging: the port may be switched on.
    Good,
}

impl PortBattery {
    /// The port may be switched on.
    #[must_use]
    pub const fn may_start(self) -> bool {
        matches!(self, Self::Good)
    }

    /// A port that is on may stay on.
    #[must_use]
    pub const fn may_run(self) -> bool {
        !matches!(self, Self::Low)
    }
}

/// Battery state for the dongle (power task → USB port FSM).
pub static PORT_BATTERY: Watch<CriticalSectionRawMutex, PortBattery, 2> =
    Watch::new_with(PortBattery::Unknown);

/// Median-of-three gate.
#[derive(Clone, Debug, Default)]
pub struct WifiBatteryGate {
    samples: [u16; 3],
    count: usize,
    state: PortBattery,
}

impl WifiBatteryGate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            samples: [0; 3],
            count: 0,
            state: PortBattery::Unknown,
        }
    }

    #[must_use]
    pub const fn state(&self) -> PortBattery {
        self.state
    }

    /// `true` when the caller should take two quick samples (300 ms apart)
    /// after this one instead of waiting: the first measurement after boot,
    /// or a sample low enough to cut the port.
    #[must_use]
    pub const fn wants_confirmation(&self, mv: u16) -> bool {
        match self.state {
            PortBattery::Unknown => true,
            PortBattery::Low => false,
            PortBattery::Hold | PortBattery::Good => mv < CUT_MV,
        }
    }

    /// Feed one sample; returns the new state.
    pub fn on_sample(&mut self, mv: u16, charging: bool) -> PortBattery {
        if charging {
            self.state = PortBattery::Good;
            self.count = 0;
            return self.state;
        }
        self.samples.rotate_left(1);
        self.samples[2] = mv;
        self.count = (self.count + 1).min(3);
        if self.count == 3 {
            let mut s = self.samples;
            s.sort_unstable();
            self.state = match s[1] {
                ..CUT_MV => PortBattery::Low,
                START_MV.. => PortBattery::Good,
                _ => PortBattery::Hold,
            };
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(samples: &[u16]) -> PortBattery {
        let mut g = WifiBatteryGate::new();
        for &mv in samples {
            g.on_sample(mv, false);
        }
        g.state()
    }

    #[test]
    fn nothing_starts_before_the_cell_is_measured() {
        for samples in [&[][..], &[3900], &[3900, 3900]] {
            assert_eq!(after(samples), PortBattery::Unknown);
        }
        assert!(!PortBattery::Unknown.may_start());
        assert_eq!(after(&[3900, 3900, 3900]), PortBattery::Good);
    }

    #[test]
    fn single_sag_does_not_cut() {
        for samples in [&[3700, 3700, 3200][..], &[3700, 3200, 3690]] {
            assert_eq!(after(samples), PortBattery::Good);
        }
    }

    #[test]
    fn thresholds() {
        for (mv, expected) in [
            (3200, PortBattery::Low),
            (3349, PortBattery::Low),
            (3350, PortBattery::Hold),
            (3499, PortBattery::Hold),
            (3500, PortBattery::Good),
        ] {
            assert_eq!(after(&[mv; 3]), expected, "{mv} mV");
        }
        assert!(PortBattery::Hold.may_run() && !PortBattery::Hold.may_start());
        assert!(!PortBattery::Low.may_run() && !PortBattery::Low.may_start());
    }

    #[test]
    fn charging_restores_immediately() {
        let mut g = WifiBatteryGate::new();
        for mv in [3300; 3] {
            g.on_sample(mv, false);
        }
        assert_eq!(g.state(), PortBattery::Low);
        assert_eq!(g.on_sample(3300, true), PortBattery::Good);
        // Unplugged again: needs three fresh samples to cut.
        assert_eq!(g.on_sample(3300, false), PortBattery::Good);
        assert_eq!(g.on_sample(3300, false), PortBattery::Good);
        assert_eq!(g.on_sample(3300, false), PortBattery::Low);
    }

    #[test]
    fn confirmation_hint() {
        let mut g = WifiBatteryGate::new();
        assert!(g.wants_confirmation(3900), "first measurement");
        for mv in [3900; 3] {
            g.on_sample(mv, false);
        }
        assert!(g.wants_confirmation(3349));
        assert!(!g.wants_confirmation(3350));
        for mv in [3300; 3] {
            g.on_sample(mv, false);
        }
        assert!(!g.wants_confirmation(3300), "already cut");
    }
}
