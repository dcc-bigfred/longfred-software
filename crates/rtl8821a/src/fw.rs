//! Firmware download for the 8051 core (rtw88 `mac.c`
//! `__rtw_download_firmware_legacy`, `usb.c` `rtw_usb_write_firmware_page`).
//!
//! 1. CPU off/on, `MCUFWDL_EN` (retry up to 10 × 20 ms), clear `ROM_DLEN`;
//! 2. up to 5 attempts: set `FWDL_CHK_RPT`, write the image (without its
//!    32-byte header) in 4 KiB pages — page number in `ROM_PGE` (bits
//!    18:16), data from 0x1000 in USB writes of 196 bytes, then 8, then 1 —
//!    and wait for `FWDL_CHK_RPT`;
//! 3. clear `MCUFWDL_EN`; `MCUFWDL_RDY` = 1, `WINTINI_RDY` = 0, CPU off/on,
//!    wait for `FW_READY_LEGACY` (10 × 20 ms).
//!
//! The image is read from [`FirmwareFiles`] (the `LFAB` container in U2,
//! plan v1b D31) block by block: no 32 KiB buffer.

use longfred_80211::files::FirmwareFiles;

use crate::hci::RegIo;
use crate::regs::{
    BIT_FEN_CPUEN, BIT_FWDL_CHK_RPT, BIT_FWDL_CHK_RPT_8, BIT_MCUFWDL_EN_8, BIT_MCUFWDL_RDY,
    BIT_ROM_DLEN, BIT_ROM_PGE, BIT_WINTINI_RDY, BIT_WLMCU_IOIF, FW_READY_LEGACY,
    FW_START_ADDR_LEGACY, REG_MCUFW_CTRL, REG_RSV_CTRL, REG_SYS_FUNC_EN,
};

/// Firmware file name (`linux-firmware` `rtw88/rtw8821a_fw.bin`).
pub const FW_FILE: &str = "rtw8821a_fw.bin";
/// `sizeof(struct rtw_fw_hdr_legacy)`.
pub const HDR_LEN: usize = 32;
const HDR_LEN_U32: u32 = 32;
/// `DLFW_PAGE_SIZE_LEGACY`.
pub const PAGE: usize = 4096;
/// USB write block for chips other than 8723D.
pub const BLOCK: usize = 196;
const DOWNLOAD_TRIES: usize = 5;

/// Version fields of the firmware header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FwInfo {
    pub signature: u16,
    pub version: u16,
    pub subversion: u8,
    /// Image bytes after the header.
    pub size: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FwError<E, F> {
    Io(E),
    Files(F),
    /// `rtw8821a_fw.bin` not in the container.
    Missing,
    /// Shorter than its header.
    Truncated,
    /// `MCUFWDL_EN` never stuck.
    NotReady,
    /// Checksum report never came (5 attempts).
    Checksum,
    /// `FW_READY_LEGACY` never came.
    Validate,
}

async fn cpu_enable<I: RegIo>(io: &mut I, on: bool) -> Result<(), I::Error> {
    if on {
        io.set8(REG_RSV_CTRL + 1, BIT_WLMCU_IOIF).await?;
        io.set8(REG_SYS_FUNC_EN + 1, BIT_FEN_CPUEN).await
    } else {
        io.clr8(REG_SYS_FUNC_EN + 1, BIT_FEN_CPUEN).await?;
        io.clr8(REG_RSV_CTRL + 1, BIT_WLMCU_IOIF).await
    }
}

/// Download and start the firmware.
///
/// # Errors
/// [`FwError`].
pub async fn download<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
) -> Result<FwInfo, FwError<I::Error, F::Error>> {
    let size = files
        .size(FW_FILE)
        .await
        .map_err(FwError::Files)?
        .ok_or(FwError::Missing)?;
    let mut hdr = [0u8; HDR_LEN];
    if (size as usize) < HDR_LEN {
        return Err(FwError::Truncated);
    }
    files
        .read(FW_FILE, 0, &mut hdr)
        .await
        .map_err(FwError::Files)?;
    let info = FwInfo {
        signature: u16::from_le_bytes([hdr[0], hdr[1]]),
        version: u16::from_le_bytes([hdr[4], hdr[5]]),
        subversion: hdr[6],
        size: size - HDR_LEN_U32,
    };
    let io_e = FwError::Io;
    // en_download_firmware_legacy(true)
    cpu_enable(io, false).await.map_err(io_e)?;
    cpu_enable(io, true).await.map_err(io_e)?;
    let en = BIT_MCUFWDL_EN_8;
    io.set8(REG_MCUFW_CTRL, en).await.map_err(io_e)?;
    let mut ready = false;
    for _ in 0..10 {
        if io.read8(REG_MCUFW_CTRL).await.map_err(io_e)? & en != 0 {
            ready = true;
            break;
        }
        io.set8(REG_MCUFW_CTRL, en).await.map_err(io_e)?;
        io.delay_us(20_000).await;
    }
    if !ready {
        return Err(FwError::NotReady);
    }
    io.clr32(REG_MCUFW_CTRL, BIT_ROM_DLEN).await.map_err(io_e)?;

    let mut ok = false;
    for _ in 0..DOWNLOAD_TRIES {
        io.set8(REG_MCUFW_CTRL, BIT_FWDL_CHK_RPT_8)
            .await
            .map_err(io_e)?;
        write_image(io, files, info.size).await?;
        if check_ready(io, BIT_FWDL_CHK_RPT).await.map_err(io_e)? {
            ok = true;
            break;
        }
    }
    // en_download_firmware_legacy(false)
    io.clr8(REG_MCUFW_CTRL, en).await.map_err(io_e)?;
    if !ok {
        return Err(FwError::Checksum);
    }

    // download_firmware_validate_legacy
    let mut v = io.read32(REG_MCUFW_CTRL).await.map_err(io_e)?;
    v |= BIT_MCUFWDL_RDY;
    v &= !BIT_WINTINI_RDY;
    io.write32(REG_MCUFW_CTRL, v).await.map_err(io_e)?;
    cpu_enable(io, false).await.map_err(io_e)?;
    cpu_enable(io, true).await.map_err(io_e)?;
    for _ in 0..10 {
        if io.read32(REG_MCUFW_CTRL).await.map_err(io_e)? & FW_READY_LEGACY == FW_READY_LEGACY {
            return Ok(info);
        }
        io.delay_us(20_000).await;
    }
    Err(FwError::Validate)
}

/// `check_hw_ready(REG_MCUFW_CTRL, bit, 1)`: 1000 × 10 µs.
async fn check_ready<I: RegIo>(io: &mut I, bit: u32) -> Result<bool, I::Error> {
    for _ in 0..1000 {
        if io.read32(REG_MCUFW_CTRL).await? & bit != 0 {
            return Ok(true);
        }
        io.delay_us(10).await;
    }
    Ok(false)
}

async fn write_image<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    size: u32,
) -> Result<(), FwError<I::Error, F::Error>> {
    let size = size as usize;
    let mut buf = [0u8; BLOCK];
    for page in 0..size.div_ceil(PAGE) {
        let start = page * PAGE;
        let len = (size - start).min(PAGE);
        io.write32_mask(
            REG_MCUFW_CTRL,
            BIT_ROM_PGE,
            u32::try_from(page).unwrap_or(0),
        )
        .await
        .map_err(FwError::Io)?;
        let mut done = 0;
        while done < len {
            let left = len - done;
            let n = if left >= BLOCK {
                BLOCK
            } else if left >= 8 {
                8
            } else {
                1
            };
            let off = u32::try_from(HDR_LEN + start + done).unwrap_or(u32::MAX);
            files
                .read(FW_FILE, off, &mut buf[..n])
                .await
                .map_err(FwError::Files)?;
            let addr = FW_START_ADDR_LEGACY + u16::try_from(done).unwrap_or(0);
            io.write(addr, &buf[..n]).await.map_err(FwError::Io)?;
            done += n;
        }
    }
    Ok(())
}
