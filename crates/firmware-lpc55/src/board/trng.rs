//! LPC55S69 true random number generator (RNG block at `0x4003_A000`).
//!
//! Procedure as in the NXP `MCUXpresso` `fsl_rng` driver for LPC55 (UM11126
//! ch. "RNG"): power the ring oscillators (`PDRUNCFG0.PDEN_RNG`), clock the
//! block (`AHBCLKCTRL2.RNG`), select the 4th internal clock for the χ²
//! on-line test, wait until min χ² ≤ max χ², and raise `SHIFT4X` until max
//! χ² ≤ 4 (enough entropy per refill). Each word is read only after
//! `REFRESH_CNT` reached 31 (fresh entropy since the previous read).
//! [DO WERYFIKACJI na płytce: czas akumulacji, wartości χ².]
//!
//! Used for the device id, the Soft-AP password and network seeds, the WPA
//! nonces and the WPA3-SAE scalars ([`Trng::seed`]: refused when degraded).

use embassy_nxp::pac;

/// Upper bound for every busy-wait (a stuck block must not hang the boot).
const SPIN_LIMIT: u32 = 2_000_000;
/// Max χ² considered healthy (NXP driver threshold).
const MAX_CHI_SQ: u8 = 4;
/// Largest `SHIFT4X` value (3-bit field).
const MAX_SHIFT4X: u8 = 7;

/// The hardware RNG (single instance).
pub struct Trng {
    healthy: bool,
}

fn spin_until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..SPIN_LIMIT {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn max_chi() -> u8 {
    pac::RNG.online_test_val().read().max_chi_squared()
}

impl Trng {
    /// Power, clock and condition the RNG. Logs an error when the on-line
    /// test does not settle; [`Trng::next_u32`] still returns raw RNG words
    /// then (mixed with the tick counter), never a constant.
    #[must_use]
    pub fn new() -> Self {
        // Writes of ones clear the matching power-down bits (bit 22: RNG).
        pac::PMC
            .pdruncfgclr0()
            .write(|w| w.set_pdruncfgclr0(1 << 22));
        pac::SYSCON.ahbclkctrl2().modify(|w| w.set_rng(true));

        pac::RNG.counter_cfg().modify(|w| w.set_clock_sel(4));
        pac::RNG.online_test_cfg().write(|w| w.set_activate(true));
        let mut healthy = spin_until(|| {
            let v = pac::RNG.online_test_val().read();
            v.min_chi_squared() <= v.max_chi_squared()
        });
        let mut shift = pac::RNG.counter_cfg().read().shift4x();
        while healthy && max_chi() > MAX_CHI_SQ {
            if shift >= MAX_SHIFT4X {
                healthy = false;
                break;
            }
            shift += 1;
            pac::RNG.counter_cfg().modify(|w| w.set_shift4x(shift));
            // Restart the statistics with the new refill ratio.
            pac::RNG.online_test_cfg().write(|w| w.set_activate(false));
            pac::RNG.online_test_cfg().write(|w| w.set_activate(true));
            healthy = spin_until(|| {
                let v = pac::RNG.online_test_val().read();
                v.min_chi_squared() <= v.max_chi_squared()
            });
        }
        if healthy {
            log::info!("trng: ready (shift4x {shift}, max chi2 {})", max_chi());
        } else {
            log::error!("trng: on-line test did not settle (max chi2 {})", max_chi());
        }
        Self { healthy }
    }

    /// `false` when the on-line test failed at start.
    #[must_use]
    pub fn healthy(&self) -> bool {
        self.healthy
    }

    /// 32 bytes for secrets that must not be predictable (WPA3-SAE
    /// scalars: a guessable one reveals the password element): `None` when
    /// the on-line test failed at start or a word came without fresh
    /// entropy. Never the degraded words of [`Trng::next_u32`].
    pub fn seed(&mut self) -> Option<[u8; 32]> {
        if !self.healthy {
            return None;
        }
        let mut s = [0u8; 32];
        for c in s.chunks_exact_mut(4) {
            if !spin_until(|| pac::RNG.counter_val().read().refresh_cnt() >= 31) {
                return None;
            }
            let word = pac::RNG.random_number().read().random_number();
            c.copy_from_slice(&word.to_le_bytes());
        }
        Some(s)
    }

    /// One 32-bit word with fresh entropy.
    pub fn next_u32(&mut self) -> u32 {
        let fresh = spin_until(|| pac::RNG.counter_val().read().refresh_cnt() >= 31);
        let word = pac::RNG.random_number().read().random_number();
        if fresh && self.healthy {
            word
        } else {
            // Degraded: never return a stuck value.
            #[allow(clippy::cast_possible_truncation)]
            let ticks = embassy_time::Instant::now().as_ticks() as u32;
            word ^ ticks.rotate_left(13)
        }
    }
}

impl Default for Trng {
    fn default() -> Self {
        Self::new()
    }
}

impl longfred_app::storage::Entropy for Trng {
    fn next_u32(&mut self) -> u32 {
        Trng::next_u32(self)
    }
}
