//! Chip version (rtw88 `main.c` `rtw_chip_parameter_setup`):
//! `REG_SYS_CFG1` bits 15:12 = cut (A = 0, B = 1, …).

use crate::hci::RegIo;
use crate::regs::{BIT_MASK_CHIP_VER, BIT_SHIFT_CHIP_VER, REG_SYS_CFG1};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChipVersion {
    /// `REG_SYS_CFG1`.
    pub raw: u32,
    /// Cut (0 = A).
    pub cut: u8,
}

/// Read the chip version.
///
/// # Errors
/// I/O error.
pub async fn read_version<I: RegIo>(io: &mut I) -> Result<ChipVersion, I::Error> {
    let raw = io.read32(REG_SYS_CFG1).await?;
    let cut = u8::try_from((raw >> BIT_SHIFT_CHIP_VER) & BIT_MASK_CHIP_VER).unwrap_or(0);
    Ok(ChipVersion { raw, cut })
}
