//! Firmware container of rtw89 (`fw.h` `rtw89_mfw_hdr`, `fw.c`
//! `rtw89_mfw_recognize`):
//!
//! ```text
//! 0  sig 0xFF   1 fw_nr   2..4 rsvd   4..8 version (major, minor, sub, idx)
//! 8..16 rsvd
//! 16 + 16·i: cv u8, type u8, mp u8, rsvd u8, shift LE32, size LE32, rsvd[4]
//! ```
//!
//! An image is chosen like the driver: wanted type, `cv ≤ chip cut`,
//! `mp == 0`, the largest such `cv`; `NORMAL_CE` (5) is tried before
//! `NORMAL` (1). The Web Serial page keeps only the CE images (plan v1b
//! D34) and stores each as `rtw8852b_fw_ce_cv<N>.bin`.

/// `RTW89_MFW_SIG`.
pub const SIG: u8 = 0xFF;
pub const HEADER_LEN: usize = 16;
pub const ENTRY_LEN: usize = 16;

/// `enum rtw89_fw_type` values used here.
pub mod fw_type {
    pub const NORMAL: u8 = 1;
    pub const WOWLAN: u8 = 3;
    pub const NORMAL_CE: u8 = 5;
    pub const LOGFMT: u8 = 255;
}

/// One image of the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub cv: u8,
    pub kind: u8,
    pub mp: u8,
    /// Offset in the file.
    pub shift: u32,
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MfwError {
    /// Not an MFW file (legacy single image: use it as `NORMAL`).
    NotMfw,
    Truncated,
    /// An image lies outside the file.
    Range,
    /// No image for this cut.
    NoImage,
}

/// Parsed directory of an MFW file.
#[derive(Clone, Copy, Debug)]
pub struct Mfw<'a> {
    /// `major.minor.sub.idx`.
    pub version: [u8; 4],
    dir: &'a [u8],
    file_len: usize,
}

impl<'a> Mfw<'a> {
    /// Parse the header and directory (`head` = at least the header and all
    /// entries; `file_len` = whole file size for the range check).
    ///
    /// # Errors
    /// [`MfwError`].
    pub fn parse(head: &'a [u8], file_len: usize) -> Result<Self, MfwError> {
        let h = head.get(..HEADER_LEN).ok_or(MfwError::Truncated)?;
        if h[0] != SIG {
            return Err(MfwError::NotMfw);
        }
        let n = usize::from(h[1]);
        let dir = head
            .get(HEADER_LEN..HEADER_LEN + n * ENTRY_LEN)
            .ok_or(MfwError::Truncated)?;
        let m = Self {
            version: [h[4], h[5], h[6], h[7]],
            dir,
            file_len,
        };
        for img in m.images() {
            let end = (img.shift as usize)
                .checked_add(img.size as usize)
                .ok_or(MfwError::Range)?;
            if end > file_len {
                return Err(MfwError::Range);
            }
        }
        Ok(m)
    }

    /// Bytes of header + directory of a file with `fw_nr` images.
    #[must_use]
    pub const fn directory_len(fw_nr: u8) -> usize {
        HEADER_LEN + fw_nr as usize * ENTRY_LEN
    }

    pub fn images(&self) -> impl Iterator<Item = Image> + '_ {
        self.dir.chunks_exact(ENTRY_LEN).map(|e| Image {
            cv: e[0],
            kind: e[1],
            mp: e[2],
            shift: u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
            size: u32::from_le_bytes([e[8], e[9], e[10], e[11]]),
        })
    }

    /// Image of `kind` for chip cut `cv` (`rtw89_mfw_recognize`).
    #[must_use]
    pub fn select(&self, kind: u8, cv: u8) -> Option<Image> {
        self.images()
            .filter(|i| i.kind == kind && i.cv <= cv && i.mp == 0)
            .max_by_key(|i| i.cv)
    }

    /// Normal firmware for `cv`: `NORMAL_CE` first, then `NORMAL`.
    ///
    /// # Errors
    /// [`MfwError::NoImage`].
    pub fn normal(&self, cv: u8) -> Result<Image, MfwError> {
        self.select(fw_type::NORMAL_CE, cv)
            .or_else(|| self.select(fw_type::NORMAL, cv))
            .ok_or(MfwError::NoImage)
    }

    #[must_use]
    pub const fn file_len(&self) -> usize {
        self.file_len
    }
}

/// `LFAB` file name of the CE image for cut `cv` (written by the Web Serial
/// page, D34).
#[must_use]
pub fn ce_file_name(cv: u8) -> heapless_name::Name {
    heapless_name::Name::new(cv)
}

/// Tiny fixed-size name builder (no heapless dependency for one string).
pub mod heapless_name {
    const PREFIX: &[u8] = b"rtw8852b_fw_ce_cv";
    const SUFFIX: &[u8] = b".bin";

    /// `rtw8852b_fw_ce_cv<N>.bin` with N 0–9.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Name([u8; 26], usize);

    impl Name {
        #[must_use]
        pub fn new(cv: u8) -> Self {
            let mut b = [0u8; 26];
            b[..PREFIX.len()].copy_from_slice(PREFIX);
            b[PREFIX.len()] = b'0' + cv.min(9);
            let at = PREFIX.len() + 1;
            b[at..at + SUFFIX.len()].copy_from_slice(SUFFIX);
            Self(b, at + SUFFIX.len())
        }

        #[must_use]
        pub fn as_str(&self) -> &str {
            core::str::from_utf8(&self.0[..self.1]).unwrap_or("")
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    /// Directory of `rtw8852b_fw-2.bin` v0.29.29.19 (linux-firmware), with
    /// the real offsets and sizes; image bytes are not needed.
    fn fw2_like() -> (Vec<u8>, usize) {
        let entries: [(u8, u8, u32, u32); 5] = [
            (0, fw_type::LOGFMT, 96, 54_032),
            (1, fw_type::NORMAL_CE, 54_128, 327_080),
            (1, fw_type::WOWLAN, 381_208, 270_328),
            (2, fw_type::WOWLAN, 651_536, 270_256),
            (2, fw_type::NORMAL_CE, 921_792, 327_008),
        ];
        let mut h = std::vec![0u8; Mfw::directory_len(5)];
        h[0] = SIG;
        h[1] = 5;
        h[4..8].copy_from_slice(&[0, 29, 29, 19]);
        for (i, (cv, t, shift, size)) in entries.iter().enumerate() {
            let e = &mut h[HEADER_LEN + i * ENTRY_LEN..];
            e[0] = *cv;
            e[1] = *t;
            e[4..8].copy_from_slice(&shift.to_le_bytes());
            e[8..12].copy_from_slice(&size.to_le_bytes());
        }
        (h, 1_594_394)
    }

    #[test]
    fn selects_ce_image_per_cut() {
        let (h, len) = fw2_like();
        let m = Mfw::parse(&h, len).expect("valid");
        assert_eq!(m.version, [0, 29, 29, 19]);
        assert_eq!(m.normal(1).map(|i| (i.cv, i.size)), Ok((1, 327_080)));
        assert_eq!(m.normal(2).map(|i| i.shift), Ok(921_792));
        // A newer cut takes the closest older image.
        assert_eq!(m.normal(4).map(|i| i.cv), Ok(2));
        assert_eq!(m.normal(0), Err(MfwError::NoImage));
        assert_eq!(m.select(fw_type::WOWLAN, 2).map(|i| i.size), Some(270_256));
    }

    #[test]
    fn rejects_bad_files() {
        let (mut h, len) = fw2_like();
        assert_eq!(Mfw::parse(&h, 1_000_000).err(), Some(MfwError::Range));
        assert_eq!(Mfw::parse(&h[..20], len).err(), Some(MfwError::Truncated));
        h[0] = 0x52;
        assert_eq!(Mfw::parse(&h, len).err(), Some(MfwError::NotMfw));
        assert_eq!(ce_file_name(2).as_str(), "rtw8852b_fw_ce_cv2.bin");
    }
}
