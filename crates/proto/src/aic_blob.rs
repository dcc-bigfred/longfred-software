//! `LFAB` container with the Wi-Fi module firmware files (plan v1b §9.3,
//! §9.6, §9.7, D13, D31, D34): AIC8800 patches/tables and/or `rtw8821a_fw.bin` for
//! RTL8811AU/8821AU. Drivers look files up by name, so one container may
//! carry the files of both chips (`chip` = 4). Built by `tools/webserial/index.html` (`buildContainer`),
//! stored in U2 by `longfred_app::usbcfg::blob`, read by the dongle driver.
//!
//! ```text
//! 0   "LFAB"
//! 4   version u8 = 1
//! 5   chip u8 (0 = AIC8800DC, 1 = AIC8800DW, 2 = AIC8800D80,
//!             3 = RTL8811AU/8821AU, 4 = files for several chips,
//!             5 = RTL8852BU/8832BU)
//! 6   count u16
//! 8   count × entry (48 B):
//!       name[32] ASCII, NUL-padded
//!       offset u32 (from container start, 4-byte aligned)
//!       len u32
//!       crc32 u32 (IEEE, same as `persist::crc32`)
//!       reserved u32
//!     file data
//! ```
//! Integers little-endian.

use crate::persist::crc32;

pub const MAGIC: [u8; 4] = *b"LFAB";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 8;
pub const ENTRY_LEN: usize = 48;
pub const NAME_LEN: usize = 32;
/// Upper bound on files (the D80 set has ~6).
pub const MAX_FILES: usize = 16;

/// Dongle chip family the files are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Dc,
    Dw,
    D80,
    /// RTL8811AU / RTL8821AU (`rtw8821a_fw.bin`).
    Rtl8821a,
    /// Files for several chips (e.g. AIC8800DW and RTL8811AU).
    Multi,
    /// RTL8852BU / RTL8832BU (`rtw8852b_fw_ce_cv*.bin`, tables).
    Rtl8852b,
}

impl Chip {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Dc),
            1 => Some(Self::Dw),
            2 => Some(Self::D80),
            3 => Some(Self::Rtl8821a),
            4 => Some(Self::Multi),
            5 => Some(Self::Rtl8852b),
            _ => None,
        }
    }
}

/// Why a container is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlobError {
    Magic,
    Version,
    Chip,
    TooManyFiles,
    /// Header + table larger than the container.
    Truncated,
    /// Name not NUL-padded ASCII.
    Name,
    /// File outside the container, unaligned, or overlapping the table.
    Range,
    /// CRC mismatch.
    Crc,
}

/// Container header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub chip: Chip,
    pub count: usize,
}

impl Header {
    /// Parse the first 8 bytes.
    ///
    /// # Errors
    /// Wrong magic, version, chip or too many files.
    pub fn parse(b: &[u8; HEADER_LEN]) -> Result<Self, BlobError> {
        if b[0..4] != MAGIC {
            return Err(BlobError::Magic);
        }
        if b[4] != VERSION {
            return Err(BlobError::Version);
        }
        let chip = Chip::from_u8(b[5]).ok_or(BlobError::Chip)?;
        let count = usize::from(u16::from_le_bytes([b[6], b[7]]));
        if count == 0 || count > MAX_FILES {
            return Err(BlobError::TooManyFiles);
        }
        Ok(Self { chip, count })
    }

    /// Bytes of header + file table.
    #[must_use]
    pub const fn table_end(&self) -> usize {
        HEADER_LEN + self.count * ENTRY_LEN
    }
}

/// One file of the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    name: [u8; NAME_LEN],
    name_len: usize,
    pub offset: u32,
    pub len: u32,
    pub crc32: u32,
}

impl Entry {
    /// Parse one table entry and check it against the container size.
    ///
    /// # Errors
    /// Bad name, or the file range is outside `table_end..container_len`.
    pub fn parse(
        b: &[u8; ENTRY_LEN],
        table_end: usize,
        container_len: usize,
    ) -> Result<Self, BlobError> {
        let mut name = [0u8; NAME_LEN];
        name.copy_from_slice(&b[..NAME_LEN]);
        let name_len = name.iter().position(|&c| c == 0).unwrap_or(NAME_LEN);
        if name_len == 0
            || !name[..name_len].iter().all(u8::is_ascii_graphic)
            || name[name_len..].iter().any(|&c| c != 0)
        {
            return Err(BlobError::Name);
        }
        let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let (offset, len) = (word(32), word(36));
        let start = usize::try_from(offset).map_err(|_| BlobError::Range)?;
        let end = start
            .checked_add(usize::try_from(len).map_err(|_| BlobError::Range)?)
            .ok_or(BlobError::Range)?;
        if start % 4 != 0 || start < table_end || end > container_len {
            return Err(BlobError::Range);
        }
        Ok(Self {
            name,
            name_len,
            offset,
            len,
            crc32: word(40),
        })
    }

    /// File name (e.g. `fmacfw_8800d80_u02.bin`).
    #[must_use]
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }

    /// Check `data` (the file bytes) against the stored CRC.
    ///
    /// # Errors
    /// [`BlobError::Crc`].
    pub fn verify(&self, data: &[u8]) -> Result<(), BlobError> {
        if data.len() == self.len as usize && crc32(data) == self.crc32 {
            Ok(())
        } else {
            Err(BlobError::Crc)
        }
    }
}

/// Parse a whole in-memory container (host tests, small blobs).
///
/// # Errors
/// Any [`BlobError`].
pub fn parse_all(blob: &[u8]) -> Result<(Header, heapless::Vec<Entry, MAX_FILES>), BlobError> {
    let head: &[u8; HEADER_LEN] = blob
        .get(..HEADER_LEN)
        .and_then(|s| s.try_into().ok())
        .ok_or(BlobError::Truncated)?;
    let header = Header::parse(head)?;
    if header.table_end() > blob.len() {
        return Err(BlobError::Truncated);
    }
    let mut entries = heapless::Vec::new();
    for i in 0..header.count {
        let at = HEADER_LEN + i * ENTRY_LEN;
        let raw: &[u8; ENTRY_LEN] = blob[at..at + ENTRY_LEN]
            .try_into()
            .map_err(|_| BlobError::Truncated)?;
        let e = Entry::parse(raw, header.table_end(), blob.len())?;
        let start = e.offset as usize;
        e.verify(&blob[start..start + e.len as usize])?;
        let _ = entries.push(e);
    }
    Ok((header, entries))
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::expect_used)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    /// Same layout as `buildContainer` in the Web Serial page.
    fn build(chip: u8, files: &[(&str, &[u8])]) -> Vec<u8> {
        let head = HEADER_LEN + files.len() * ENTRY_LEN;
        let mut off = (head + 3) & !3;
        let mut table = Vec::new();
        let mut placed = Vec::new();
        for (name, data) in files {
            table.push((*name, off, data.len(), crc32(data)));
            placed.push((off, *data));
            off = (off + data.len() + 3) & !3;
        }
        let mut out = std::vec![0u8; off];
        out[..4].copy_from_slice(b"LFAB");
        out[4] = 1;
        out[5] = chip;
        out[6..8].copy_from_slice(&(files.len() as u16).to_le_bytes());
        for (i, (name, o, l, c)) in table.iter().enumerate() {
            let at = HEADER_LEN + i * ENTRY_LEN;
            out[at..at + name.len()].copy_from_slice(name.as_bytes());
            out[at + 32..at + 36].copy_from_slice(&(*o as u32).to_le_bytes());
            out[at + 36..at + 40].copy_from_slice(&(*l as u32).to_le_bytes());
            out[at + 40..at + 44].copy_from_slice(&c.to_le_bytes());
        }
        for (o, d) in placed {
            out[o..o + d.len()].copy_from_slice(d);
        }
        out
    }

    #[test]
    fn roundtrip_d80_set() {
        let a = [1u8; 1001];
        let b = [2u8; 17];
        let blob = build(
            2,
            &[
                ("fw_patch_table_8800d80_u02.bin", &a),
                ("fmacfw_8800d80_u02.bin", &b),
            ],
        );
        let (h, e) = parse_all(&blob).expect("valid");
        assert_eq!(h.chip, Chip::D80);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].name(), "fw_patch_table_8800d80_u02.bin");
        assert_eq!(e[1].len, 17);
        assert_eq!(e[1].offset % 4, 0);
    }

    #[test]
    fn corrupted_data_and_header_are_refused() {
        let mut blob = build(0, &[("a.bin", &[7u8; 40])]);
        let last = blob.len() - 1;
        blob[last] ^= 1;
        assert_eq!(parse_all(&blob).err(), Some(BlobError::Crc));
        let mut blob = build(0, &[("a.bin", &[7u8; 40])]);
        blob[5] = 9;
        assert_eq!(parse_all(&blob).err(), Some(BlobError::Chip));
        let mut blob = build(0, &[("a.bin", &[7u8; 40])]);
        blob[HEADER_LEN + 36] = 0xFF; // len beyond the end
        assert_eq!(parse_all(&blob).err(), Some(BlobError::Range));
        assert_eq!(parse_all(&blob[..10]).err(), Some(BlobError::Truncated));
        assert_eq!(
            parse_all(b"XXXX\x01\x00\x01\x00").err(),
            Some(BlobError::Magic)
        );
    }

    #[test]
    fn rtl_and_multi_chips() {
        let fw = [0x5Au8; 64];
        let (h, e) = parse_all(&build(3, &[("rtw8821a_fw.bin", &fw)])).expect("valid");
        assert_eq!((h.chip, e[0].name()), (Chip::Rtl8821a, "rtw8821a_fw.bin"));
        let blob = build(
            4,
            &[
                ("fmacfw_patch_8800dc_u02.bin", &fw),
                ("rtw8821a_fw.bin", &fw),
            ],
        );
        assert_eq!(parse_all(&blob).expect("valid").0.chip, Chip::Multi);
        let (h, _) = parse_all(&build(5, &[("rtw8852b_fw_ce_cv1.bin", &fw)])).expect("valid");
        assert_eq!(h.chip, Chip::Rtl8852b);
        assert_eq!(
            parse_all(&build(6, &[("a.bin", &fw)])).err(),
            Some(BlobError::Chip)
        );
    }

    #[test]
    fn bad_name_is_refused() {
        let mut blob = build(1, &[("ok.bin", &[0u8; 4])]);
        blob[HEADER_LEN + 1] = 0;
        blob[HEADER_LEN + 2] = b'x'; // data after the NUL terminator
        assert_eq!(parse_all(&blob).err(), Some(BlobError::Name));
    }
}
