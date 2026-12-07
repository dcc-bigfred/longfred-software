//! Firmware download of the 8852B over USB (rtw89 `fw.c`
//! `__rtw89_fw_download` / `rtw89_fw_download_suit`, `mac.c`
//! `rtw89_mac_{disable,enable}_cpu_ax`, `rtw89_fwdl_check_path_ready_ax`,
//! `rtw89_fw_check_rdy`; `usb.c` `rtw89_usb_tx_write_fwcmd`).
//!
//! Everything goes through the H2C channel (CH12, the third bulk-OUT
//! endpoint) as a 24-byte TX descriptor (`rtw89_txwd_body`: DMA channel 12,
//! `FW_DL` for section data, packet size) plus the payload: the image header
//! with an H2C header (`H2C_CAT_MAC` / `H2C_CL_MAC_FWDL` /
//! `H2C_FUNC_MAC_FWHDR_DL`, sequence 0), then the sections in parts of 2020
//! bytes without one. A transfer of a multiple of 512 bytes gets 4 bytes of
//! padding (`RTW89_USB_MOD512_PADDING`).
//!
//! Polls: rtw89 polls every 1 µs; over USB each read takes far longer, so
//! the same time limits are kept with coarser steps.

use crate::fwhdr::{self, FwHdrError, ImageRead, PART_SIZE};
use crate::hci::{RegIo, Timeout};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// Index of the H2C bulk-OUT endpoint (`rtw8852b_usb_info.bulkout_id`).
pub const H2C_BULKOUT: usize = 2;
/// `sizeof(struct rtw89_txwd_body)` (`h2c_desc_size`).
pub const TXWD_BODY_LEN: usize = 24;
/// `H2C_HEADER_LEN`.
pub const H2C_HEADER_LEN: usize = 8;
/// `RTW89_DMA_H2C`.
const DMA_H2C: u32 = 12;
/// `RTW89_USB_MOD512_PADDING`.
const MOD512_PADDING: usize = 4;
/// Largest transfer: descriptor, H2C header, a section part, padding.
pub const FRAME_MAX: usize = TXWD_BODY_LEN + H2C_HEADER_LEN + PART_SIZE as usize + MOD512_PADDING;

/// `H2C_CAT_MAC`, `H2C_CL_MAC_FWDL`, `H2C_FUNC_MAC_FWHDR_DL`.
const H2C_CAT_MAC: u32 = 1;
const H2C_CL_MAC_FWDL: u32 = 3;
const H2C_FUNC_MAC_FWHDR_DL: u32 = 0;

/// `enum rtw89_fw_dl_status`.
pub mod status {
    pub const CHECKSUM_FAIL: u8 = 2;
    pub const SECURITY_FAIL: u8 = 3;
    pub const CV_NOT_MATCH: u8 = 4;
    pub const WCPU_FW_INIT_RDY: u8 = 7;
}

/// Bulk-OUT to the H2C endpoint (board side).
#[allow(async_fn_in_trait)]
pub trait H2cOut {
    type Error: core::fmt::Debug;
    async fn send(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
}

/// Download failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FwdlError<E, O> {
    Io(E),
    Out(O),
    Image(FwHdrError),
    /// The WCPU was already running (`-EFAULT`).
    CpuRunning,
    /// `H2C_PATH_RDY` / `FWDL_PATH_RDY` did not come.
    Path(&'static str),
    /// Final status (`enum rtw89_fw_dl_status`) after the time limit.
    Status(u8),
}

/// `rtw89_core_fill_txdesc` for a firmware command (`ch_dma` H2C).
#[must_use]
pub fn h2c_desc(pkt_size: usize, fw_dl: bool) -> [u8; TXWD_BODY_LEN] {
    let mut d = [0u8; TXWD_BODY_LEN];
    let w0 = DMA_H2C << 16 | u32::from(fw_dl) << 20;
    #[allow(clippy::cast_possible_truncation, reason = "14-bit field")]
    let w2 = (pkt_size as u32) & 0x3FFF;
    d[..4].copy_from_slice(&w0.to_le_bytes());
    d[8..12].copy_from_slice(&w2.to_le_bytes());
    d
}

/// `struct fwcmd_hdr` of `rtw89_h2c_pkt_set_hdr(_fwdl)` for `len` payload
/// bytes.
#[must_use]
pub fn fwcmd_header(
    cat: u32,
    class: u32,
    func: u32,
    seq: u8,
    len: usize,
    rack: bool,
    dack: bool,
) -> [u8; 8] {
    let h0 = (cat & 3) | (class & 0x3F) << 2 | (func & 0xFF) << 8 | u32::from(seq) << 24;
    #[allow(clippy::cast_possible_truncation, reason = "14-bit field")]
    let h1 =
        ((len + H2C_HEADER_LEN) as u32 & 0x3FFF) | u32::from(rack) << 14 | u32::from(dack) << 15;
    let mut h = [0u8; 8];
    h[..4].copy_from_slice(&h0.to_le_bytes());
    h[4..].copy_from_slice(&h1.to_le_bytes());
    h
}

/// USB transfer of a firmware command (`rtw89_usb_tx_write_fwcmd`):
/// descriptor + `parts` (padded when the total is a multiple of 512).
/// Returns the length in `out`.
#[must_use]
pub fn fwcmd_frame(parts: &[&[u8]], fw_dl: bool, out: &mut [u8; FRAME_MAX]) -> usize {
    let mut at = TXWD_BODY_LEN;
    for p in parts {
        out[at..at + p.len()].copy_from_slice(p);
        at += p.len();
    }
    finish_frame(out, at - TXWD_BODY_LEN, fw_dl)
}

/// Descriptor and padding for `size` payload bytes already at
/// `out[TXWD_BODY_LEN..]`. Returns the transfer length.
fn finish_frame(out: &mut [u8; FRAME_MAX], mut size: usize, fw_dl: bool) -> usize {
    let end = TXWD_BODY_LEN + size;
    if end.is_multiple_of(512) {
        size += MOD512_PADDING;
    }
    out[..TXWD_BODY_LEN].copy_from_slice(&h2c_desc(size, fw_dl));
    out[end..TXWD_BODY_LEN + size].fill(0);
    TXWD_BODY_LEN + size
}

/// `rtw89_mac_disable_cpu_ax` (8852B: the WDT goes with `APB_WRAP_EN`).
async fn disable_cpu<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    io.write32_clr(R_AX_PLATFORM_ENABLE, B_AX_WCPU_EN).await?;
    io.write32_clr(
        R_AX_WCPU_FW_CTRL,
        B_AX_WCPU_FWDL_EN | B_AX_H2C_PATH_RDY | B_AX_FWDL_PATH_RDY,
    )
    .await?;
    io.write32_clr(R_AX_SYS_CLK_CTRL, B_AX_CPU_CLK_EN).await?;
    io.write32_clr(R_AX_PLATFORM_ENABLE, B_AX_APB_WRAP_EN)
        .await?;
    io.write32_set(R_AX_PLATFORM_ENABLE, B_AX_APB_WRAP_EN)
        .await?;
    io.write32_clr(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN)
        .await?;
    io.write32_set(R_AX_PLATFORM_ENABLE, B_AX_PLATFORM_EN).await
}

/// `rtw89_mac_enable_cpu_ax(boot_reason 0, dlfw)`.
async fn enable_cpu_for_download<I: RegIo, O>(io: &mut I) -> Result<(), FwdlError<I::Error, O>> {
    if io
        .read32(R_AX_PLATFORM_ENABLE)
        .await
        .map_err(FwdlError::Io)?
        & B_AX_WCPU_EN
        != 0
    {
        return Err(FwdlError::CpuRunning);
    }
    let r: Result<(), I::Error> = async {
        for reg in [
            R_AX_UDM1,
            R_AX_UDM2,
            R_AX_HALT_H2C_CTRL,
            R_AX_HALT_C2H_CTRL,
            R_AX_HALT_H2C,
            R_AX_HALT_C2H,
        ] {
            io.write32(reg, 0).await?;
        }
        io.write32_set(R_AX_SYS_CLK_CTRL, B_AX_CPU_CLK_EN).await?;
        let mut v = io.read32(R_AX_WCPU_FW_CTRL).await?;
        v &=
            !(B_AX_WCPU_FWDL_EN | B_AX_H2C_PATH_RDY | B_AX_FWDL_PATH_RDY | B_AX_WCPU_FWDL_STS_MASK);
        v |= B_AX_WCPU_FWDL_EN;
        io.write32(R_AX_WCPU_FW_CTRL, v).await?;
        io.write32_mask(R_AX_SEC_CTRL, B_AX_SEC_IDMEM_SIZE_CONFIG_MASK, 0x2)
            .await?;
        // write16_mask(BOOT_REASON, mask 2:0, 0)
        let br = io.read16(R_AX_BOOT_REASON).await?;
        #[allow(clippy::cast_possible_truncation, reason = "3-bit mask")]
        io.write16(R_AX_BOOT_REASON, br & !(B_AX_BOOT_REASON_MASK as u16))
            .await?;
        io.write32_set(R_AX_PLATFORM_ENABLE, B_AX_WCPU_EN).await
    }
    .await;
    r.map_err(FwdlError::Io)
}

/// `rtw89_fwdl_check_path_ready_ax` (USB: 3.2 ms).
async fn path_ready<I: RegIo, O>(io: &mut I, h2c: bool) -> Result<(), FwdlError<I::Error, O>> {
    let (bit, what) = if h2c {
        (B_AX_H2C_PATH_RDY, "H2C path")
    } else {
        (B_AX_FWDL_PATH_RDY, "FWDL path")
    };
    io.poll32(R_AX_WCPU_FW_CTRL, 100, 3200, |v| v & bit != 0)
        .await
        .map_err(FwdlError::Io)?
        .map_err(|Timeout| FwdlError::Path(what))?;
    Ok(())
}

/// `rtw89_fw_check_rdy(FREERTOS_DONE)`: status 7 within 0.4 s.
async fn check_ready<I: RegIo, O>(io: &mut I) -> Result<(), FwdlError<I::Error, O>> {
    let sts = |v: u32| {
        #[allow(clippy::cast_possible_truncation, reason = "3-bit field")]
        let s = ((v & B_AX_WCPU_FWDL_STS_MASK) >> 5) as u8;
        s
    };
    let polled = io
        .poll32(R_AX_WCPU_FW_CTRL, 1000, 400_000, |v| {
            sts(v) == status::WCPU_FW_INIT_RDY
        })
        .await
        .map_err(FwdlError::Io)?;
    if polled.is_ok() {
        return Ok(());
    }
    let v = io.read32(R_AX_WCPU_FW_CTRL).await.map_err(FwdlError::Io)?;
    Err(FwdlError::Status(sts(v)))
}

async fn download_once<I: RegIo, O: H2cOut, R: ImageRead>(
    io: &mut I,
    out: &mut O,
    image: &mut R,
    info: &fwhdr::FwInfo,
) -> Result<(), FwdlError<I::Error, O::Error>> {
    disable_cpu(io).await.map_err(FwdlError::Io)?;
    enable_cpu_for_download(io).await?;
    // rtw89_fw_download_suit (no secure boot: no IDMEM share mode)
    path_ready(io, true).await?;
    let mut frame = [0u8; FRAME_MAX];
    let mut hdr = [0u8; fwhdr::HDR_MAX];
    let n = fwhdr::download_header(image, info, &mut hdr)
        .await
        .map_err(FwdlError::Image)?;
    let h = fwcmd_header(
        H2C_CAT_MAC,
        H2C_CL_MAC_FWDL,
        H2C_FUNC_MAC_FWHDR_DL,
        0,
        n,
        false,
        false,
    );
    let len = fwcmd_frame(&[&h, &hdr[..n]], false, &mut frame);
    out.send(&frame[..len]).await.map_err(FwdlError::Out)?;
    path_ready(io, false).await?;
    io.write32(R_AX_HALT_H2C_CTRL, 0)
        .await
        .map_err(FwdlError::Io)?;
    io.write32(R_AX_HALT_C2H_CTRL, 0)
        .await
        .map_err(FwdlError::Io)?;
    for s in info.sections.iter().filter(|s| !s.ignore) {
        let end = s.offset + s.len as usize;
        let mut at = s.offset;
        while at < end {
            let n = (end - at).min(PART_SIZE as usize);
            image
                .read(at, &mut frame[TXWD_BODY_LEN..TXWD_BODY_LEN + n])
                .await
                .map_err(FwdlError::Image)?;
            let len = finish_frame(&mut frame, n, true);
            out.send(&frame[..len]).await.map_err(FwdlError::Out)?;
            at += n;
        }
    }
    io.delay_us(5000).await;
    check_ready(io).await
}

/// `rtw89_fw_download(RTW89_FW_NORMAL)`: up to 5 attempts. `image` = the
/// CE image of the MFW container for the chip cut.
///
/// Returns the parsed header (version).
///
/// # Errors
/// [`FwdlError`] of the last attempt.
pub async fn download<I: RegIo, O: H2cOut, R: ImageRead>(
    io: &mut I,
    out: &mut O,
    image: &mut R,
    secure_boot: bool,
) -> Result<fwhdr::FwInfo, FwdlError<I::Error, O::Error>> {
    let info = fwhdr::parse(image, secure_boot)
        .await
        .map_err(FwdlError::Image)?;
    let mut last = Ok(());
    for _ in 0..5 {
        last = download_once(io, out, image, &info).await;
        if last.is_ok() {
            break;
        }
    }
    last.map(|()| info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_and_h2c_header_layout() {
        let d = h2c_desc(2020, true);
        assert_eq!(&d[..4], &[0, 0, 0x1C, 0], "ch_dma 12 | FW_DL");
        assert_eq!(&d[8..10], &2020u16.to_le_bytes());
        let h = fwcmd_header(1, 3, 0, 0, 80, false, false);
        assert_eq!(
            h,
            [0x0D, 0, 0, 0, 88, 0, 0, 0],
            "cat 1 | class 3 << 2; len 80 + 8"
        );
        // 24 + 488 = 512 → 4 bytes of padding.
        let mut f = [0u8; FRAME_MAX];
        let n = fwcmd_frame(&[&[1u8; 488]], true, &mut f);
        assert_eq!(n, 516);
        assert_eq!(u16::from_le_bytes([f[8], f[9]]), 492);
    }
}
