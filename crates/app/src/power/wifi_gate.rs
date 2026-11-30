//! Battery threshold for the USB Wi-Fi dongle (plan v1b §6.6, 002 §4.1).
//!
//! The dongle draws up to ~300 mA from the boost converter; below 3.35 V under
//! load the cell is nearly empty and the boost may brown out the board. The
//! decision uses the median of the last three samples (one sagging sample does
//! not cut Wi-Fi) and has hysteresis: back on at ≥ 3.5 V or when charging.
//! LocoNet keeps working on a low battery.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;

/// Cut the port below this median (mV, under load).
pub const CUT_MV: u16 = 3350;
/// Allow the port again from this median (mV).
pub const RESUME_MV: u16 = 3500;

/// `true` while the battery may feed the dongle (power task → USB port FSM).
pub static WIFI_POWER_OK: Watch<CriticalSectionRawMutex, bool, 2> = Watch::new_with(true);

/// Median-of-three hysteresis gate.
#[derive(Clone, Debug)]
pub struct WifiBatteryGate {
    samples: [u16; 3],
    count: usize,
    ok: bool,
}

impl Default for WifiBatteryGate {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiBatteryGate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            samples: [0; 3],
            count: 0,
            ok: true,
        }
    }

    #[must_use]
    pub const fn ok(&self) -> bool {
        self.ok
    }

    /// `true` when the latest sample is low enough that the caller should take
    /// two quick confirmation samples (300 ms apart) instead of waiting.
    #[must_use]
    pub const fn wants_confirmation(&self, mv: u16) -> bool {
        self.ok && mv < CUT_MV
    }

    /// Feed one sample; returns the new state.
    pub fn on_sample(&mut self, mv: u16, charging: bool) -> bool {
        if charging {
            self.ok = true;
            self.count = 0;
            return true;
        }
        self.samples.rotate_left(1);
        self.samples[2] = mv;
        self.count = (self.count + 1).min(3);
        if self.count == 3 {
            let mut s = self.samples;
            s.sort_unstable();
            let median = s[1];
            if self.ok && median < CUT_MV {
                self.ok = false;
            } else if !self.ok && median >= RESUME_MV {
                self.ok = true;
            }
        }
        self.ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_sag_does_not_cut() {
        let mut g = WifiBatteryGate::new();
        for mv in [3700, 3200, 3700, 3690] {
            assert!(g.on_sample(mv, false));
        }
    }

    #[test]
    fn median_below_cut_then_hysteresis() {
        let mut g = WifiBatteryGate::new();
        for mv in [3400, 3340, 3330] {
            g.on_sample(mv, false);
        }
        assert!(!g.ok());
        for mv in [3450, 3460, 3480] {
            assert!(!g.on_sample(mv, false), "below resume threshold");
        }
        for mv in [3500, 3510] {
            g.on_sample(mv, false);
        }
        assert!(g.ok());
    }

    #[test]
    fn charging_restores_immediately() {
        let mut g = WifiBatteryGate::new();
        for mv in [3300, 3300, 3300] {
            g.on_sample(mv, false);
        }
        assert!(!g.ok());
        assert!(g.on_sample(3300, true));
        // Unplugged again: needs three fresh samples to cut.
        assert!(g.on_sample(3300, false));
        assert!(g.on_sample(3300, false));
        assert!(!g.on_sample(3300, false));
    }

    #[test]
    fn confirmation_hint() {
        let g = WifiBatteryGate::new();
        assert!(g.wants_confirmation(3349));
        assert!(!g.wants_confirmation(3350));
    }
}
