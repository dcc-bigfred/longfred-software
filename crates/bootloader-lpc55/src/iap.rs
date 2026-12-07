//! Internal flash through the LPC55S69 ROM flash API (NXP SDK `fsl_iap.c`
//! of `drivers/iap1`, BSD-3-Clause; plan v1b §10.2): the API tree at
//! `0x1300_10F0`, `flash_init` / `flash_erase` / `flash_program` /
//! `flash_verify_erase` (512-byte pages, erase key `'lfek'`). ROM version 0
//! (silicon 0A) has erase / program at fixed addresses (as the SDK).
//!
//! Reads go through the memory map, except for blank pages: those are
//! reported as `0xFF` without touching them (an erased page has no valid
//! ECC). Erase / program run with interrupts off (no flash fetch from an
//! ISR meanwhile).

use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use longfred_proto::image::lpc55;

/// `flash_config_t`: 15 words (`PFlash*`, FFR config, mode config).
type Config = [u32; 15];
/// Index of `modeConfig.sysFreqInMHz` in [`Config`].
const SYS_FREQ_WORD: usize = 10;

type InitFn = unsafe extern "C" fn(*mut Config) -> u32;
type EraseFn = unsafe extern "C" fn(*mut Config, u32, u32, u32) -> u32;
type ProgramFn = unsafe extern "C" fn(*mut Config, u32, *const u8, u32) -> u32;
type VerifyEraseFn = unsafe extern "C" fn(*mut Config, u32, u32) -> u32;

/// The common head of `version0/1FlashDriverInterface`.
#[repr(C)]
struct FlashDriver {
    version: u32,
    init: InitFn,
    erase: EraseFn,
    program: ProgramFn,
    verify_erase: VerifyEraseFn,
}

/// `bootloader_tree_t` up to the flash driver.
#[repr(C)]
struct Tree {
    run_bootloader: usize,
    version: u32,
    copyright: usize,
    reserved0: u32,
    flash: *const FlashDriver,
}

const TREE: *const Tree = 0x1300_10F0 as *const Tree;
/// ROM v0: erase and program entry points (`fsl_iap.c`).
const V0_ERASE: usize = 0x1300_413B;
const V0_PROGRAM: usize = 0x1300_419D;
/// `kFLASH_ApiEraseKey` = `FOUR_CHAR_CODE('l', 'f', 'e', 'k')`.
const ERASE_KEY: u32 = u32::from_le_bytes(*b"lfek");
const PAGE: u32 = lpc55::IFLASH_PAGE;

/// Flash error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IapError {
    /// Not on 512-byte pages.
    Align,
    /// Outside the ACTIVE partition.
    Bounds,
    /// ROM status code (0 = success).
    Rom(u32),
}

impl NorFlashError for IapError {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            Self::Align => NorFlashErrorKind::NotAligned,
            Self::Bounds => NorFlashErrorKind::OutOfBounds,
            Self::Rom(_) => NorFlashErrorKind::Other,
        }
    }
}

/// The embassy-boot ACTIVE partition (`0x4000..0x9D000`).
pub struct Active {
    cfg: Config,
    erase: EraseFn,
    program: ProgramFn,
    verify_erase: VerifyEraseFn,
}

impl Active {
    /// `FLASH_Init` with the core clock in MHz (timing of erase / program).
    ///
    /// # Errors
    /// ROM status.
    pub fn new(core_mhz: u32) -> Result<Self, IapError> {
        // SAFETY: the ROM API tree of the LPC55S69 is at this address (SDK);
        // it is read-only ROM data valid for the life of the chip.
        let (drv, rom_v1) = unsafe {
            let t = &*TREE;
            (&*t.flash, (t.version >> 16) & 0xFF == 3)
        };
        let _ = drv.version;
        let mut cfg: Config = [0; 15];
        cfg[SYS_FREQ_WORD] = core_mhz;
        // SAFETY: `cfg` is a valid `flash_config_t` for the call.
        let st = unsafe { (drv.init)(&raw mut cfg) };
        if st != 0 {
            return Err(IapError::Rom(st));
        }
        let (erase, program) = if rom_v1 {
            (drv.erase, drv.program)
        } else {
            // SAFETY: fixed ROM v0 entry points with these signatures (SDK).
            unsafe {
                (
                    core::mem::transmute::<usize, EraseFn>(V0_ERASE),
                    core::mem::transmute::<usize, ProgramFn>(V0_PROGRAM),
                )
            }
        };
        Ok(Self {
            cfg,
            erase,
            program,
            verify_erase: drv.verify_erase,
        })
    }

    fn blank(&mut self, page: u32) -> bool {
        // SAFETY: page-aligned address inside the internal flash.
        unsafe { (self.verify_erase)(&raw mut self.cfg, page, PAGE) == 0 }
    }

    fn check(offset: u32, len: usize, align: u32) -> Result<u32, IapError> {
        let len = u32::try_from(len).map_err(|_| IapError::Bounds)?;
        if !offset.is_multiple_of(align) || !len.is_multiple_of(align) {
            return Err(IapError::Align);
        }
        if offset
            .checked_add(len)
            .is_none_or(|e| e > lpc55::ACTIVE_SIZE)
        {
            return Err(IapError::Bounds);
        }
        Ok(lpc55::ACTIVE_START + offset)
    }
}

impl ErrorType for Active {
    type Error = IapError;
}

impl ReadNorFlash for Active {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), IapError> {
        let start = Self::check(offset, bytes.len(), 1)?;
        let mut done = 0usize;
        while done < bytes.len() {
            let addr = start + u32::try_from(done).map_err(|_| IapError::Bounds)?;
            let page = addr - addr % PAGE;
            let n = ((page + PAGE - addr) as usize).min(bytes.len() - done);
            let dst = &mut bytes[done..done + n];
            if self.blank(page) {
                dst.fill(0xFF);
            } else {
                // SAFETY: programmed internal flash, memory-mapped, in range.
                unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, dst.as_mut_ptr(), n) };
            }
            done += n;
        }
        Ok(())
    }

    fn capacity(&self) -> usize {
        lpc55::ACTIVE_SIZE as usize
    }
}

impl NorFlash for Active {
    const WRITE_SIZE: usize = PAGE as usize;
    const ERASE_SIZE: usize = PAGE as usize;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), IapError> {
        let len = to.checked_sub(from).ok_or(IapError::Bounds)? as usize;
        let addr = Self::check(from, len, PAGE)?;
        let (f, cfg) = (self.erase, &raw mut self.cfg);
        // SAFETY: aligned range of the ACTIVE partition; no flash access by
        // interrupts meanwhile.
        let st = cortex_m::interrupt::free(|_| unsafe { f(cfg, addr, to - from, ERASE_KEY) });
        if st == 0 {
            Ok(())
        } else {
            Err(IapError::Rom(st))
        }
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), IapError> {
        let addr = Self::check(offset, bytes.len(), PAGE)?;
        // Word-aligned copy of each page for the ROM.
        let mut page = [0u32; PAGE as usize / 4];
        for (i, chunk) in bytes.chunks_exact(PAGE as usize).enumerate() {
            for (w, b) in page.iter_mut().zip(chunk.chunks_exact(4)) {
                *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            let a = addr + u32::try_from(i).map_err(|_| IapError::Bounds)? * PAGE;
            let (f, cfg, src) = (self.program, &raw mut self.cfg, page.as_ptr().cast::<u8>());
            // SAFETY: erased, aligned page of the ACTIVE partition; `src`
            // is 512 readable bytes.
            let st = cortex_m::interrupt::free(|_| unsafe { f(cfg, a, src, PAGE) });
            if st != 0 {
                return Err(IapError::Rom(st));
            }
        }
        Ok(())
    }
}
