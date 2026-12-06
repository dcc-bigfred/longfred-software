//! U2 (GD25Q64) for the bootloader: SPI bit-banged on the `HS_SPI` pins as
//! the application does (`board::flash`; SCK `PIO1_2`, MOSI `PIO0_26`, MISO
//! `PIO1_3`, CS `PIO1_1`, mode 0), blocking, standard commands. Views of it
//! are the embassy-boot DFU and STATE partitions.

use core::cell::RefCell;

use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use nxp_pac::iocon::vals::{PioDigimode, PioMode};
use nxp_pac::{GPIO, IOCON, SYSCON};

const READ: u8 = 0x03;
const PROGRAM: u8 = 0x02;
const SECTOR_ERASE: u8 = 0x20;
const WRITE_ENABLE: u8 = 0x06;
const STATUS: u8 = 0x05;
const RELEASE_POWER_DOWN: u8 = 0xAB;
const WIP: u8 = 0x01;
const PAGE: usize = 256;
const SECTOR: u32 = 4096;

/// (port, pin).
const SCK: (usize, u32) = (1, 2);
const MOSI: (usize, u32) = (0, 26);
const MISO: (usize, u32) = (1, 3);
const CS: (usize, u32) = (1, 1);

fn set(p: (usize, u32), high: bool) {
    if high {
        GPIO.set(p.0).write(|w| w.set_setp(1 << p.1));
    } else {
        GPIO.clr(p.0).write(|w| w.set_clrp(1 << p.1));
    }
}

fn pin_mode(p: (usize, u32), pull_up: bool) {
    let reg = if p.0 == 0 {
        IOCON.pio0(p.1 as usize)
    } else {
        IOCON.pio1(p.1 as usize)
    };
    reg.modify(|w| {
        w.set_digimode(PioDigimode::Digital);
        w.set_mode(if pull_up {
            PioMode::PullUp
        } else {
            PioMode::Inactive
        });
    });
}

/// Flash error (the bit-banged bus itself cannot fail).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum U2Error {
    /// Busy longer than any erase / program takes.
    Timeout,
    Bounds,
    Align,
}

impl NorFlashError for U2Error {
    fn kind(&self) -> NorFlashErrorKind {
        match self {
            Self::Bounds => NorFlashErrorKind::OutOfBounds,
            Self::Align => NorFlashErrorKind::NotAligned,
            Self::Timeout => NorFlashErrorKind::Other,
        }
    }
}

/// The GD25Q64 (the token stands for exclusive use of its pins).
pub struct U2(());

#[allow(clippy::unused_self, reason = "the token stands for the bus")]
impl U2 {
    /// Clocks, pins, and wake the chip (the application puts it in deep
    /// power-down before DPD).
    #[must_use]
    pub fn new() -> Self {
        SYSCON.ahbclkctrl0().modify(|w| {
            w.set_gpio0(true);
            w.set_gpio1(true);
            w.set_iocon(true);
        });
        for p in [SCK, MOSI, CS] {
            pin_mode(p, false);
        }
        pin_mode(MISO, true);
        set(CS, true);
        set(SCK, false);
        for p in [SCK, MOSI, CS] {
            GPIO.dirset(p.0).write(|w| w.set_dirsetp(1 << p.1));
        }
        GPIO.dirclr(MISO.0).write(|w| w.set_dirclrp(1 << MISO.1));
        let mut u = Self(());
        u.command(&[RELEASE_POWER_DOWN], &mut []);
        // tRES1 (≤ 20 µs): a few hundred cycles at 12 MHz.
        cortex_m::asm::delay(1_000);
        u
    }

    fn byte(out: u8) -> u8 {
        let mut inp = 0u8;
        for bit in (0..8).rev() {
            set(MOSI, out & (1 << bit) != 0);
            set(SCK, true);
            if GPIO.pin(MISO.0).read().port() & (1 << MISO.1) != 0 {
                inp |= 1 << bit;
            }
            set(SCK, false);
        }
        inp
    }

    fn command(&mut self, out: &[u8], inp: &mut [u8]) {
        set(CS, false);
        for &b in out {
            Self::byte(b);
        }
        for b in inp.iter_mut() {
            *b = Self::byte(0);
        }
        set(CS, true);
    }

    fn wait(&mut self) -> Result<(), U2Error> {
        // Sector erase ≤ 300 ms: far more polls than that at 12 MHz.
        for _ in 0..2_000_000 {
            let mut st = [0u8];
            self.command(&[STATUS], &mut st);
            if st[0] & WIP == 0 {
                return Ok(());
            }
        }
        Err(U2Error::Timeout)
    }

    fn addr_cmd(cmd: u8, a: u32) -> [u8; 4] {
        let b = a.to_be_bytes();
        [cmd, b[1], b[2], b[3]]
    }

    fn read(&mut self, a: u32, buf: &mut [u8]) {
        self.command(&Self::addr_cmd(READ, a), buf);
    }

    fn erase_sector(&mut self, a: u32) -> Result<(), U2Error> {
        self.command(&[WRITE_ENABLE], &mut []);
        self.command(&Self::addr_cmd(SECTOR_ERASE, a), &mut []);
        self.wait()
    }

    fn program(&mut self, mut a: u32, mut data: &[u8]) -> Result<(), U2Error> {
        while !data.is_empty() {
            let room = PAGE - a as usize % PAGE;
            let (now, rest) = data.split_at(room.min(data.len()));
            self.command(&[WRITE_ENABLE], &mut []);
            set(CS, false);
            for b in Self::addr_cmd(PROGRAM, a).iter().chain(now) {
                Self::byte(*b);
            }
            set(CS, true);
            self.wait()?;
            a += u32::try_from(now.len()).map_err(|_| U2Error::Bounds)?;
            data = rest;
        }
        Ok(())
    }
}

/// A partition of U2 (DFU or STATE).
pub struct View<'a> {
    u2: &'a RefCell<U2>,
    base: u32,
    size: u32,
}

impl<'a> View<'a> {
    #[must_use]
    pub const fn new(u2: &'a RefCell<U2>, base: u32, size: u32) -> Self {
        Self { u2, base, size }
    }

    fn at(&self, offset: u32, len: usize) -> Result<u32, U2Error> {
        let len = u32::try_from(len).map_err(|_| U2Error::Bounds)?;
        if offset.checked_add(len).is_none_or(|e| e > self.size) {
            return Err(U2Error::Bounds);
        }
        Ok(self.base + offset)
    }
}

impl ErrorType for View<'_> {
    type Error = U2Error;
}

impl ReadNorFlash for View<'_> {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), U2Error> {
        let a = self.at(offset, bytes.len())?;
        self.u2.borrow_mut().read(a, bytes);
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.size as usize
    }
}

impl NorFlash for View<'_> {
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = SECTOR as usize;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), U2Error> {
        if !from.is_multiple_of(SECTOR) || !to.is_multiple_of(SECTOR) || to < from {
            return Err(U2Error::Align);
        }
        let start = self.at(from, (to - from) as usize)?;
        let mut u = self.u2.borrow_mut();
        for a in (start..start + (to - from)).step_by(SECTOR as usize) {
            u.erase_sector(a)?;
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), U2Error> {
        let a = self.at(offset, bytes.len())?;
        self.u2.borrow_mut().program(a, bytes)
    }
}
