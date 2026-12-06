//! `LongFred` v1b bootloader (plan v1b §10.2, W9): embassy-boot with the
//! application (ACTIVE) in the internal flash at `0x4000` and the update
//! (DFU) and state (STATE) partitions in U2. Swaps in a marked update,
//! reverts one that did not confirm itself (`mark_booted`), then starts the
//! application. Without a readable U2 or ROM flash API it just starts the
//! application.

#![no_std]
#![no_main]

mod iap;
mod u2;

use core::cell::RefCell;
use core::panic::PanicInfo;

use cortex_m_rt::entry;
use embassy_boot::{BootLoader, BootLoaderConfig};
use longfred_proto::image::lpc55;

/// Core clock at reset (FRO 12 MHz) for the ROM erase / program timing
/// [DO WERYFIKACJI w UM11126: zegar po ROM boot].
const CORE_MHZ: u32 = 12;

/// Copy buffer of the swap (one 4 KiB page, word aligned).
#[repr(C, align(4))]
struct Page([u8; lpc55::U2_SECTOR as usize]);

#[entry]
fn main() -> ! {
    let u2 = RefCell::new(u2::U2::new());
    if let Ok(active) = iap::Active::new(CORE_MHZ) {
        let config = BootLoaderConfig {
            active,
            dfu: u2::View::new(&u2, lpc55::DFU_START, lpc55::DFU_SIZE),
            state: u2::View::new(&u2, lpc55::STATE_START, lpc55::STATE_SIZE),
        };
        let mut boot = BootLoader::new(config);
        let mut page = Page([0; lpc55::U2_SECTOR as usize]);
        // On a flash error the current image starts as it is.
        let _ = boot.prepare_boot(&mut page.0);
    }
    // SAFETY: the application's vector table is at ACTIVE_START.
    unsafe { start_application(lpc55::ACTIVE_START) }
}

/// Vector table to `addr`, stack pointer and reset vector from it.
unsafe fn start_application(addr: u32) -> ! {
    cortex_m::interrupt::disable();
    // SAFETY: SCB is always present; VTOR takes the 128-byte aligned table.
    unsafe {
        (*cortex_m::peripheral::SCB::PTR).vtor.write(addr);
        cortex_m::asm::bootload(addr as *const u32)
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}
