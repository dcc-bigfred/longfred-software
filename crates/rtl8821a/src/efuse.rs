//! eFuse (rtw88 `efuse.c`, `rtw88xxa.c` `rtw88xxa_efuse_grant`): physical
//! map read byte by byte through `REG_EFUSE_CTRL`, then the logical map
//! (header-compressed: 1- or 2-byte header, block index, word-enable bits).
//! RTL8821AU logical layout (`rtw88xxa.h` `rtw8821au_efuse`): VID/PID at
//! 0x100, MAC at 0x107.

use crate::hci::RegIo;
use crate::regs::{
    BIT_ANA8M, BIT_EF_FLAG, BIT_FEN_ELDR, BIT_LOADER_CLK_EN, BIT_MASK_EF_ADDR, BIT_MASK_EF_DATA,
    BIT_MASK_EFUSE_BANK_SEL, BIT_SHIFT_EF_ADDR, EFUSE_ACCESS_OFF, EFUSE_ACCESS_ON,
    REG_EFUSE_ACCESS, REG_EFUSE_CTRL, REG_LDO_EFUSE_CTRL, REG_SYS_CLKR, REG_SYS_FUNC_EN,
};

/// `phy_efuse_size` / `log_efuse_size` (8821A; no protected area).
pub const PHYS_SIZE: usize = 512;
pub const LOG_SIZE: usize = 512;
/// MAC address in the RTL8821AU logical map.
pub const MAC_OFFSET: usize = 0x107;
/// Polls of `BIT_EF_FLAG` per byte (each poll is a USB read).
const READ_POLLS: u32 = 5000;

#[derive(Debug, PartialEq, Eq)]
pub enum EfuseError<E> {
    Io(E),
    /// Byte never became ready.
    Timeout(u16),
    /// Logical map overflow (corrupt physical map).
    Corrupt,
}

/// Read the whole physical map.
///
/// # Errors
/// [`EfuseError`].
pub async fn read_physical<I: RegIo>(
    io: &mut I,
    map: &mut [u8; PHYS_SIZE],
) -> Result<(), EfuseError<I::Error>> {
    let e = EfuseError::Io;
    // rtw88xxa_efuse_grant(true)
    io.write8(REG_EFUSE_ACCESS, EFUSE_ACCESS_ON)
        .await
        .map_err(e)?;
    io.set16(REG_SYS_FUNC_EN, BIT_FEN_ELDR).await.map_err(e)?;
    io.set16(REG_SYS_CLKR, BIT_LOADER_CLK_EN | BIT_ANA8M)
        .await
        .map_err(e)?;
    // switch_efuse_bank: WiFi bank 0; cfg_ldo25 is empty on 8821A.
    io.write32_mask(REG_LDO_EFUSE_CTRL, BIT_MASK_EFUSE_BANK_SEL, 0)
        .await
        .map_err(e)?;
    let mut ctl = io.read32(REG_EFUSE_CTRL).await.map_err(e)?;
    for (addr, byte) in map.iter_mut().enumerate() {
        let a = u32::try_from(addr).unwrap_or(0);
        ctl &= !(BIT_MASK_EF_DATA | (BIT_MASK_EF_ADDR << BIT_SHIFT_EF_ADDR));
        ctl |= (a & BIT_MASK_EF_ADDR) << BIT_SHIFT_EF_ADDR;
        io.write32(REG_EFUSE_CTRL, ctl & !BIT_EF_FLAG)
            .await
            .map_err(e)?;
        let mut polls = 0;
        loop {
            io.delay_us(1).await;
            ctl = io.read32(REG_EFUSE_CTRL).await.map_err(e)?;
            if ctl & BIT_EF_FLAG != 0 {
                break;
            }
            polls += 1;
            if polls >= READ_POLLS {
                return Err(EfuseError::Timeout(u16::try_from(addr).unwrap_or(0)));
            }
        }
        *byte = (ctl & BIT_MASK_EF_DATA) as u8;
    }
    io.write8(REG_EFUSE_ACCESS, EFUSE_ACCESS_OFF)
        .await
        .map_err(e)?;
    Ok(())
}

/// Physical → logical map (`rtw_dump_logical_efuse_map`); unwritten bytes
/// stay 0xFF.
///
/// # Errors
/// [`EfuseError::Corrupt`].
pub fn logical_map<E>(
    phy: &[u8; PHYS_SIZE],
    log: &mut [u8; LOG_SIZE],
) -> Result<(), EfuseError<E>> {
    log.fill(0xFF);
    let mut p = 0;
    while p + 1 < PHYS_SIZE {
        let (h1, h2) = (phy[p], phy[p + 1]);
        if h1 == 0xFF || (h1 & 0x1F == 0x0F && h2 == 0xFF) {
            break;
        }
        let (blk, word_en) = if h1 & 0x1F == 0x0F {
            p += 2;
            (
                usize::from(((h2 & 0xF0) >> 1) | ((h1 >> 5) & 0x07)),
                h2 & 0x0F,
            )
        } else {
            p += 1;
            (usize::from((h1 & 0xF0) >> 4), h1 & 0x0F)
        };
        for i in 0..4 {
            if word_en & (1 << i) != 0 {
                continue;
            }
            let l = (blk << 3) + (i << 1);
            // rtw88 checks `idx + 1 > size`; stricter here so both bytes are in range.
            if p + 1 >= PHYS_SIZE || l + 1 >= LOG_SIZE {
                return Err(EfuseError::Corrupt);
            }
            log[l] = phy[p];
            log[l + 1] = phy[p + 1];
            p += 2;
        }
    }
    Ok(())
}

/// MAC address from the logical map (`None` when unprogrammed).
#[must_use]
pub fn mac(log: &[u8; LOG_SIZE]) -> Option<[u8; 6]> {
    let m: [u8; 6] = log[MAC_OFFSET..MAC_OFFSET + 6].try_into().ok()?;
    (m != [0xFF; 6] && m != [0; 6]).then_some(m)
}
