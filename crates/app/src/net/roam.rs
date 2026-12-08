//! When a station looks for a better AP of its network on its own
//! (`docs/plans/common/wifi-review.md` F2, F6): a moving average of the
//! AP's signal, a threshold with hysteresis on that average, at most one
//! roaming scan per interval, and a candidate only when it is clearly
//! stronger than the average. Pure and host-tested; the `SoftMAC` station
//! of v1b (one beacon mean per supervision period) and the ESP32-C6 (the
//! driver's RSSI once per period) feed it samples.

use embassy_time::{Duration, Instant};

/// Tuning of [`Roaming`] (see [`SME_ROAM`], [`ESP_ROAM`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoamConfig {
    /// A roaming scan is wanted once the average falls below this (dBm) ...
    pub threshold: i8,
    /// ... and stays wanted until it rises above `threshold + hysteresis`.
    pub hysteresis: u8,
    /// A candidate must be this much (dB) stronger than the average.
    pub delta: u8,
    /// At most one roaming scan per this interval (also after a roam).
    pub scan_interval: Duration,
    /// Samples of a new association before the first decision.
    pub min_samples: u8,
    /// Weight of a new sample in the average: `1 / 2^shift`.
    pub shift: u8,
}

/// The `SoftMAC` station (v1b RTL8811AU / RTL8852BU): one sample per 1 s
/// period, already the mean of that period's beacons (about ten), so a
/// light average (half weight) reacts in a few seconds.
pub const SME_ROAM: RoamConfig = RoamConfig {
    threshold: -70,
    hysteresis: 5,
    delta: 8,
    scan_interval: Duration::from_secs(10),
    min_samples: 2,
    shift: 1,
};

/// ESP32-C6: the IDF driver's RSSI once per period; untested on hardware,
/// so conservative: lower threshold, larger margin, rarer scans (a scan
/// while connected and a reconnect cost more there).
pub const ESP_ROAM: RoamConfig = RoamConfig {
    threshold: -75,
    hysteresis: 5,
    delta: 10,
    scan_interval: Duration::from_secs(30),
    min_samples: 5,
    shift: 2,
};

/// An AP of the network seen in a roaming scan (its SSID and security
/// already checked by the caller: no open twin with a passphrase, W1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
}

/// Roaming state of one station (kept across associations: the scan
/// interval also spaces roams).
#[derive(Clone, Debug)]
pub struct Roaming {
    cfg: RoamConfig,
    /// Average in 1/16 dBm.
    avg: i32,
    samples: u8,
    /// Below the threshold, not yet back above it plus the hysteresis.
    low: bool,
    last_scan: Option<Instant>,
}

impl Roaming {
    #[must_use]
    pub const fn new(cfg: RoamConfig) -> Self {
        Self {
            cfg,
            avg: 0,
            samples: 0,
            low: false,
            last_scan: None,
        }
    }

    /// A new association: the average starts over (the scan interval
    /// keeps running).
    pub fn reset(&mut self) {
        self.avg = 0;
        self.samples = 0;
        self.low = false;
    }

    /// The average (dBm), once there is a sample.
    #[must_use]
    pub fn average(&self) -> Option<i8> {
        if self.samples == 0 {
            return None;
        }
        // Round to the nearest dBm.
        i8::try_from((self.avg + 8).div_euclid(16)).ok()
    }

    /// One signal sample of the AP (dBm) at `now`: `true` when a roaming
    /// scan is due (the caller scans, then [`Roaming::worth`]).
    pub fn sample(&mut self, rssi: i8, now: Instant) -> bool {
        let x = i32::from(rssi) * 16;
        if self.samples == 0 {
            self.avg = x;
        } else {
            self.avg += (x - self.avg) >> self.cfg.shift;
        }
        self.samples = self.samples.saturating_add(1);
        let Some(avg) = self.average() else {
            return false;
        };
        if avg < self.cfg.threshold {
            self.low = true;
        } else if i16::from(avg) >= i16::from(self.cfg.threshold) + i16::from(self.cfg.hysteresis) {
            self.low = false;
        }
        let due = self.low
            && self.samples >= self.cfg.min_samples
            && self
                .last_scan
                .is_none_or(|t| now.saturating_duration_since(t) >= self.cfg.scan_interval);
        if due {
            self.last_scan = Some(now);
        }
        due
    }

    /// A candidate seen at `rssi` (dBm) is worth moving to: at least
    /// `delta` above the average.
    #[must_use]
    pub fn worth(&self, rssi: i8) -> bool {
        self.average()
            .is_some_and(|a| i16::from(rssi) >= i16::from(a) + i16::from(self.cfg.delta))
    }

    /// The AP to move to among `seen`: the strongest one other than
    /// `current`, when it is [`Roaming::worth`] it.
    pub fn pick(
        &self,
        current: Option<[u8; 6]>,
        seen: impl IntoIterator<Item = Seen>,
    ) -> Option<Seen> {
        seen.into_iter()
            .filter(|s| Some(s.bssid) != current)
            .max_by_key(|s| s.rssi)
            .filter(|s| self.worth(s.rssi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> Instant {
        Instant::from_secs(1000 + s)
    }

    /// F2: one weak sample does not trigger a scan; a falling average
    /// does, once per interval; hysteresis keeps it wanted until the signal
    /// is clearly back.
    #[test]
    fn average_threshold_hysteresis_interval() {
        let mut r = Roaming::new(SME_ROAM);
        assert!(!r.sample(-60, at(0)));
        assert!(!r.sample(-60, at(1)));
        // One weak period: the average stays above the threshold.
        assert!(!r.sample(-78, at(2)));
        assert_eq!(r.average(), Some(-69));
        // Back up, then a lasting drop.
        assert!(!r.sample(-60, at(3)));
        assert!(!r.sample(-60, at(4)));
        let mut first = None;
        for s in 5..12 {
            if r.sample(-80, at(s)) {
                first = Some(s);
                break;
            }
        }
        let first = first.unwrap_or(0);
        assert!(
            (5..=8).contains(&first),
            "scan after a lasting drop: {first}"
        );
        // Still low: the next scan only after the interval.
        assert!(!r.sample(-80, at(first + 1)));
        assert!(r.sample(-80, at(first + 10)));
        // Recovering to just above the threshold is not enough
        // (hysteresis): still wanted after the interval ...
        for s in 0..6 {
            let _ = r.sample(-68, at(first + 11 + s));
        }
        assert!(r.sample(-68, at(first + 30)));
        // ... until it is above threshold + hysteresis.
        for s in 0..6 {
            let _ = r.sample(-60, at(first + 31 + s));
        }
        assert!(!r.sample(-60, at(first + 60)));
    }

    /// F6: the strongest other AP, only with the margin over the average.
    #[test]
    fn pick_the_strongest_other_ap_with_margin() {
        let mut r = Roaming::new(ESP_ROAM);
        for s in 0..5 {
            let _ = r.sample(-80, at(s));
        }
        let ap = |b: u8, rssi: i8| Seen {
            bssid: [b; 6],
            channel: b,
            rssi,
        };
        let cur = Some([1; 6]);
        // The current AP looks strong in the scan: not a target.
        assert_eq!(r.pick(cur, [ap(1, -50), ap(6, -75)]), None);
        assert_eq!(
            r.pick(cur, [ap(1, -50), ap(6, -66), ap(11, -69)]),
            Some(ap(6, -66))
        );
        assert_eq!(r.pick(cur, [ap(11, -71)]), None, "below the margin");
    }

    #[test]
    fn worth_needs_the_margin_over_the_average() {
        let mut r = Roaming::new(ESP_ROAM);
        assert!(!r.worth(-20), "no average yet");
        for s in 0..5 {
            let _ = r.sample(-78, at(s));
        }
        assert!(r.worth(-68));
        assert!(!r.worth(-69));
        // A new association: nothing decided before `min_samples`.
        r.reset();
        assert_eq!(r.average(), None);
        for s in 0..4 {
            assert!(!r.sample(-90, at(100 + s)), "settling");
        }
        assert!(r.sample(-90, at(104)));
    }
}
