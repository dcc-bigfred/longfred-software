//! Platform services the shared code needs without knowing the MCU.
//!
//! The chip crate registers its reset routine at boot ([`set_reset_hook`]);
//! domain, provisioning and spawn helpers call [`reset`]. Plan v1b §3.1 point 3
//! (implemented as a hook instead of a `SYSTEM_CTRL` channel: it also works in
//! synchronous boot code before any task runs).

use crate::brief::Brief;
use core::cell::Cell;

use critical_section::Mutex;

/// Why the firmware resets itself (logged before the reset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    /// Domain loop stalled (software watchdog).
    Watchdog,
    /// Entering or leaving programming (Soft-AP) mode.
    ProgrammingMode,
    /// New firmware written (OTA).
    FirmwareUpdated,
    /// An embassy task pool was exhausted at spawn time.
    TaskPoolExhausted,
    /// Boot could not bring up a required peripheral.
    BootFailure,
    /// Requested over the USB configuration link.
    Requested,
    /// USB plugged in on the sleep screen: no deep sleep, back to the UI.
    UsbPower,
}

/// Platform reset routine.
pub type ResetFn = fn() -> !;

static RESET: Mutex<Cell<Option<ResetFn>>> = Mutex::new(Cell::new(None));

/// Register the MCU reset routine. Call first thing in `main`.
pub fn set_reset_hook(f: ResetFn) {
    critical_section::with(|cs| RESET.borrow(cs).set(Some(f)));
}

/// Reset the MCU. Without a registered hook this spins until a hardware
/// watchdog (if any) fires — never returns either way.
pub fn reset(reason: ResetReason) -> ! {
    log::warn!("system: reset ({reason:?})", reason = Brief(&reason));
    if let Some(f) = critical_section::with(|cs| RESET.borrow(cs).get()) {
        f();
    }
    loop {
        core::hint::spin_loop();
    }
}

static ISP: Mutex<Cell<Option<ResetFn>>> = Mutex::new(Cell::new(None));

/// Register the "enter ROM in-system programming" routine (LPC55: ROM API
/// `runBootloader` over USB0, plan v1b §10.1).
pub fn set_isp_hook(f: ResetFn) {
    critical_section::with(|cs| ISP.borrow(cs).set(Some(f)));
}

/// `true` when the board can enter ROM ISP.
#[must_use]
pub fn has_isp() -> bool {
    critical_section::with(|cs| ISP.borrow(cs).get()).is_some()
}

/// Enter ROM ISP. Falls back to [`reset`] without a registered hook.
pub fn enter_isp() -> ! {
    log::warn!("system: entering ROM ISP");
    if let Some(f) = critical_section::with(|cs| ISP.borrow(cs).get()) {
        f();
    }
    reset(ResetReason::Requested)
}
