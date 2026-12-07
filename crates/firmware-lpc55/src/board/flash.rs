//! U2 (GD25Q64) on the `HS_SPI` pins (plan v1b §6.8, 002 §3.4).
//!
//! `embassy-nxp` has no `HS_SPI` (Flexcomm 8) driver yet, so for bring-up the
//! bus is bit-banged on the same pins through GPIO: SCK `PIO1_2`, MOSI
//! `PIO0_26`, MISO `PIO1_3`, CS `PIO1_1`; SPI mode 0. Slow (order of
//! 0.5 Mbit/s at the reset clock) but enough for the 8 KiB settings area.
//! [B4 TODO] hardware `HS_SPI` with DMA before the AIC8800 blob (W3) is read
//! from U2 (hundreds of KiB).

use embassy_nxp::gpio::{Input, Level, Output};
use embedded_hal_async::spi::{ErrorKind, ErrorType, Operation, SpiDevice};

/// Base address of the settings A/B sectors in U2 (§6.8).
pub const PERSIST_BASE: u32 = 0x00_0000;

/// SPI error (bit-bang cannot fail; kept for the trait).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpiError;

impl embedded_hal_async::spi::Error for SpiError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// Software SPI master, mode 0 (CPOL 0, CPHA 0), MSB first.
pub struct BitBangSpi {
    sck: Output<'static>,
    mosi: Output<'static>,
    miso: Input<'static>,
    cs: Output<'static>,
}

impl BitBangSpi {
    /// `sck` and `mosi` start low, `cs` high.
    #[must_use]
    pub const fn new(
        sck: Output<'static>,
        mosi: Output<'static>,
        miso: Input<'static>,
        cs: Output<'static>,
    ) -> Self {
        Self {
            sck,
            mosi,
            miso,
            cs,
        }
    }

    fn byte(&mut self, out: u8) -> u8 {
        let mut inp = 0u8;
        for bit in (0..8).rev() {
            if out & (1 << bit) != 0 {
                self.mosi.set_high();
            } else {
                self.mosi.set_low();
            }
            self.sck.set_high();
            if self.miso.read() == Level::High {
                inp |= 1 << bit;
            }
            self.sck.set_low();
        }
        inp
    }
}

impl ErrorType for BitBangSpi {
    type Error = SpiError;
}

impl SpiDevice for BitBangSpi {
    async fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), SpiError> {
        self.cs.set_low();
        for op in ops.iter_mut() {
            match op {
                Operation::Read(buf) => {
                    for b in buf.iter_mut() {
                        *b = self.byte(0x00);
                    }
                }
                Operation::Write(data) => {
                    for &b in *data {
                        let _ = self.byte(b);
                    }
                }
                Operation::Transfer(read, write) => {
                    let n = read.len().max(write.len());
                    for i in 0..n {
                        let r = self.byte(write.get(i).copied().unwrap_or(0));
                        if let Some(slot) = read.get_mut(i) {
                            *slot = r;
                        }
                    }
                }
                Operation::TransferInPlace(buf) => {
                    for b in buf.iter_mut() {
                        *b = self.byte(*b);
                    }
                }
                Operation::DelayNs(ns) => {
                    embassy_time::Timer::after_micros(u64::from(*ns).div_ceil(1000)).await;
                }
            }
        }
        self.cs.set_high();
        Ok(())
    }
}
