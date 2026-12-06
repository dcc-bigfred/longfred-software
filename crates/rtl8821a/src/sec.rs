//! Security engine and key table (CAM) of the 8821A (rtw88 `sec.c`,
//! `rtw_ops_set_key`): default key search on — group keys at CAM entries
//! 0–3 by key index, pairwise keys from entry 4; 32 entries of 8 words.
//! CCMP only (`RTW_CAM_AES`); BIP / management protection is software.

use crate::hci::RegIo;

const REG_CR: u16 = 0x0100;
const RTW_SEC_CMD_REG: u16 = 0x0670;
const RTW_SEC_WRITE_REG: u16 = 0x0674;
const RTW_SEC_CONFIG: u16 = 0x0680;
const RTW_SEC_ENGINE_EN: u16 = 1 << 9;
const CMD_WRITE: u32 = 1 << 16 | 1 << 31;
const TX_UNI_USE_DK: u16 = 1 << 0;
const RX_UNI_USE_DK: u16 = 1 << 1;
const TX_DEC_EN: u16 = 1 << 2;
const RX_DEC_EN: u16 = 1 << 3;
const TX_BC_USE_DK: u16 = 1 << 6;
const RX_BC_USE_DK: u16 = 1 << 7;

/// `RTW_CAM_AES`.
pub const CAM_AES: u8 = 4;
/// First CAM entry for pairwise keys (`RTW_SEC_DEFAULT_KEY_NUM`).
pub const PAIRWISE_ENTRY: u8 = 4;

/// `rtw_sec_enable_sec_engine` (default key search).
///
/// # Errors
/// I/O error.
pub async fn enable<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    let cr = io.read16(REG_CR).await?;
    io.write16(REG_CR, cr | RTW_SEC_ENGINE_EN).await?;
    let c = io.read16(RTW_SEC_CONFIG).await?;
    let c = c | TX_DEC_EN | RX_DEC_EN | TX_UNI_USE_DK | RX_UNI_USE_DK | TX_BC_USE_DK | RX_BC_USE_DK;
    io.write16(RTW_SEC_CONFIG, c).await
}

/// `rtw_sec_write_cam`: words 7 … 0 of entry `entry`.
///
/// # Errors
/// I/O error.
pub async fn write_cam<I: RegIo>(
    io: &mut I,
    entry: u8,
    key_id: u8,
    group: bool,
    addr: &[u8; 6],
    key: &[u8; 16],
) -> Result<(), I::Error> {
    let base = u32::from(entry) << 3;
    for i in (0..8u32).rev() {
        let content = match i {
            0 => {
                u32::from(key_id & 3)
                    | u32::from(CAM_AES & 7) << 2
                    | u32::from(group) << 6
                    | 1 << 15
                    | u32::from(addr[0]) << 16
                    | u32::from(addr[1]) << 24
            }
            1 => u32::from_le_bytes([addr[2], addr[3], addr[4], addr[5]]),
            6 | 7 => 0,
            _ => {
                let j = ((i - 2) * 4) as usize;
                u32::from_le_bytes([key[j], key[j + 1], key[j + 2], key[j + 3]])
            }
        };
        io.write32(RTW_SEC_WRITE_REG, content).await?;
        io.write32(RTW_SEC_CMD_REG, CMD_WRITE | (base + i)).await?;
    }
    Ok(())
}

/// `rtw_sec_clear_cam` (word 0 = invalid).
///
/// # Errors
/// I/O error.
pub async fn clear_cam<I: RegIo>(io: &mut I, entry: u8) -> Result<(), I::Error> {
    io.write32(RTW_SEC_WRITE_REG, 0).await?;
    io.write32(RTW_SEC_CMD_REG, CMD_WRITE | u32::from(entry) << 3)
        .await
}
