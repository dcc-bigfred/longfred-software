//! Driver overlay (plan v1b §5.3, D36, D37): code of the RTL8852BU driver
//! (image `longfred-v1b-ax`) that runs from SRAMX and SRAM4 and is kept in
//! U2 instead of the internal flash, in two phases that take turns in the
//! same RAM (`memory.x`):
//!
//! - [`Phase::Start`] (`.ovl_start_x`, `.ovl_start_4`, linked at the secure
//!   aliases): the probe and the start (`probe::probe`, `chip::start`,
//!   firmware download, power, DMAC, start calibrations);
//! - [`Phase::Run`] (`.ovl_run_x`, `.ovl_run_4`): channel, calibrations per
//!   channel, TSSI, role — what the runtime calls after the start.
//!
//! The `.ovl` file in U2 is both phases in that order; [`ensure_phase`]
//! copies one of them in and checks its SHA-256 against the digest that
//! `longfred-image-tool seal` wrote into the image after linking (one per
//! phase, plus [`digest`] of the whole file, which names the file in U2).
//!
//! Rule (checked by `longfred-image-tool overlay-refs`): only the AX dongle
//! session calls into the overlay, each phase after [`ensure_phase`] for
//! it, and neither phase refers to the other one (also not through resident
//! code). The session switches phases only where no code of the phase being
//! replaced runs or is suspended: "start" at the beginning of a bring-up
//! (the previous session has ended), "run" once `chip::start` returned.
//! In the other images all sections are empty and [`digest`] is `None`.

// Linker symbols of the overlay regions, the sealed digest statics and the
// raw RAM slices the overlay is copied into.
#![allow(unsafe_code)]

use core::sync::atomic::{AtomicU8, Ordering};

use longfred_app::overlay::{self, LoadError};
use longfred_app::storage::ab::NorFlash;

/// SHA-256 of the whole overlay file, sealed into the image after linking
/// (all zero in an unsealed build). Read volatile: the compiler must not
/// fold the zeros. Only the AX image has an overlay; elsewhere neither
/// static exists and [`digest`] is `None` at compile time.
#[cfg(feature = "wifi-rtl8852b")]
#[unsafe(no_mangle)]
#[used]
static LF_OVERLAY_DIGEST: [u8; 32] = [0; 32];

/// SHA-256 of each phase ([`Phase::Start`], [`Phase::Run`]), sealed with
/// [`LF_OVERLAY_DIGEST`].
#[cfg(feature = "wifi-rtl8852b")]
#[unsafe(no_mangle)]
#[used]
static LF_OVERLAY_PHASES: [[u8; 32]; 2] = [[0; 32]; 2];

#[cfg(feature = "wifi-rtl8852b")]
unsafe extern "C" {
    static mut __sovl_start_x: u8;
    static __eovl_start_x: u8;
    static mut __sovl_start_4: u8;
    static __eovl_start_4: u8;
    static mut __sovl_run_x: u8;
    static __eovl_run_x: u8;
    static mut __sovl_run_4: u8;
    static __eovl_run_4: u8;
}

/// The sealed digests: of the file and of each phase.
#[cfg(feature = "wifi-rtl8852b")]
fn sealed() -> ([u8; 32], [[u8; 32]; 2]) {
    // SAFETY: valid, aligned statics; volatile so that the sealed bytes are
    // read from the flash.
    unsafe {
        (
            core::ptr::read_volatile(&raw const LF_OVERLAY_DIGEST),
            core::ptr::read_volatile(&raw const LF_OVERLAY_PHASES),
        )
    }
}

#[cfg(not(feature = "wifi-rtl8852b"))]
fn sealed() -> ([u8; 32], [[u8; 32]; 2]) {
    ([0; 32], [[0; 32]; 2])
}

/// A phase of the overlay.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Probe and start of the chip.
    Start = 1,
    /// After the start, until the dongle goes away.
    Run = 2,
}

impl Phase {
    const fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Run => "run",
        }
    }
}

/// Phase in RAM (`Phase as u8`; 0: none, or a copy that did not finish).
static LOADED: AtomicU8 = AtomicU8::new(0);

/// `(start, length)` of the two regions (SRAMX, SRAM4) of `phase`.
#[cfg(feature = "wifi-rtl8852b")]
fn regions(phase: Phase) -> [(*mut u8, usize); 2] {
    let r = |s: *mut u8, e: *const u8| (s, (e as usize).saturating_sub(s as usize));
    match phase {
        Phase::Start => [
            r(&raw mut __sovl_start_x, &raw const __eovl_start_x),
            r(&raw mut __sovl_start_4, &raw const __eovl_start_4),
        ],
        Phase::Run => [
            r(&raw mut __sovl_run_x, &raw const __eovl_run_x),
            r(&raw mut __sovl_run_4, &raw const __eovl_run_4),
        ],
    }
}

#[cfg(not(feature = "wifi-rtl8852b"))]
fn regions(_: Phase) -> [(*mut u8, usize); 2] {
    [(core::ptr::null_mut(), 0); 2]
}

fn phase_size(phase: Phase) -> usize {
    regions(phase).iter().map(|r| r.1).sum()
}

/// Overlay bytes of this image, both phases (0: none).
#[must_use]
pub fn size() -> usize {
    phase_size(Phase::Start) + phase_size(Phase::Run)
}

/// Digest of this image's overlay file, `None` without one (or unsealed).
#[must_use]
pub fn digest() -> Option<[u8; 32]> {
    if size() == 0 {
        return None;
    }
    Some(sealed().0)
}

/// Make `phase` the one in RAM: copy it from U2 unless it is there already.
/// Called by the AX dongle session only, where nothing of the other phase
/// runs or is suspended (see the module).
///
/// # Errors
/// [`LoadError`]: missing / unsealed / damaged — nothing of the overlay may
/// run then (the next call copies again).
pub async fn ensure_phase<F: NorFlash>(flash: &mut F, phase: Phase) -> Result<(), LoadError> {
    if LOADED.load(Ordering::Acquire) == phase as u8 {
        return Ok(());
    }
    let Some(file) = digest() else {
        return Ok(());
    };
    let phases = sealed().1;
    let (offset, sha) = match phase {
        Phase::Start => (0, &phases[0]),
        Phase::Run => (phase_size(Phase::Start), &phases[1]),
    };
    let [(xp, xn), (fp, fn_)] = regions(phase);
    // The regions are overwritten from here on: whatever was there is gone
    // even if the copy fails.
    LOADED.store(0, Ordering::Release);
    // SAFETY: the linker regions of the phase (SRAMX, SRAM4) belong to the
    // overlay alone; the caller runs no code of either phase now (module).
    let (x, f) = unsafe {
        (
            core::slice::from_raw_parts_mut(xp, xn),
            core::slice::from_raw_parts_mut(fp, fn_),
        )
    };
    let len = u32::try_from(size()).map_err(|_| LoadError::NotFound)?;
    let offset = u32::try_from(offset).map_err(|_| LoadError::NotFound)?;
    let t0 = embassy_time::Instant::now();
    overlay::load(flash, &file, len, offset, sha, &mut [x, f]).await?;
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    LOADED.store(phase as u8, Ordering::Release);
    log::info!(
        "overlay: {} phase, {} B loaded in {} ms",
        phase.name(),
        xn + fn_,
        t0.elapsed().as_millis()
    );
    Ok(())
}
