//! SPI NOR flash driver (GigaDevice GD25Q64, U2 on `HS_SPI`; plan v1b §6.8).
//!
//! Standard single-I/O commands only. Implements [`super::ab::NorFlash`].

use embassy_time::{Duration, Instant, Timer};
use embedded_hal_async::spi::{Operation, SpiDevice};

use super::ab::{NorFlash, SECTOR};

const CMD_READ: u8 = 0x03;
const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_JEDEC_ID: u8 = 0x9F;
const CMD_POWER_DOWN: u8 = 0xB9;
const CMD_RELEASE_POWER_DOWN: u8 = 0xAB;
const STATUS_WIP: u8 = 0x01;

/// Program page size.
pub const PAGE: usize = 256;
/// JEDEC id of the GD25Q64 (manufacturer, type, capacity).
pub const GD25Q64_ID: [u8; 3] = [0xC8, 0x40, 0x17];
/// Sector erase worst case (datasheet: 300 ms max) plus margin.
const ERASE_TIMEOUT: Duration = Duration::from_millis(500);
/// Page program worst case (2.4 ms max) plus margin.
const PROGRAM_TIMEOUT: Duration = Duration::from_millis(10);

/// Driver error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NorError<E> {
    /// SPI transfer failed.
    Spi(E),
    /// Busy flag did not clear in time.
    Timeout,
    /// Address not aligned / out of range.
    Address,
}

/// Split `[addr, addr + len)` at page boundaries: `(addr, offset_in_data, n)`.
pub fn page_chunks(addr: u32, len: usize) -> impl Iterator<Item = (u32, usize, usize)> {
    let mut done = 0usize;
    core::iter::from_fn(move || {
        if done >= len {
            return None;
        }
        let a = addr as usize + done;
        let room = PAGE - a % PAGE;
        let n = room.min(len - done);
        let item = (u32::try_from(a).ok()?, done, n);
        done += n;
        Some(item)
    })
}

/// GD25Q64-compatible SPI NOR.
pub struct SpiNor<S> {
    spi: S,
}

impl<S: SpiDevice> SpiNor<S> {
    #[must_use]
    pub const fn new(spi: S) -> Self {
        Self { spi }
    }

    /// Wake from deep power-down (no-op if awake) and read the JEDEC id.
    ///
    /// # Errors
    /// SPI error.
    pub async fn init(&mut self) -> Result<[u8; 3], NorError<S::Error>> {
        self.spi
            .write(&[CMD_RELEASE_POWER_DOWN])
            .await
            .map_err(NorError::Spi)?;
        // tRES1 = 3 µs (rounded up to the time base).
        Timer::after(Duration::from_micros(30)).await;
        let mut id = [0u8; 3];
        self.spi
            .transaction(&mut [Operation::Write(&[CMD_JEDEC_ID]), Operation::Read(&mut id)])
            .await
            .map_err(NorError::Spi)?;
        Ok(id)
    }

    /// Deep power-down before MCU sleep (plan §6.10).
    ///
    /// # Errors
    /// SPI error.
    pub async fn power_down(&mut self) -> Result<(), NorError<S::Error>> {
        self.spi
            .write(&[CMD_POWER_DOWN])
            .await
            .map_err(NorError::Spi)
    }

    async fn wait_idle(&mut self, timeout: Duration) -> Result<(), NorError<S::Error>> {
        let start = Instant::now();
        loop {
            let mut st = [0u8; 1];
            self.spi
                .transaction(&mut [
                    Operation::Write(&[CMD_READ_STATUS]),
                    Operation::Read(&mut st),
                ])
                .await
                .map_err(NorError::Spi)?;
            if st[0] & STATUS_WIP == 0 {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(NorError::Timeout);
            }
            Timer::after(Duration::from_micros(200)).await;
        }
    }

    async fn write_enable(&mut self) -> Result<(), NorError<S::Error>> {
        self.spi
            .write(&[CMD_WRITE_ENABLE])
            .await
            .map_err(NorError::Spi)
    }
}

const fn addr3(addr: u32) -> [u8; 3] {
    let b = addr.to_be_bytes();
    [b[1], b[2], b[3]]
}

impl<S: SpiDevice> NorFlash for SpiNor<S> {
    type Error = NorError<S::Error>;

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), Self::Error> {
        let a = addr3(addr);
        self.spi
            .transaction(&mut [
                Operation::Write(&[CMD_READ, a[0], a[1], a[2]]),
                Operation::Read(buf),
            ])
            .await
            .map_err(NorError::Spi)
    }

    async fn erase_sector(&mut self, addr: u32) -> Result<(), Self::Error> {
        if !(addr as usize).is_multiple_of(SECTOR) {
            return Err(NorError::Address);
        }
        self.write_enable().await?;
        let a = addr3(addr);
        self.spi
            .write(&[CMD_SECTOR_ERASE, a[0], a[1], a[2]])
            .await
            .map_err(NorError::Spi)?;
        self.wait_idle(ERASE_TIMEOUT).await
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), Self::Error> {
        for (page_addr, offset, n) in page_chunks(addr, data.len()) {
            self.write_enable().await?;
            let a = addr3(page_addr);
            self.spi
                .transaction(&mut [
                    Operation::Write(&[CMD_PAGE_PROGRAM, a[0], a[1], a[2]]),
                    Operation::Write(&data[offset..offset + n]),
                ])
                .await
                .map_err(NorError::Spi)?;
            self.wait_idle(PROGRAM_TIMEOUT).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::*;

    #[test]
    fn chunks_split_at_page_boundaries() {
        let c: Vec<_> = page_chunks(0x10F0, 300).collect();
        assert_eq!(
            c,
            std::vec![(0x10F0, 0, 16), (0x1100, 16, 256), (0x1200, 272, 28)]
        );
        let aligned: Vec<_> = page_chunks(0x2000, 256).collect();
        assert_eq!(aligned, std::vec![(0x2000, 0, 256)]);
        assert_eq!(page_chunks(0, 0).count(), 0);
    }

    #[test]
    fn address_bytes() {
        assert_eq!(addr3(0x12_3456), [0x12, 0x34, 0x56]);
    }
}
