//! Fatal faults (plan v1b §5.1, `docs/plans/v1b/mem-optimizations.md` A1,
//! S1): the cause of the last reset kept across a warm reset, the stack
//! guard and the `HardFault` handler.
//!
//! - Panic (`bin/main.rs`): [`record`] [`ResetCause::Panic`], reset. The
//!   panic message is formatted only with the feature `panic-info`: without
//!   it LTO drops every `core::panic::Location` and source path (~67 KiB in
//!   the AX image).
//! - Stack guard: `__pre_init` sets `MSPLIM` to the end of the statics
//!   (`_stack_end`), so an overflow faults (`UFSR.STKOF`, escalated to
//!   `HardFault`) instead of overwriting `.bss`.
//! - `HardFault`: drops the stack limit, moves `MSP` back to the top of the
//!   RAM (the faulting stack may be at the limit or corrupt), records
//!   [`ResetCause::StackOverflow`] or [`ResetCause::HardFault`] and resets.
//!   No logging there: the state may be broken; `main` logs the cause after
//!   the next boot ([`take`]).
//!
//! The record lives in `.uninit` (cortex-m-rt: after `.bss`, not zeroed),
//! just below the stack limit, so a stack overflow cannot reach it. The
//! bootloader only uses the first 64 KiB of RAM.
//! [DO WERYFIKACJI na płytce: SRAM zachowuje zawartość przy resecie
//! systemowym (`SYSRESETREQ`); wymuszona panika i rekurencja dają reset z
//! przyczyną w logu następnego startu.]

// Raw accesses to the `.uninit` record and the fault status register; the
// handler itself is assembly (no stack until `MSP` is reset).
#![allow(unsafe_code)]

use core::mem::MaybeUninit;

/// Why the previous run ended in a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ResetCause {
    /// Rust panic.
    Panic = 1,
    /// `HardFault` (bus / usage / memory fault escalated, or a jump into an
    /// overlay that is not loaded).
    HardFault = 2,
    /// Stack overflow caught by `MSPLIM` (`UFSR.STKOF`).
    StackOverflow = 3,
}

impl ResetCause {
    fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Panic),
            2 => Some(Self::HardFault),
            3 => Some(Self::StackOverflow),
            _ => None,
        }
    }
}

/// Marks a valid record (with the cause in the second word, and its
/// complement in the third against random RAM contents after power-up).
const MAGIC: u32 = 0x4C46_5243; // "LFRC"

#[unsafe(link_section = ".uninit.longfred.reset_cause")]
static mut RECORD: MaybeUninit<[u32; 3]> = MaybeUninit::uninit();

fn word(i: usize) -> *mut u32 {
    // Index < 3 at every call site.
    (&raw mut RECORD).cast::<u32>().wrapping_add(i)
}

/// Remember `cause` for the next boot.
pub fn record(cause: ResetCause) {
    let c = cause as u32;
    // SAFETY: `RECORD` is a static of three aligned words used only here,
    // from the panic handler and `HardFault` (which do not return) and from
    // `take` at boot.
    unsafe {
        word(1).write_volatile(c);
        word(2).write_volatile(!c);
        word(0).write_volatile(MAGIC);
    }
}

/// The cause recorded before the last reset, cleared (`None`: power-up,
/// external or a deliberate software reset).
#[must_use = "the record is cleared: an ignored cause is lost"]
pub fn take() -> Option<ResetCause> {
    // SAFETY: as in `record`; volatile because the contents come from the
    // previous run.
    let (m, c, inv) = unsafe {
        (
            word(0).read_volatile(),
            word(1).read_volatile(),
            word(2).read_volatile(),
        )
    };
    // SAFETY: as above.
    unsafe { word(0).write_volatile(0) };
    (m == MAGIC && c == !inv)
        .then(|| ResetCause::from_u32(c))
        .flatten()
}

/// `UFSR.STKOF` in `CFSR` (bit 16 + 4).
const CFSR_STKOF: u32 = 1 << 20;

/// Rust part of the `HardFault` handler: runs on a fresh stack at the top of
/// the RAM.
extern "C" fn on_hard_fault() -> ! {
    // SAFETY: read of the SCB fault status register.
    let cfsr = unsafe { (*cortex_m::peripheral::SCB::PTR).cfsr.read() };
    record(if cfsr & CFSR_STKOF == 0 {
        ResetCause::HardFault
    } else {
        ResetCause::StackOverflow
    });
    cortex_m::peripheral::SCB::sys_reset()
}

// `HardFault` (replaces cortex-m-rt's endless loop): no stack use before `MSP`
// is moved — after a stack overflow `SP` is at the limit and any push would
// lock the core up.
core::arch::global_asm!(
    ".section .HardFault.user,\"ax\",%progbits",
    ".global HardFault",
    ".type HardFault,%function",
    ".thumb_func",
    "HardFault:",
    "movs r0, #0",
    "msr MSPLIM, r0",
    "movw r0, :lower16:_stack_start",
    "movt r0, :upper16:_stack_start",
    "msr MSP, r0",
    "b {handler}",
    ".size HardFault, . - HardFault",
    handler = sym on_hard_fault,
);
