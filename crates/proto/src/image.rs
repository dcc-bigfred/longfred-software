//! Firmware image checks (host-testable): ESP-IDF application headers and
//! the LPC55S69 OTA image (application binary + [`Lpc55Footer`], plan v1b
//! §10.2; with a driver overlay first an [`OverlayPrefix`] and the overlay,
//! D36) with the flash layout shared by the bootloader and the application
//! ([`lpc55`]).

/// ESP-IDF app image magic (`esp_image_header_t.magic`).
pub const ESP_IMAGE_MAGIC: u8 = 0xE9;

/// ESP32-C6 chip id in the app image header (`chip_id`, little-endian).
pub const ESP32C6_CHIP_ID: u16 = 0x000D;

/// Size of `esp_image_header_t`.
pub const ESP_IMAGE_HEADER_LEN: usize = 24;

/// Offset of `chip_id` in the app image header.
const CHIP_ID_OFF: usize = 12;

/// Why an uploaded image was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// Fewer than [`ESP_IMAGE_HEADER_LEN`] bytes.
    Truncated,
    /// Magic byte is not [`ESP_IMAGE_MAGIC`].
    BadMagic,
    /// `chip_id` is not ESP32-C6.
    WrongChip,
    /// Declared length is smaller than the header.
    TooSmall,
    /// Declared length exceeds the inactive OTA slot.
    TooLarge,
    /// LPC55: no valid footer (magic, format, chip, CRC).
    BadFooter,
    /// LPC55: built for another board / Wi-Fi image than the running one.
    WrongImage,
    /// LPC55: length or SHA-256 of the received image differ from the footer.
    BadDigest,
    /// LPC55: the driver overlay is missing, not wanted or does not belong
    /// to the application.
    BadOverlay,
}

impl ImageError {
    /// Text for the HTTP 400 answer of the upload.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Truncated => "image header truncated",
            Self::BadMagic => "not an ESP app image (use .app.bin, not merged)",
            Self::WrongChip => "image is not for ESP32-C6",
            Self::TooSmall => "image too small",
            Self::TooLarge => "image larger than OTA slot",
            Self::BadFooter => "not a LongFred v1b image (use longfred-v1b*.app.bin)",
            Self::WrongImage => "image for another board or Wi-Fi module",
            Self::BadDigest => "image damaged (length or SHA-256)",
            Self::BadOverlay => "driver overlay missing or not of this image",
        }
    }
}

/// Flash layout of `LongFred` v1b with the embassy-boot bootloader (§6.8,
/// §10.2): bootloader and application in the internal flash, update and
/// state partitions in U2 (GD25Q64).
pub mod lpc55 {
    /// Bootloader: internal flash `0x0000..0x4000` (16 KiB; 32 KiB until
    /// 2026-12-02 — the bootloader is ~6 KiB).
    pub const BOOT_START: u32 = 0x0000_0000;
    /// Application (embassy-boot ACTIVE): `0x4000..0x9D000` (612 KiB; the
    /// protected flash region follows).
    pub const ACTIVE_START: u32 = 0x0000_4000;
    pub const ACTIVE_SIZE: u32 = 0x0009_9000;
    /// embassy-boot STATE in U2 (one 4 KiB sector).
    pub const STATE_START: u32 = 0x0000_2000;
    pub const STATE_SIZE: u32 = 0x1000;
    /// embassy-boot DFU in U2 (1 MiB; at least ACTIVE plus one 4 KiB page).
    pub const DFU_START: u32 = 0x0011_0000;
    pub const DFU_SIZE: u32 = 0x0010_0000;
    /// Internal flash page (program / erase unit of the ROM API).
    pub const IFLASH_PAGE: u32 = 512;
    /// U2 sector (erase unit), also the swap page of the bootloader.
    pub const U2_SECTOR: u32 = 4096;

    /// Driver overlay slots in U2 (D36): two, so that the overlay of the
    /// running image survives an update until the new one confirmed itself
    /// (rollback). Each: a header sector and the overlay. In the former
    /// `LFAB` area (moved to `0x210000` on 2026-12-01). 128 KiB each since
    /// the overlay has two phases (D37, 2026-12-03; until then 64 KiB at
    /// `0x010000` / `0x020000`).
    pub const OVERLAY_SLOTS: [u32; 2] = [0x0001_0000, 0x0003_0000];
    pub const OVERLAY_SLOT_SIZE: u32 = 0x0002_0000;

    const _: () = assert!(DFU_SIZE >= ACTIVE_SIZE + U2_SECTOR);
    const _: () = assert!(OVERLAY_SLOTS[0] + OVERLAY_SLOT_SIZE <= OVERLAY_SLOTS[1]);
    const _: () = assert!(OVERLAY_SLOTS[1] + OVERLAY_SLOT_SIZE <= DFU_START);
    const _: () = assert!(ACTIVE_SIZE % U2_SECTOR == 0 && ACTIVE_START % U2_SECTOR == 0);
}

/// Magic of the LPC55 OTA image footer.
pub const LPC55_FOOTER_MAGIC: [u8; 4] = *b"LFOT";
/// Length of the footer at the end of `longfred-v1b*.app.bin`.
pub const LPC55_FOOTER_LEN: usize = 128;
const LPC55_FORMAT: u8 = 1;
/// Chip code in the footer (LPC55S69).
pub const LPC55S69_CHIP: u8 = 0x55;
const NAME_LEN: usize = 24;

/// Footer of an LPC55 OTA image: `magic "LFOT" | format | chip | 0 0 |
/// image_len u32 | name [24] | version [24] | sha256 [32] |
/// overlay_sha256 [32] | crc32(footer[..124])`, integers little-endian,
/// strings NUL-padded; `overlay_sha256` all zero = image without a driver
/// overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lpc55Footer {
    /// Application bytes before the footer.
    pub image_len: u32,
    /// Image name (`longfred-v1b`, `longfred-v1b-rtl`, …).
    pub name: heapless::String<24>,
    /// Firmware version string.
    pub version: heapless::String<24>,
    /// SHA-256 of the application bytes.
    pub sha256: [u8; 32],
    /// SHA-256 of the driver overlay ([`OverlayPrefix`]); zero = none.
    pub overlay_sha256: [u8; 32],
}

impl Lpc55Footer {
    /// Encode (`None` when a string is too long).
    #[must_use]
    pub fn encode(&self) -> Option<[u8; LPC55_FOOTER_LEN]> {
        let mut f = [0u8; LPC55_FOOTER_LEN];
        f[..4].copy_from_slice(&LPC55_FOOTER_MAGIC);
        f[4] = LPC55_FORMAT;
        f[5] = LPC55S69_CHIP;
        f[8..12].copy_from_slice(&self.image_len.to_le_bytes());
        f.get_mut(12..12 + self.name.len())?
            .copy_from_slice(self.name.as_bytes());
        f.get_mut(36..36 + self.version.len())?
            .copy_from_slice(self.version.as_bytes());
        f[60..92].copy_from_slice(&self.sha256);
        f[92..124].copy_from_slice(&self.overlay_sha256);
        let crc = crate::persist::crc32(&f[..124]);
        f[124..].copy_from_slice(&crc.to_le_bytes());
        Some(f)
    }

    /// Decode and check magic, format, chip and CRC.
    ///
    /// # Errors
    /// [`ImageError::BadFooter`].
    pub fn decode(f: &[u8]) -> Result<Self, ImageError> {
        let f: &[u8; LPC55_FOOTER_LEN] = f.try_into().map_err(|_| ImageError::BadFooter)?;
        let crc = u32::from_le_bytes([f[124], f[125], f[126], f[127]]);
        if f[..4] != LPC55_FOOTER_MAGIC
            || f[4] != LPC55_FORMAT
            || f[5] != LPC55S69_CHIP
            || crc != crate::persist::crc32(&f[..124])
        {
            return Err(ImageError::BadFooter);
        }
        let text = |b: &[u8]| -> Result<heapless::String<24>, ImageError> {
            let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            let s = core::str::from_utf8(&b[..n]).map_err(|_| ImageError::BadFooter)?;
            heapless::String::try_from(s).map_err(|_| ImageError::BadFooter)
        };
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&f[60..92]);
        let mut overlay_sha256 = [0u8; 32];
        overlay_sha256.copy_from_slice(&f[92..124]);
        Ok(Self {
            image_len: u32::from_le_bytes([f[8], f[9], f[10], f[11]]),
            name: text(&f[12..12 + NAME_LEN])?,
            version: text(&f[36..36 + NAME_LEN])?,
            sha256,
            overlay_sha256,
        })
    }

    /// The image has a driver overlay.
    #[must_use]
    pub fn has_overlay(&self) -> bool {
        self.overlay_sha256 != [0; 32]
    }
}

/// Magic of the [`OverlayPrefix`].
pub const OVERLAY_MAGIC: [u8; 4] = *b"LFOV";
/// Length of the [`OverlayPrefix`].
pub const OVERLAY_PREFIX_LEN: usize = 40;

/// Start of an LPC55 OTA file with a driver overlay (D36): `magic "LFOV" |
/// len u32 | sha256 [32]`, then `len` overlay bytes, then the application
/// and its [`Lpc55Footer`]. An application never starts with the magic (its
/// first word is the initial stack pointer in RAM).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPrefix {
    /// Overlay bytes after the prefix.
    pub len: u32,
    /// Their SHA-256 (also in the footer and sealed into the application).
    pub sha256: [u8; 32],
}

impl OverlayPrefix {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> [u8; OVERLAY_PREFIX_LEN] {
        let mut b = [0u8; OVERLAY_PREFIX_LEN];
        b[..4].copy_from_slice(&OVERLAY_MAGIC);
        b[4..8].copy_from_slice(&self.len.to_le_bytes());
        b[8..].copy_from_slice(&self.sha256);
        b
    }

    /// Decode; `None` when `b` does not start with the magic.
    #[must_use]
    pub fn decode(b: &[u8; OVERLAY_PREFIX_LEN]) -> Option<Self> {
        if b[..4] != OVERLAY_MAGIC {
            return None;
        }
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&b[8..]);
        Some(Self {
            len: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            sha256,
        })
    }
}

/// Check a received LPC55 OTA image: `content_len` bytes of application and
/// footer (without an overlay prefix and overlay), `digest` = SHA-256 of the
/// application bytes, `running` = name of the running image (the same board
/// and Wi-Fi image only: another one would leave the dongle without its
/// driver). The overlay is checked by the caller against
/// [`Lpc55Footer::overlay_sha256`].
///
/// # Errors
/// [`ImageError`].
pub fn validate_lpc55_app_image(
    footer: &Lpc55Footer,
    content_len: usize,
    digest: &[u8; 32],
    running: &str,
) -> Result<(), ImageError> {
    let image = content_len
        .checked_sub(LPC55_FOOTER_LEN)
        .ok_or(ImageError::TooSmall)?;
    if image < 1024 {
        return Err(ImageError::TooSmall);
    }
    if image > lpc55::ACTIVE_SIZE as usize {
        return Err(ImageError::TooLarge);
    }
    if footer.name.as_str() != running {
        return Err(ImageError::WrongImage);
    }
    if footer.image_len as usize != image || footer.sha256 != *digest {
        return Err(ImageError::BadDigest);
    }
    Ok(())
}

/// Validate an ESP32-C6 app image (not a merged flash dump).
pub fn validate_esp32c6_app_image(
    prefix: &[u8],
    content_len: usize,
    slot_len: usize,
) -> Result<(), ImageError> {
    if content_len < ESP_IMAGE_HEADER_LEN {
        return Err(ImageError::TooSmall);
    }
    if content_len > slot_len {
        return Err(ImageError::TooLarge);
    }
    if prefix.len() < ESP_IMAGE_HEADER_LEN {
        return Err(ImageError::Truncated);
    }
    if prefix[0] != ESP_IMAGE_MAGIC {
        return Err(ImageError::BadMagic);
    }
    let chip = u16::from_le_bytes([prefix[CHIP_ID_OFF], prefix[CHIP_ID_OFF + 1]]);
    if chip != ESP32C6_CHIP_ID {
        return Err(ImageError::WrongChip);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(magic: u8, chip: u16) -> [u8; ESP_IMAGE_HEADER_LEN] {
        let mut h = [0u8; ESP_IMAGE_HEADER_LEN];
        h[0] = magic;
        let b = chip.to_le_bytes();
        h[CHIP_ID_OFF] = b[0];
        h[CHIP_ID_OFF + 1] = b[1];
        h
    }

    #[test]
    fn accepts_c6_app_header() {
        let h = header(ESP_IMAGE_MAGIC, ESP32C6_CHIP_ID);
        assert_eq!(validate_esp32c6_app_image(&h, 4096, 0x3C0000), Ok(()));
    }

    #[test]
    fn rejects_wrong_magic() {
        let h = header(0x00, ESP32C6_CHIP_ID);
        assert_eq!(
            validate_esp32c6_app_image(&h, 4096, 0x3C0000),
            Err(ImageError::BadMagic)
        );
    }

    #[test]
    fn rejects_wrong_chip() {
        let h = header(ESP_IMAGE_MAGIC, 0x0005);
        assert_eq!(
            validate_esp32c6_app_image(&h, 4096, 0x3C0000),
            Err(ImageError::WrongChip)
        );
    }

    #[test]
    fn rejects_oversized() {
        let h = header(ESP_IMAGE_MAGIC, ESP32C6_CHIP_ID);
        assert_eq!(
            validate_esp32c6_app_image(&h, 0x3C0001, 0x3C0000),
            Err(ImageError::TooLarge)
        );
    }

    fn footer() -> Lpc55Footer {
        Lpc55Footer {
            image_len: 4096,
            name: heapless::String::try_from("longfred-v1b-rtl").unwrap(),
            version: heapless::String::try_from("0.4.0").unwrap(),
            sha256: [0xA5; 32],
            overlay_sha256: [0; 32],
        }
    }

    #[test]
    fn overlay_prefix_and_footer_field() {
        let p = OverlayPrefix {
            len: 47_000,
            sha256: [0x3C; 32],
        };
        let b = p.encode();
        assert_eq!(&b[..4], b"LFOV");
        assert_eq!(OverlayPrefix::decode(&b), Some(p));
        // An application starts with its stack pointer, never the magic.
        let mut app = [0u8; OVERLAY_PREFIX_LEN];
        app[..4].copy_from_slice(&0x2004_0000u32.to_le_bytes());
        assert_eq!(OverlayPrefix::decode(&app), None);
        let mut f = footer();
        assert!(!f.has_overlay());
        f.overlay_sha256 = [0x3C; 32];
        let e = f.encode().unwrap();
        assert_eq!(&e[92..124], &[0x3C; 32]);
        let d = Lpc55Footer::decode(&e).unwrap();
        assert!(d.has_overlay());
        assert_eq!(d, f);
    }

    #[test]
    fn lpc55_footer_round_trip_and_checks() {
        let f = footer();
        let b = f.encode().unwrap();
        assert_eq!(&b[..6], b"LFOT\x01\x55");
        assert_eq!(Lpc55Footer::decode(&b), Ok(f.clone()));
        let mut bad = b;
        bad[20] ^= 1;
        assert_eq!(Lpc55Footer::decode(&bad), Err(ImageError::BadFooter));
        let total = 4096 + LPC55_FOOTER_LEN;
        let ok = validate_lpc55_app_image(&f, total, &[0xA5; 32], "longfred-v1b-rtl");
        assert_eq!(ok, Ok(()));
        assert_eq!(
            validate_lpc55_app_image(&f, total, &[0xA5; 32], "longfred-v1b"),
            Err(ImageError::WrongImage)
        );
        assert_eq!(
            validate_lpc55_app_image(&f, total, &[0; 32], "longfred-v1b-rtl"),
            Err(ImageError::BadDigest)
        );
        assert_eq!(
            validate_lpc55_app_image(&f, total + 1, &[0xA5; 32], "longfred-v1b-rtl"),
            Err(ImageError::BadDigest)
        );
        let huge = lpc55::ACTIVE_SIZE as usize + 1 + LPC55_FOOTER_LEN;
        assert_eq!(
            validate_lpc55_app_image(&f, huge, &[0xA5; 32], "longfred-v1b-rtl"),
            Err(ImageError::TooLarge)
        );
    }

    #[test]
    fn rejects_truncated_prefix() {
        let h = header(ESP_IMAGE_MAGIC, ESP32C6_CHIP_ID);
        assert_eq!(
            validate_esp32c6_app_image(&h[..8], 4096, 0x3C0000),
            Err(ImageError::Truncated)
        );
    }
}
