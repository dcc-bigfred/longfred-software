//! `LongFred` v1b image files (plan v1b §10.1–§10.2):
//!
//! - `longfred-v1b*.app.bin`: the application (from its ELF, starting at the
//!   ACTIVE partition) followed by the [`Lpc55Footer`] — uploaded over Wi-Fi;
//! - `longfred-v1b*.bin`: bootloader at 0, `0xFF` up to the application,
//!   application — written by ROM ISP (`blhost`) or SWD;
//! - with a driver overlay ([`overlay`], image `longfred-v1b-ax`): the
//!   `.ovl` file for U2, and the OTA file starts with the
//!   [`OverlayPrefix`] and the overlay.
//!
//! The ELF is read directly (loadable segments at their load addresses), no
//! `objcopy` needed.

use longfred_proto::image::{Lpc55Footer, OverlayPrefix, lpc55};
use sha2::{Digest, Sha256};

pub mod overlay;
pub mod stack;

/// Why an image could not be made.
#[derive(Debug, PartialEq, Eq)]
pub enum ToolError {
    /// Not a 32-bit little-endian ELF / truncated.
    Elf,
    /// Nothing loadable, or data outside the expected range.
    Range(&'static str),
    /// Name / version too long for the footer.
    Footer,
    /// The image has a driver overlay but was not sealed
    /// (`longfred-image seal`), or was changed after.
    Unsealed,
}

/// Flash contents of an ELF (`PT_LOAD` segments with file data at their
/// physical addresses, gaps `0xFF`): `(start address, bytes)`.
///
/// # Errors
/// [`ToolError::Elf`] / [`ToolError::Range`].
pub fn flash_image(elf: &[u8]) -> Result<(u32, Vec<u8>), ToolError> {
    let u16_at = |o: usize| -> Result<u16, ToolError> {
        Ok(u16::from_le_bytes(
            elf.get(o..o + 2)
                .ok_or(ToolError::Elf)?
                .try_into()
                .map_err(|_| ToolError::Elf)?,
        ))
    };
    let u32_at = |o: usize| -> Result<u32, ToolError> {
        Ok(u32::from_le_bytes(
            elf.get(o..o + 4)
                .ok_or(ToolError::Elf)?
                .try_into()
                .map_err(|_| ToolError::Elf)?,
        ))
    };
    if elf.get(..6) != Some(&[0x7F, b'E', b'L', b'F', 1, 1][..]) {
        return Err(ToolError::Elf);
    }
    let phoff = u32_at(0x1C)? as usize;
    let phentsize = usize::from(u16_at(0x2A)?);
    let phnum = usize::from(u16_at(0x2C)?);
    let mut segs = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        let (kind, off, paddr, filesz) =
            (u32_at(p)?, u32_at(p + 4)?, u32_at(p + 12)?, u32_at(p + 16)?);
        // PT_LOAD with data in flash (RAM-only segments have no file data or
        // are loaded from flash at their physical address); lld may map the
        // ELF and program headers in a segment of their own — not flash data.
        let headers = (off as usize) < phoff + phnum * phentsize;
        if kind == 1 && filesz > 0 && paddr < 0x1000_0000 && !headers {
            let data = elf
                .get(off as usize..(off + filesz) as usize)
                .ok_or(ToolError::Elf)?;
            segs.push((paddr, data));
        }
    }
    let start = segs
        .iter()
        .map(|s| s.0)
        .min()
        .ok_or(ToolError::Range("no loadable data"))?;
    let end = segs
        .iter()
        .map(|s| s.0 as usize + s.1.len())
        .max()
        .ok_or(ToolError::Range("no loadable data"))?;
    let mut out = vec![0xFFu8; end - start as usize];
    for (a, d) in segs {
        let at = (a - start) as usize;
        out[at..at + d.len()].copy_from_slice(d);
    }
    Ok((start, out))
}

/// OTA file: the application of `elf` (must start at the ACTIVE partition)
/// and its footer; with a driver overlay (sealed) the [`OverlayPrefix`] and
/// the overlay come first.
///
/// # Errors
/// [`ToolError`].
pub fn app_bin(elf: &[u8], name: &str, version: &str) -> Result<Vec<u8>, ToolError> {
    let (start, app) = flash_image(elf)?;
    if start != lpc55::ACTIVE_START {
        return Err(ToolError::Range(
            "application not linked at the ACTIVE partition (0x4000)",
        ));
    }
    if app.len() > lpc55::ACTIVE_SIZE as usize {
        return Err(ToolError::Range(
            "application larger than the ACTIVE partition",
        ));
    }
    let ovl = overlay::checked(elf)?;
    let footer = Lpc55Footer {
        image_len: u32::try_from(app.len()).map_err(|_| ToolError::Footer)?,
        name: heapless::String::try_from(name).map_err(|_| ToolError::Footer)?,
        version: heapless::String::try_from(version).map_err(|_| ToolError::Footer)?,
        sha256: Sha256::digest(&app).into(),
        overlay_sha256: ovl.as_ref().map_or([0; 32], |o| o.sha256),
    };
    let f = footer.encode().ok_or(ToolError::Footer)?;
    let head = match ovl {
        Some(overlay::Overlay { data, sha256 }) => {
            if data.len() > (lpc55::OVERLAY_SLOT_SIZE - lpc55::U2_SECTOR) as usize {
                return Err(ToolError::Range("overlay larger than its U2 slot"));
            }
            let len = u32::try_from(data.len()).map_err(|_| ToolError::Footer)?;
            [OverlayPrefix { len, sha256 }.encode().to_vec(), data].concat()
        }
        None => Vec::new(),
    };
    Ok([head, app, f.to_vec()].concat())
}

/// ISP / SWD file: bootloader at 0, application at the ACTIVE partition.
/// A driver overlay is not part of it (upload the `.ovl` over USB0); the
/// application must be sealed so that it accepts that file.
///
/// # Errors
/// [`ToolError`].
pub fn merged_bin(boot_elf: &[u8], app_elf: &[u8]) -> Result<Vec<u8>, ToolError> {
    overlay::checked(app_elf)?;
    let (bs, boot) = flash_image(boot_elf)?;
    let (as_, app) = flash_image(app_elf)?;
    if bs != lpc55::BOOT_START || boot.len() > lpc55::ACTIVE_START as usize {
        return Err(ToolError::Range("bootloader not within 0x0..0x4000"));
    }
    if as_ != lpc55::ACTIVE_START {
        return Err(ToolError::Range("application not linked at 0x4000"));
    }
    let mut out = boot;
    out.resize(lpc55::ACTIVE_START as usize, 0xFF);
    out.extend_from_slice(&app);
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    use super::*;
    use longfred_proto::image::{LPC55_FOOTER_LEN, validate_lpc55_app_image};

    /// ELF32 with one `PT_LOAD` of `data` at `paddr` (and a RAM-only one).
    fn elf(paddr: u32, data: &[u8]) -> Vec<u8> {
        let mut e = vec![0u8; 0x34 + 2 * 32];
        e[..7].copy_from_slice(&[0x7F, b'E', b'L', b'F', 1, 1, 1]);
        e[0x1C..0x20].copy_from_slice(&0x34u32.to_le_bytes());
        e[0x2A..0x2C].copy_from_slice(&32u16.to_le_bytes());
        e[0x2C..0x2E].copy_from_slice(&3u16.to_le_bytes());
        e.extend_from_slice(&[0u8; 32]);
        let off = e.len() as u32;
        let ph = |e: &mut Vec<u8>, at: usize, paddr: u32, filesz: u32| {
            e[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
            e[at + 4..at + 8].copy_from_slice(&off.to_le_bytes());
            e[at + 12..at + 16].copy_from_slice(&paddr.to_le_bytes());
            e[at + 16..at + 20].copy_from_slice(&filesz.to_le_bytes());
        };
        ph(&mut e, 0x34, paddr, data.len() as u32);
        ph(&mut e, 0x34 + 32, 0x2000_0000, 0);
        // The headers mapped at 0 (as lld does): ignored.
        let at = 0x34 + 64;
        e[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        e[at + 16..at + 20].copy_from_slice(&0x34u32.to_le_bytes());
        e.extend_from_slice(data);
        e
    }

    #[test]
    fn app_bin_carries_a_valid_footer() {
        let code: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let f = app_bin(&elf(0x4000, &code), "longfred-v1b-rtl", "0.1.0").unwrap();
        assert_eq!(&f[..5000], &code[..]);
        let footer = Lpc55Footer::decode(&f[5000..]).unwrap();
        let digest: [u8; 32] = Sha256::digest(&code).into();
        assert_eq!(
            validate_lpc55_app_image(&footer, f.len(), &digest, "longfred-v1b-rtl"),
            Ok(())
        );
        assert_eq!(f.len(), 5000 + LPC55_FOOTER_LEN);
        assert!(
            app_bin(&elf(0, &code), "x", "y").is_err(),
            "not linked at 0x4000"
        );
    }

    #[test]
    fn merged_bin_places_both() {
        let m = merged_bin(&elf(0, &[1, 2, 3]), &elf(0x4000, &[9, 9])).unwrap();
        assert_eq!(&m[..3], &[1, 2, 3]);
        assert!(m[3..0x4000].iter().all(|&b| b == 0xFF));
        assert_eq!(&m[0x4000..], &[9, 9]);
    }
}
