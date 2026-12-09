//! Stopwatch for the stages of a dongle bring-up
//! (`docs/plans/common/wifi-review.md` S5: how long a dongle takes to come
//! up has never been measured, and the arithmetic from the code spans
//! seconds between the chips). No I/O: the caller logs the laps, and the
//! release images keep only `warn` and `error`, so the lines show up in a
//! development image (`make build-v1b V1B_LOG=dev`).

use embassy_time::Instant;

/// Laps of one bring-up.
pub struct Stages {
    start: Instant,
    last: Instant,
}

impl Stages {
    /// Start both clocks now.
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last: now,
        }
    }

    /// Milliseconds since the previous lap (or since the start).
    pub fn lap(&mut self) -> u64 {
        let now = Instant::now();
        let ms = now.saturating_duration_since(self.last).as_millis();
        self.last = now;
        ms
    }

    /// Milliseconds since the start (the laps may miss a millisecond each
    /// to truncation, so this is the number to trust for the total).
    #[must_use]
    pub fn total(&self) -> u64 {
        self.start.elapsed().as_millis()
    }
}

impl Default for Stages {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lap measures the time since the previous one, the total since the
    /// start (the host time driver runs on the real clock).
    #[test]
    fn laps_and_total() {
        let mut s = Stages::new();
        let spin = |from: Instant, ms: u64| while from.elapsed().as_millis() < ms {};
        let t0 = Instant::now();
        spin(t0, 3);
        let first = s.lap();
        assert!(first >= 3, "{first} ms");
        let t1 = Instant::now();
        spin(t1, 3);
        let second = s.lap();
        assert!(second >= 3, "{second} ms");
        // The second lap starts where the first ended, not at the start.
        assert!(second < first + 3, "{first} then {second} ms");
        assert!(s.total() >= first + second, "total {} ms", s.total());
    }
}
