//! Register access over USB (rtw88 `usb.c`: `rtw_usb_read`/`rtw_usb_write`):
//! vendor control transfers, `bRequest` 0x05, `wValue` = register address,
//! `wIndex` 0; IN (0xC0) for reads, OUT (0x40) for writes of up to 254 bytes.
//! [`RegIo`] is implemented by the board on its USB host; the helpers here
//! are what rtw88 builds on top (`rtw_write8_set`, `rtw_write32_mask`, …).

/// `RTW_USB_CMD_REQ`.
pub const VENDOR_REQUEST: u8 = 0x05;
/// `RTW_USB_CMD_READ` / `RTW_USB_CMD_WRITE` (`bmRequestType`).
pub const REQ_READ: u8 = 0xC0;
pub const REQ_WRITE: u8 = 0x40;
/// `RTW_USB_VENQT_MAX_BUF_SIZE`.
pub const MAX_BLOCK: usize = 254;

/// SETUP packet of a register read of `len` bytes.
#[must_use]
pub fn setup_read(addr: u16, len: u16) -> [u8; 8] {
    setup(REQ_READ, addr, len)
}

/// SETUP packet of a register write of `len` bytes.
#[must_use]
pub fn setup_write(addr: u16, len: u16) -> [u8; 8] {
    setup(REQ_WRITE, addr, len)
}

fn setup(kind: u8, addr: u16, len: u16) -> [u8; 8] {
    let a = addr.to_le_bytes();
    let l = len.to_le_bytes();
    [kind, VENDOR_REQUEST, a[0], a[1], 0, 0, l[0], l[1]]
}

/// Mask helpers as rtw88 `rtw_write32_mask` / `rtw_read32_mask`.
#[must_use]
pub const fn shift_of(mask: u32) -> u32 {
    if mask == 0 { 0 } else { mask.trailing_zeros() }
}

/// Register I/O of the chip plus a delay (sans-HAL: the board supplies both).
#[allow(async_fn_in_trait)]
pub trait RegIo {
    type Error: core::fmt::Debug;

    /// Read `buf.len()` (1, 2 or 4) bytes at `addr`.
    async fn read(&mut self, addr: u16, buf: &mut [u8]) -> Result<(), Self::Error>;

    /// Write `data` (1..=[`MAX_BLOCK`] bytes) at `addr`.
    async fn write(&mut self, addr: u16, data: &[u8]) -> Result<(), Self::Error>;

    /// Wait (`udelay` / `msleep` in rtw88).
    async fn delay_us(&mut self, us: u32);

    async fn read8(&mut self, addr: u16) -> Result<u8, Self::Error> {
        let mut b = [0u8; 1];
        self.read(addr, &mut b).await?;
        Ok(b[0])
    }

    async fn read16(&mut self, addr: u16) -> Result<u16, Self::Error> {
        let mut b = [0u8; 2];
        self.read(addr, &mut b).await?;
        Ok(u16::from_le_bytes(b))
    }

    async fn read32(&mut self, addr: u16) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        self.read(addr, &mut b).await?;
        Ok(u32::from_le_bytes(b))
    }

    async fn write8(&mut self, addr: u16, v: u8) -> Result<(), Self::Error> {
        self.write(addr, &[v]).await
    }

    async fn write16(&mut self, addr: u16, v: u16) -> Result<(), Self::Error> {
        self.write(addr, &v.to_le_bytes()).await
    }

    async fn write32(&mut self, addr: u16, v: u32) -> Result<(), Self::Error> {
        self.write(addr, &v.to_le_bytes()).await
    }

    async fn set8(&mut self, addr: u16, bits: u8) -> Result<(), Self::Error> {
        let v = self.read8(addr).await?;
        self.write8(addr, v | bits).await
    }

    async fn clr8(&mut self, addr: u16, bits: u8) -> Result<(), Self::Error> {
        let v = self.read8(addr).await?;
        self.write8(addr, v & !bits).await
    }

    async fn set16(&mut self, addr: u16, bits: u16) -> Result<(), Self::Error> {
        let v = self.read16(addr).await?;
        self.write16(addr, v | bits).await
    }

    async fn clr32(&mut self, addr: u16, bits: u32) -> Result<(), Self::Error> {
        let v = self.read32(addr).await?;
        self.write32(addr, v & !bits).await
    }

    /// `rtw_write32_mask`: replace the `mask` field with `value`.
    async fn write32_mask(&mut self, addr: u16, mask: u32, value: u32) -> Result<(), Self::Error> {
        // As the driver: a full mask is a plain write (no read).
        if mask == u32::MAX {
            return self.write32(addr, value).await;
        }
        let v = self.read32(addr).await?;
        let new = (v & !mask) | ((value << shift_of(mask)) & mask);
        self.write32(addr, new).await
    }

    /// `rtw_read32_mask`: the `mask` field.
    async fn read32_mask(&mut self, addr: u16, mask: u32) -> Result<u32, Self::Error> {
        Ok((self.read32(addr).await? & mask) >> shift_of(mask))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_packets() {
        assert_eq!(setup_read(0x00F0, 4), [0xC0, 5, 0xF0, 0, 0, 0, 4, 0]);
        assert_eq!(setup_write(0x1000, 196), [0x40, 5, 0, 0x10, 0, 0, 196, 0]);
        assert_eq!(shift_of(0x0007_0000), 16);
    }
}
