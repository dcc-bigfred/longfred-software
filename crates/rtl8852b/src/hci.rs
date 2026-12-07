//! Register access over USB (rtw89 `usb.c`): vendor control transfers,
//! `bRequest` 0x05, 24-bit address split as `wValue` = bits 15:0 and
//! `wIndex` = bits 23:16; IN (0xC0) for reads, OUT (0x40) for writes. CMAC
//! registers (`0xC000..=0xFFFF`) read as `0xDEADBEEF` while the CMAC clock is
//! off: as `rtw89_usb_read_cmac`, enable all CMAC clocks (`R_AX_CK_EN`) and
//! read again, up to [`MAC_REG_POOL_COUNT`] times.
//!
//! [`RegIo`] is implemented by the board on its USB host (raw transfers and
//! a delay); the helpers on top are rtw89's `rtw89_write32_set` & co.

use crate::regs::{B_AX_CMAC_ALLCKEN, R_AX_CK_EN, R_AX_CMAC_REG_END, R_AX_CMAC_REG_START};

/// `RTW89_USB_VENQT`.
pub const VENDOR_REQUEST: u8 = 0x05;
/// `RTW89_USB_VENQT_READ` / `RTW89_USB_VENQT_WRITE` (`bmRequestType`).
pub const REQ_READ: u8 = 0xC0;
pub const REQ_WRITE: u8 = 0x40;
/// `RTW89_R32_DEAD`.
pub const R32_DEAD: u32 = 0xDEAD_BEEF;
/// `MAC_REG_POOL_COUNT`.
pub const MAC_REG_POOL_COUNT: usize = 10;

/// SETUP packet of a register access of `len` bytes at the 24-bit `addr`.
#[must_use]
pub fn setup(read: bool, addr: u32, len: u16) -> [u8; 8] {
    let a = addr.to_le_bytes();
    let l = len.to_le_bytes();
    let kind = if read { REQ_READ } else { REQ_WRITE };
    [kind, VENDOR_REQUEST, a[0], a[1], a[2], 0, l[0], l[1]]
}

/// `ACCESS_CMAC`.
#[must_use]
pub const fn is_cmac(addr: u32) -> bool {
    addr >= R_AX_CMAC_REG_START && addr <= R_AX_CMAC_REG_END
}

/// Shift of the lowest set bit of `mask` (`FIELD_PREP` / `u32_get_bits`).
#[must_use]
pub const fn shift_of(mask: u32) -> u32 {
    if mask == 0 { 0 } else { mask.trailing_zeros() }
}

/// Poll ended without the condition (`read_poll_timeout` → `-ETIMEDOUT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

/// Register I/O of the chip plus a delay (sans-HAL: the board supplies both).
#[allow(async_fn_in_trait)]
pub trait RegIo {
    type Error: core::fmt::Debug;

    /// Raw read of `buf.len()` (1, 2 or 4) bytes at the 24-bit `addr`.
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), Self::Error>;

    /// Raw write of `data` at the 24-bit `addr`.
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), Self::Error>;

    /// Wait (`fsleep` / `udelay`).
    async fn delay_us(&mut self, us: u32);

    /// 32-bit read of the aligned word, CMAC clock fix-up as rtw89.
    async fn read32(&mut self, addr: u32) -> Result<u32, Self::Error> {
        if is_cmac(addr) {
            return self.read_cmac(addr).await;
        }
        let mut b = [0u8; 4];
        self.read(addr, &mut b).await?;
        Ok(u32::from_le_bytes(b))
    }

    async fn read16(&mut self, addr: u32) -> Result<u16, Self::Error> {
        if is_cmac(addr) {
            #[allow(clippy::cast_possible_truncation, reason = "low half")]
            return Ok(self.read_cmac(addr).await? as u16);
        }
        let mut b = [0u8; 2];
        self.read(addr, &mut b).await?;
        Ok(u16::from_le_bytes(b))
    }

    async fn read8(&mut self, addr: u32) -> Result<u8, Self::Error> {
        if is_cmac(addr) {
            #[allow(clippy::cast_possible_truncation, reason = "low byte")]
            return Ok(self.read_cmac(addr).await? as u8);
        }
        let mut b = [0u8; 1];
        self.read(addr, &mut b).await?;
        Ok(b[0])
    }

    /// `rtw89_usb_read_cmac`: aligned word, shifted to `addr`.
    async fn read_cmac(&mut self, addr: u32) -> Result<u32, Self::Error> {
        let shift = (addr & 3) * 8;
        let mut v = R32_DEAD;
        for count in 0.. {
            let mut b = [0u8; 4];
            self.read(addr & !3, &mut b).await?;
            v = u32::from_le_bytes(b);
            if v != R32_DEAD || count >= MAC_REG_POOL_COUNT {
                break;
            }
            self.write32(R_AX_CK_EN, B_AX_CMAC_ALLCKEN).await?;
        }
        Ok(v >> shift)
    }

    async fn write32(&mut self, addr: u32, v: u32) -> Result<(), Self::Error> {
        self.write(addr, &v.to_le_bytes()).await
    }

    async fn write16(&mut self, addr: u32, v: u16) -> Result<(), Self::Error> {
        self.write(addr, &v.to_le_bytes()).await
    }

    async fn write8(&mut self, addr: u32, v: u8) -> Result<(), Self::Error> {
        self.write(addr, &[v]).await
    }

    async fn write32_set(&mut self, addr: u32, bits: u32) -> Result<(), Self::Error> {
        let v = self.read32(addr).await?;
        self.write32(addr, v | bits).await
    }

    async fn write32_clr(&mut self, addr: u32, bits: u32) -> Result<(), Self::Error> {
        let v = self.read32(addr).await?;
        self.write32(addr, v & !bits).await
    }

    async fn write8_set(&mut self, addr: u32, bits: u8) -> Result<(), Self::Error> {
        let v = self.read8(addr).await?;
        self.write8(addr, v | bits).await
    }

    async fn write8_clr(&mut self, addr: u32, bits: u8) -> Result<(), Self::Error> {
        let v = self.read8(addr).await?;
        self.write8(addr, v & !bits).await
    }

    /// `rtw89_write32_mask`.
    async fn write32_mask(&mut self, addr: u32, mask: u32, data: u32) -> Result<(), Self::Error> {
        let v = self.read32(addr).await?;
        self.write32(addr, (v & !mask) | ((data << shift_of(mask)) & mask))
            .await
    }

    /// `rtw89_read32_mask`.
    async fn read32_mask(&mut self, addr: u32, mask: u32) -> Result<u32, Self::Error> {
        Ok((self.read32(addr).await? & mask) >> shift_of(mask))
    }

    /// `read_poll_timeout(rtw89_read32, v, cond(v), interval, timeout)`:
    /// the last value on success.
    async fn poll32(
        &mut self,
        addr: u32,
        interval_us: u32,
        timeout_us: u32,
        mut cond: impl FnMut(u32) -> bool,
    ) -> Result<Result<u32, Timeout>, Self::Error> {
        let mut waited = 0;
        loop {
            let v = self.read32(addr).await?;
            if cond(v) {
                return Ok(Ok(v));
            }
            if waited >= timeout_us {
                return Ok(Err(Timeout));
            }
            self.delay_us(interval_us).await;
            waited += interval_us;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_splits_the_24_bit_address() {
        // wValue = 0x8400, wIndex = 0x0001 for 0x018400.
        assert_eq!(
            setup(true, 0x01_8400, 4),
            [0xC0, 5, 0x00, 0x84, 0x01, 0, 4, 0]
        );
        assert_eq!(
            setup(false, 0x0270, 4),
            [0x40, 5, 0x70, 0x02, 0x00, 0, 4, 0]
        );
        assert!(is_cmac(0xC000) && is_cmac(0xFFFF) && !is_cmac(0x8400) && !is_cmac(0x1_0000));
    }
}
