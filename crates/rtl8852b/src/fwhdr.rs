//! Firmware image header of the 8852B (rtw89 `fw.c`
//! `rtw89_fw_hdr_parser_v0`, `fw.h` `struct rtw89_fw_hdr`): eight header
//! words, `sec_num` section descriptors of four words, an optional dynamic
//! header, then the sections back to back. A security section (type 9) is
//! followed by its signatures: `mssc` × 512 bytes, or a formatted MSS key
//! pool (`mssc` low byte 0xFF).
//!
//! The header goes to the firmware as `H2C_FUNC_MAC_FWHDR_DL` with the part
//! size set to [`PART_SIZE`] (`__rtw89_fw_download_tweak_hdr_v0`); the
//! sections follow in parts of that size. Choosing a signing key (secure
//! boot, from the eFuse) is not done: such a dongle is reported.
//!
//! The image (~327 KB) is never in RAM: it is read through [`ImageRead`],
//! on the board a file of the `LFAB` container in U2 ([`FileImage`]).

use longfred_80211::files::FirmwareFiles;

/// `FWDL_SECTION_PER_PKT_LEN` (AX chips).
pub const PART_SIZE: u32 = 2020;
/// `FWDL_SECTION_MAX_NUM`.
pub const MAX_SECTIONS: usize = 10;
const HDR_WORDS: usize = 8;
const SECTION_LEN: usize = 16;
/// `FWDL_SECTION_CHKSUM_LEN`.
const CHKSUM_LEN: u32 = 8;
/// `FWDL_SECURITY_SECTION_TYPE`.
pub const SECURITY_SECTION: u8 = 9;
/// `FWDL_SECURITY_SIGLEN`.
const SIG_LEN: u32 = 512;
/// `FORMATTED_MSSC`.
const FORMATTED_MSSC: u32 = 0xFF;
/// `mss_signature`.
const MSS_SIGNATURE: [u8; 8] = *b"MSSKPOOL";
/// `sizeof(struct rtw89_fw_mss_pool_hdr)`.
const MSS_POOL_HDR_LEN: usize = 32;
/// `FWDL_MSS_POOL_DEFKEYSETS_SIZE`.
const MSS_DEFKEYSETS_SIZE: usize = 8;

/// One section of the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    /// `FWSECTION_HDR_W1_SECTIONTYPE`.
    pub kind: u8,
    /// Bytes sent (with the 8-byte checksum when present).
    pub len: u32,
    /// Download address (bits 28:0).
    pub dl_addr: u32,
    pub redl: bool,
    /// Offset of the section data in the image.
    pub offset: usize,
    /// A second security section: not sent.
    pub ignore: bool,
}

/// Parsed image header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwInfo {
    /// major.minor.sub.index.
    pub version: [u8; 4],
    /// Header bytes (with the dynamic header).
    pub hdr_len: usize,
    pub dynamic_hdr_len: usize,
    pub idmem_share_mode: u8,
    pub sections: heapless::Vec<Section, MAX_SECTIONS>,
}

/// Why an image is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FwHdrError {
    Truncated,
    /// Header version other than 0.
    Version(u8),
    SectionCount(u32),
    DynamicHeader,
    /// Bad MSS key pool.
    KeyPool,
    /// Sections do not end at the end of the image.
    Size,
    /// The chip wants a signed download (secure boot): not supported yet.
    SecureBoot,
    /// The image source failed (details logged by the source).
    Read,
}

/// Random access to a firmware image.
#[allow(async_fn_in_trait)]
pub trait ImageRead {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `buf.len()` bytes at `offset`.
    ///
    /// # Errors
    /// [`FwHdrError::Truncated`] past the end, [`FwHdrError::Read`].
    async fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), FwHdrError>;
}

impl ImageRead for &[u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    async fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), FwHdrError> {
        let src = self
            .get(offset..offset + buf.len())
            .ok_or(FwHdrError::Truncated)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// A file of [`FirmwareFiles`] as an image.
pub struct FileImage<'a, F> {
    files: &'a mut F,
    name: &'a str,
    len: usize,
}

impl<'a, F: FirmwareFiles> FileImage<'a, F> {
    /// `None` when the file is absent.
    ///
    /// # Errors
    /// [`FwHdrError::Read`].
    pub async fn open(files: &'a mut F, name: &'a str) -> Result<Option<Self>, FwHdrError> {
        let size = files.size(name).await.map_err(|_| FwHdrError::Read)?;
        Ok(size.map(|len| Self {
            files,
            name,
            len: len as usize,
        }))
    }
}

impl<F: FirmwareFiles> ImageRead for FileImage<'_, F> {
    fn len(&self) -> usize {
        self.len
    }

    async fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), FwHdrError> {
        if offset + buf.len() > self.len {
            return Err(FwHdrError::Truncated);
        }
        let at = u32::try_from(offset).map_err(|_| FwHdrError::Truncated)?;
        self.files
            .read(self.name, at, buf)
            .await
            .map_err(|_| FwHdrError::Read)
    }
}

/// Bytes of the header read at once (`hdr_len` is an 8-bit field).
pub const HDR_MAX: usize = 256;

fn word(fw: &[u8], i: usize) -> Result<u32, FwHdrError> {
    let b = fw.get(4 * i..4 * i + 4).ok_or(FwHdrError::Truncated)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn le16(b: &[u8], at: usize) -> Result<usize, FwHdrError> {
    let v = b.get(at..at + 2).ok_or(FwHdrError::Truncated)?;
    Ok(usize::from(u16::from_le_bytes([v[0], v[1]])))
}

/// Length of the signatures after a security section (`__parse_security_section`
/// without secure boot: only the layout).
async fn mssc_len<R: ImageRead>(
    img: &mut R,
    content: usize,
    len: usize,
    mssc: u32,
) -> Result<usize, FwHdrError> {
    if mssc & 0xFF != FORMATTED_MSSC {
        return Ok(mssc as usize * SIG_LEN as usize);
    }
    // __parse_formatted_mssc
    let mut hdr = [0u8; MSS_POOL_HDR_LEN];
    img.read(content + len, &mut hdr).await?;
    if hdr[..8] != MSS_SIGNATURE || hdr[20] != 0 {
        // Signature, or a remap table format other than the bitmask.
        return Err(FwHdrError::KeyPool);
    }
    let key_raw_offset = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let (defen, mssdev_max) = (hdr[16] != 0, usize::from(hdr[21]));
    let (keypair_num, msscust_max, msskey_num_max) =
        (le16(&hdr, 22)?, le16(&hdr, 24)?, le16(&hdr, 26)?);
    let mut rmp = (msskey_num_max * msscust_max * mssdev_max) >> 3;
    if defen {
        rmp += MSS_DEFKEYSETS_SIZE;
    }
    if rmp + MSS_POOL_HDR_LEN != key_raw_offset {
        return Err(FwHdrError::KeyPool);
    }
    // key_sign_len at offset 60 of the section content, in units of 4 bits
    // (>> 2), 512 when 0.
    let mut ksl = [0u8; 2];
    img.read(content + 60, &mut ksl).await?;
    let mut key_sign_len = usize::from(u16::from_le_bytes(ksl)) >> 2;
    if key_sign_len == 0 {
        key_sign_len = 512;
    }
    Ok(MSS_POOL_HDR_LEN + rmp + keypair_num * key_sign_len)
}

/// `rtw89_fw_hdr_parser_v0` of one firmware image (the CE image of the MFW
/// container). `secure_boot` from the eFuse.
///
/// # Errors
/// [`FwHdrError`].
pub async fn parse<R: ImageRead>(img: &mut R, secure_boot: bool) -> Result<FwInfo, FwHdrError> {
    let mut head = [0u8; HDR_MAX];
    let head = &mut head[..img.len().min(HDR_MAX)];
    img.read(0, head).await?;
    let fw: &[u8] = head;
    let w = |i| word(fw, i);
    #[allow(clippy::cast_possible_truncation, reason = "8-bit fields")]
    let field = |v: u32, shift: u32| (v >> shift) as u8;
    let hdr_ver = field(w(3)?, 24);
    if hdr_ver != 0 {
        return Err(FwHdrError::Version(hdr_ver));
    }
    if secure_boot {
        return Err(FwHdrError::SecureBoot);
    }
    let sec_num = (w(6)? >> 8) & 0xFF;
    if sec_num == 0 || sec_num as usize > MAX_SECTIONS {
        return Err(FwHdrError::SectionCount(sec_num));
    }
    let base_hdr_len = 4 * HDR_WORDS + SECTION_LEN * sec_num as usize;
    if base_hdr_len > img.len() {
        return Err(FwHdrError::Truncated);
    }
    let w7 = w(7)?;
    let (hdr_len, dynamic_hdr_len) = if w7 & (1 << 16) != 0 {
        let hdr_len = ((w(3)? >> 16) & 0xFF) as usize;
        let dynamic = hdr_len
            .checked_sub(base_hdr_len)
            .ok_or(FwHdrError::DynamicHeader)?;
        if word(fw, base_hdr_len / 4)? as usize != dynamic {
            return Err(FwHdrError::DynamicHeader);
        }
        (hdr_len, dynamic)
    } else {
        (base_hdr_len, 0)
    };
    let w1 = w(1)?;
    let mut info = FwInfo {
        version: [field(w1, 0), field(w1, 8), field(w1, 16), field(w1, 24)],
        hdr_len,
        dynamic_hdr_len,
        idmem_share_mode: field(w7, 18) & 0xF,
        sections: heapless::Vec::new(),
    };
    let mut bin = hdr_len;
    let mut security_seen = false;
    for i in 0..sec_num as usize {
        let s = HDR_WORDS + 4 * i;
        let (s0, s1, s2) = (w(s)?, w(s + 1)?, w(s + 2)?);
        let mut len = s1 & 0x00FF_FFFF;
        if s1 & (1 << 28) != 0 {
            len += CHKSUM_LEN;
        }
        #[allow(clippy::cast_possible_truncation, reason = "4-bit field")]
        let kind = ((s1 >> 24) & 0xF) as u8;
        let mut ignore = false;
        let extra = if kind == SECURITY_SECTION {
            let n = mssc_len(img, bin, len as usize, s2).await?;
            ignore = security_seen;
            security_seen = true;
            n
        } else {
            0
        };
        let _ = info.sections.push(Section {
            kind,
            len,
            dl_addr: s0 & 0x1FFF_FFFF,
            redl: s1 & (1 << 29) != 0,
            offset: bin,
            ignore,
        });
        bin += len as usize + extra;
    }
    if bin != img.len() {
        return Err(FwHdrError::Size);
    }
    Ok(info)
}

/// The header as downloaded (`__rtw89_fw_download_hdr`, v0): without the
/// dynamic header, `FW_HDR_W7_PART_SIZE` = [`PART_SIZE`]. Returns its length
/// in `out`.
///
/// # Errors
/// `out` too small, [`ImageRead`] errors.
pub async fn download_header<R: ImageRead>(
    img: &mut R,
    info: &FwInfo,
    out: &mut [u8],
) -> Result<usize, FwHdrError> {
    let len = info.hdr_len - info.dynamic_hdr_len;
    let dst = out.get_mut(..len).ok_or(FwHdrError::Truncated)?;
    img.read(0, dst).await?;
    let w7 = (word(dst, 7)? & !0xFFFF) | PART_SIZE;
    dst[28..32].copy_from_slice(&w7.to_le_bytes());
    Ok(len)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Image with two plain sections (one with checksum) and a security
    /// section with 2 plain signatures.
    fn image() -> Vec<u8> {
        let mut h = Vec::new();
        let words = [0u32, 0x0413_1D00, 0, 0, 0, 0, 3 << 8, 0x7F0];
        for w in words {
            h.extend(w.to_le_bytes());
        }
        let secs = [
            (0x2000_0000u32, 100u32 | 1 << 28, 0u32),
            (0x0010_0000, 64, 0),
            (0, 32 | 9 << 24, 2),
        ];
        for (a, b, c) in secs {
            for w in [a, b, c, 0] {
                h.extend(w.to_le_bytes());
            }
        }
        h.extend([0xA1; 108]); // section 0 + checksum
        h.extend([0xB2; 64]);
        h.extend([0xC3; 32 + 2 * 512]);
        h
    }

    fn parse_sync(fw: &[u8], secure: bool) -> Result<FwInfo, FwHdrError> {
        embassy_futures::block_on(parse(&mut &fw[..], secure))
    }

    #[test]
    fn sections_checksum_and_signatures() {
        let fw = image();
        let info = parse_sync(&fw, false).unwrap();
        assert_eq!(info.version, [0, 0x1D, 0x13, 4]);
        assert_eq!(info.hdr_len, 32 + 3 * 16);
        let lens: Vec<_> = info.sections.iter().map(|s| (s.len, s.offset)).collect();
        assert_eq!(lens, [(108, 80), (64, 188), (32, 252)]);
        assert_eq!(info.sections[0].dl_addr, 0, "bits 28:0");
        assert_eq!(
            parse_sync(&fw[..fw.len() - 1], false),
            Err(FwHdrError::Size)
        );
        assert_eq!(parse_sync(&fw, true), Err(FwHdrError::SecureBoot));
        let mut out = [0u8; 128];
        let n = embassy_futures::block_on(download_header(&mut &fw[..], &info, &mut out)).unwrap();
        assert_eq!(n, 80);
        assert_eq!(
            u32::from_le_bytes([out[28], out[29], out[30], out[31]]),
            2020
        );
    }
}
