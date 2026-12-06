//! Firmware update of the LPC55 board over Wi-Fi (plan v1b §10.2, W9), the
//! application side of the embassy-boot bootloader: the uploaded
//! `longfred-v1b*.app.bin` (application + [`Lpc55Footer`]) is streamed into
//! the DFU partition in U2 while its SHA-256 is computed; a valid image
//! (same board and Wi-Fi image, digest) is marked for the swap and the board
//! resets. After the new image started well, [`mark_booted`] stops the
//! rollback.
//!
//! An image with a driver overlay (D36, [`crate::overlay`]) starts with an
//! [`OverlayPrefix`] and the overlay: it goes into the spare overlay slot
//! (never the running image's) before the application into DFU.
//!
//! HAL-free: U2 comes in through [`crate::storage::ab::NorFlash`].

use embassy_boot::{FirmwareState, FirmwareUpdater, FirmwareUpdaterConfig, State};
use embedded_storage_async::nor_flash::{
    ErrorType, NorFlash as BootNor, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use longfred_proto::image::{
    ImageError, LPC55_FOOTER_LEN, Lpc55Footer, OVERLAY_PREFIX_LEN, OverlayPrefix, lpc55,
    validate_lpc55_app_image,
};
use longfred_proto::webserial::Status;
use sha2::{Digest, Sha256};

use crate::overlay::{self, OVERLAY_CHIP};
use crate::storage::ab::NorFlash;
use crate::usbcfg::blob::BlobWriter;

/// A region of U2 as an `embedded-storage` NOR flash (byte writes, 4 KiB
/// sectors) for embassy-boot.
pub struct U2Part<F> {
    flash: F,
    base: u32,
    size: u32,
}

impl<F> U2Part<F> {
    /// embassy-boot DFU partition.
    pub const fn dfu(flash: F) -> Self {
        Self {
            flash,
            base: lpc55::DFU_START,
            size: lpc55::DFU_SIZE,
        }
    }

    /// embassy-boot STATE partition.
    pub const fn state(flash: F) -> Self {
        Self {
            flash,
            base: lpc55::STATE_START,
            size: lpc55::STATE_SIZE,
        }
    }

    fn range(&self, offset: u32, len: usize) -> Result<u32, PartError> {
        let len = u32::try_from(len).map_err(|_| PartError(NorFlashErrorKind::OutOfBounds))?;
        if offset.checked_add(len).is_none_or(|end| end > self.size) {
            return Err(PartError(NorFlashErrorKind::OutOfBounds));
        }
        Ok(self.base + offset)
    }
}

/// Flash error of a [`U2Part`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartError(NorFlashErrorKind);

impl NorFlashError for PartError {
    fn kind(&self) -> NorFlashErrorKind {
        self.0
    }
}

impl<F: NorFlash> ErrorType for U2Part<F> {
    type Error = PartError;
}

impl<F: NorFlash> ReadNorFlash for U2Part<F> {
    const READ_SIZE: usize = 1;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), PartError> {
        let a = self.range(offset, bytes.len())?;
        self.flash
            .read(a, bytes)
            .await
            .map_err(|_| PartError(NorFlashErrorKind::Other))
    }

    fn capacity(&self) -> usize {
        self.size as usize
    }
}

impl<F: NorFlash> BootNor for U2Part<F> {
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = lpc55::U2_SECTOR as usize;

    async fn erase(&mut self, from: u32, to: u32) -> Result<(), PartError> {
        if from % lpc55::U2_SECTOR != 0 || to % lpc55::U2_SECTOR != 0 || to < from {
            return Err(PartError(NorFlashErrorKind::NotAligned));
        }
        let start = self.range(from, (to - from) as usize)?;
        for a in (start..start + (to - from)).step_by(lpc55::U2_SECTOR as usize) {
            self.flash
                .erase_sector(a)
                .await
                .map_err(|_| PartError(NorFlashErrorKind::Other))?;
        }
        Ok(())
    }

    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), PartError> {
        let a = self.range(offset, bytes.len())?;
        self.flash
            .write(a, bytes)
            .await
            .map_err(|_| PartError(NorFlashErrorKind::Other))
    }
}

/// Overlay slots of an upload: U2 and the digest of the running image's
/// overlay (`None`: this image has none — an upload with one is refused).
pub struct OverlaySink<O> {
    /// U2.
    pub flash: O,
    /// Overlay of the running image (kept for the rollback).
    pub running: Option<[u8; 32]>,
}

/// Where the next body byte goes.
enum Phase<O> {
    /// First bytes: overlay prefix or application?
    Head,
    /// Overlay bytes into the spare slot.
    Overlay {
        w: BlobWriter<O>,
        prefix: OverlayPrefix,
        next: u32,
    },
    /// Application (and footer) from body offset `start`.
    App { start: usize },
}

/// One upload into the DFU partition (and an overlay slot).
pub struct OtaWriter<'d, D: NorFlash, S: NorFlash, O: NorFlash> {
    up: FirmwareUpdater<'d, U2Part<D>, U2Part<S>>,
    sha: Sha256,
    total: usize,
    got: usize,
    footer: [u8; LPC55_FOOTER_LEN],
    head: [u8; OVERLAY_PREFIX_LEN],
    phase: Phase<O>,
    ovl: Option<OverlaySink<O>>,
    /// Overlay stored and verified.
    stored: Option<OverlayPrefix>,
}

/// `aligned` buffer of the updater (STATE write size: one byte).
pub type Aligned = [u8; 1];

impl<'d, D: NorFlash, S: NorFlash, O: NorFlash> OtaWriter<'d, D, S, O> {
    /// Start an upload of `content_len` bytes (overlay prefix and overlay,
    /// image and footer).
    ///
    /// # Errors
    /// [`ImageError::TooSmall`] / [`ImageError::TooLarge`].
    pub fn new(
        dfu: D,
        state: S,
        ovl: Option<OverlaySink<O>>,
        aligned: &'d mut Aligned,
        content_len: usize,
    ) -> Result<Self, ImageError> {
        let body = content_len
            .checked_sub(LPC55_FOOTER_LEN)
            .ok_or(ImageError::TooSmall)?;
        let most = lpc55::ACTIVE_SIZE as usize
            + if ovl.is_some() {
                OVERLAY_PREFIX_LEN + overlay::MAX_LEN as usize
            } else {
                0
            };
        if body > most {
            return Err(ImageError::TooLarge);
        }
        let config = FirmwareUpdaterConfig {
            dfu: U2Part::dfu(dfu),
            state: U2Part::state(state),
        };
        Ok(Self {
            up: FirmwareUpdater::new(config, aligned),
            sha: Sha256::new(),
            total: content_len,
            got: 0,
            footer: [0; LPC55_FOOTER_LEN],
            head: [0; OVERLAY_PREFIX_LEN],
            phase: Phase::Head,
            ovl,
            stored: None,
        })
    }

    /// Next part of the body.
    ///
    /// # Errors
    /// Text for the HTTP answer.
    pub async fn push(&mut self, data: &[u8]) -> Result<(), &'static str> {
        let mut data = data
            .get(..(self.total - self.got).min(data.len()))
            .unwrap_or(&[]);
        while !data.is_empty() {
            let n = match &mut self.phase {
                Phase::Head => {
                    let n = (OVERLAY_PREFIX_LEN - self.got).min(data.len());
                    self.head[self.got..self.got + n].copy_from_slice(&data[..n]);
                    self.got += n;
                    if self.got == OVERLAY_PREFIX_LEN {
                        self.decide().await?;
                    }
                    n
                }
                Phase::Overlay { w, prefix, next } => {
                    let n = usize::try_from(prefix.len - *next)
                        .unwrap_or(usize::MAX)
                        .min(data.len());
                    if w.data(*next, &data[..n]).await != Status::Ok {
                        return Err("flash write (overlay)");
                    }
                    *next += u32::try_from(n).map_err(|_| "overlay too large")?;
                    self.got += n;
                    if *next == prefix.len {
                        if w.commit().await != Status::Ok {
                            return Err(ImageError::BadOverlay.message());
                        }
                        self.stored = Some(*prefix);
                        self.phase = Phase::App { start: self.got };
                    }
                    n
                }
                Phase::App { start } => {
                    let start = *start;
                    let n = data.len();
                    self.app(start, self.got - start, data).await?;
                    self.got += n;
                    n
                }
            };
            data = &data[n..];
        }
        // A body shorter than a prefix: all of it is application.
        if matches!(self.phase, Phase::Head) && self.got == self.total {
            self.decide().await?;
        }
        Ok(())
    }

    /// The first bytes are in `head`: overlay or application.
    async fn decide(&mut self) -> Result<(), &'static str> {
        let prefix = <&[u8; OVERLAY_PREFIX_LEN]>::try_from(&self.head[..])
            .ok()
            .and_then(OverlayPrefix::decode);
        if let Some(prefix) = prefix {
            let Some(sink) = self.ovl.take() else {
                return Err(ImageError::BadOverlay.message());
            };
            if prefix.len == 0 || prefix.len > overlay::MAX_LEN {
                return Err(ImageError::BadOverlay.message());
            }
            // Pending / on trial: both slots belong to images in use (N1).
            let mut w = overlay::writer(sink.flash, sink.running.as_ref())
                .await
                .ok_or("an update is on trial: upload again after it is confirmed")?;
            if w.begin(prefix.len, prefix.sha256, OVERLAY_CHIP).await != Status::Ok {
                return Err("flash write (overlay)");
            }
            self.phase = Phase::Overlay { w, prefix, next: 0 };
        } else {
            let head = self.head;
            let n = self.got;
            self.phase = Phase::App { start: 0 };
            self.app(0, 0, &head[..n]).await?;
        }
        Ok(())
    }

    /// Application bytes at application offset `at` to DFU (and the
    /// digest), footer bytes kept aside; the application starts at body
    /// offset `start`.
    async fn app(&mut self, start: usize, at: usize, data: &[u8]) -> Result<(), &'static str> {
        let image_len = self.total - LPC55_FOOTER_LEN - start;
        let n_img = image_len.saturating_sub(at).min(data.len());
        let (img, foot) = data.split_at(n_img);
        if !img.is_empty() {
            self.up
                .write_firmware(at, img)
                .await
                .map_err(|_| "flash write (DFU)")?;
            self.sha.update(img);
        }
        if !foot.is_empty() {
            let f = (at + n_img).saturating_sub(image_len);
            if let Some(dst) = self.footer.get_mut(f..f + foot.len()) {
                dst.copy_from_slice(foot);
            }
        }
        Ok(())
    }

    /// All bytes received: check the image against the footer and the
    /// `running` image name (and the overlay against the footer), then mark
    /// it for the bootloader.
    ///
    /// # Errors
    /// Text for the HTTP answer.
    pub async fn finish(mut self, running: &str) -> Result<Lpc55Footer, &'static str> {
        if self.got != self.total {
            return Err("eof body");
        }
        let Phase::App { start } = self.phase else {
            return Err(ImageError::BadOverlay.message());
        };
        let footer = Lpc55Footer::decode(&self.footer).map_err(ImageError::message)?;
        let digest: [u8; 32] = self.sha.finalize().into();
        validate_lpc55_app_image(&footer, self.total - start, &digest, running)
            .map_err(ImageError::message)?;
        let overlay_ok = match self.stored {
            Some(p) => footer.overlay_sha256 == p.sha256,
            None => !footer.has_overlay(),
        };
        if !overlay_ok {
            return Err(ImageError::BadOverlay.message());
        }
        self.up
            .mark_updated()
            .await
            .map_err(|_| "flash write (STATE)")?;
        Ok(footer)
    }
}

/// What the bootloader did before this start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootState {
    /// Normal start (or an update already confirmed).
    Normal,
    /// First start of a swapped-in update: confirm or it is reverted at the
    /// next reset.
    Trial,
    /// The bootloader reverted a failed update.
    Reverted,
    /// No bootloader state readable.
    Unknown,
}

/// State of the STATE partition.
pub async fn boot_state<S: NorFlash>(state: S) -> BootState {
    let mut aligned: Aligned = [0];
    let mut st = FirmwareState::new(U2Part::state(state), &mut aligned);
    match st.get_state().await {
        Ok(State::Swap) => BootState::Trial,
        Ok(State::Revert) => BootState::Reverted,
        Ok(_) => BootState::Normal,
        Err(_) => BootState::Unknown,
    }
}

/// The running image works: no rollback at the next reset.
///
/// # Errors
/// STATE partition not writable.
pub async fn mark_booted<S: NorFlash>(state: S) -> Result<(), ()> {
    let mut aligned: Aligned = [0];
    let mut st = FirmwareState::new(U2Part::state(state), &mut aligned);
    st.mark_booted().await.map_err(drop)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;
    use embassy_sync::blocking_mutex::raw::NoopRawMutex;
    use embassy_sync::mutex::Mutex;

    use crate::storage::ab::SharedNor;

    /// 8 MiB of erased U2.
    struct RamNor(Vec<u8>);

    impl NorFlash for RamNor {
        type Error = ();
        async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
            let a = addr as usize;
            buf.copy_from_slice(&self.0[a..a + buf.len()]);
            Ok(())
        }
        async fn erase_sector(&mut self, addr: u32) -> Result<(), ()> {
            let a = addr as usize;
            self.0[a..a + 4096].fill(0xFF);
            Ok(())
        }
        async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
            for (i, b) in data.iter().enumerate() {
                self.0[addr as usize + i] &= b;
            }
            Ok(())
        }
    }

    fn image(name: &str, len: usize) -> Vec<u8> {
        let app: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
        let footer = Lpc55Footer {
            image_len: len as u32,
            name: heapless::String::try_from(name).unwrap(),
            version: heapless::String::try_from("1.2.3").unwrap(),
            sha256: Sha256::digest(&app).into(),
            overlay_sha256: [0; 32],
        };
        [app, footer.encode().unwrap().to_vec()].concat()
    }

    /// `prefix | overlay | app | footer`; the footer names `claimed` as the
    /// overlay digest.
    fn image_with_overlay(name: &str, len: usize, ovl: &[u8], claimed: [u8; 32]) -> Vec<u8> {
        let app: Vec<u8> = (0..len).map(|i| (i * 5 + 1) as u8).collect();
        let footer = Lpc55Footer {
            image_len: len as u32,
            name: heapless::String::try_from(name).unwrap(),
            version: heapless::String::try_from("1.2.4").unwrap(),
            sha256: Sha256::digest(&app).into(),
            overlay_sha256: claimed,
        };
        let prefix = OverlayPrefix {
            len: ovl.len() as u32,
            sha256: Sha256::digest(ovl).into(),
        };
        [
            prefix.encode().to_vec(),
            ovl.to_vec(),
            app,
            footer.encode().unwrap().to_vec(),
        ]
        .concat()
    }

    type Sink<'a> = OverlaySink<SharedNor<'a, NoopRawMutex, RamNor>>;

    fn upload_in(
        u2: &Mutex<NoopRawMutex, RamNor>,
        file: &[u8],
        running: &str,
        ovl: Option<Option<[u8; 32]>>,
        chunk: usize,
    ) -> Result<(), &'static str> {
        embassy_futures::block_on(async {
            let mut aligned = [0];
            let sink: Option<Sink<'_>> = ovl.map(|running| OverlaySink {
                flash: SharedNor::new(u2),
                running,
            });
            let mut w = OtaWriter::new(
                SharedNor::new(u2),
                SharedNor::new(u2),
                sink,
                &mut aligned,
                file.len(),
            )
            .map_err(ImageError::message)?;
            // Uneven pieces, as from the socket.
            for c in file.chunks(chunk) {
                w.push(c).await?;
            }
            w.finish(running).await.map(drop)
        })
    }

    fn upload(
        u2: &Mutex<NoopRawMutex, RamNor>,
        file: &[u8],
        running: &str,
    ) -> Result<(), &'static str> {
        upload_in(u2, file, running, None, 1000)
    }

    #[test]
    fn overlay_goes_into_the_spare_slot_before_the_application() {
        for chunk in [1000, 7, 39, 41] {
            let u2 = Mutex::<NoopRawMutex, _>::new(RamNor(std::vec![0xFF; 8 << 20]));
            let old: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
            let old_sha: [u8; 32] = Sha256::digest(&old).into();
            // The running image's overlay in a slot.
            embassy_futures::block_on(async {
                let mut w = crate::overlay::writer(SharedNor::new(&u2), Some(&old_sha))
                    .await
                    .unwrap();
                assert_eq!(w.begin(3000, old_sha, OVERLAY_CHIP).await, Status::Ok);
                assert_eq!(w.data(0, &old).await, Status::Ok);
                assert_eq!(w.commit().await, Status::Ok);
            });
            let ovl: Vec<u8> = (0..5000u32).map(|i| (i % 13) as u8).collect();
            let sha: [u8; 32] = Sha256::digest(&ovl).into();
            let file = image_with_overlay("longfred-v1b-ax", 9000, &ovl, sha);
            assert_eq!(
                upload_in(&u2, &file, "longfred-v1b-ax", Some(Some(old_sha)), chunk),
                Ok(()),
                "chunk {chunk}"
            );
            let app_at = OVERLAY_PREFIX_LEN + ovl.len();
            let dfu = lpc55::DFU_START as usize;
            assert_eq!(
                &u2.try_lock().unwrap().0[dfu..dfu + 9000],
                &file[app_at..app_at + 9000]
            );
            let mut u = SharedNor::new(&u2);
            let new_slot = embassy_futures::block_on(crate::overlay::find(&mut u, &sha));
            let old_slot = embassy_futures::block_on(crate::overlay::find(&mut u, &old_sha));
            assert_eq!(new_slot.map(|s| s.1), Some(5000));
            assert!(old_slot.is_some(), "rollback overlay kept");
            assert_ne!(new_slot.map(|s| s.0), old_slot.map(|s| s.0));
            assert_eq!(
                embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
                BootState::Trial
            );
            // Another upload while this one is pending / on trial: both
            // slots are in use, nothing is overwritten (N1).
            assert_eq!(
                upload_in(&u2, &file, "longfred-v1b-ax", Some(Some(sha)), chunk),
                Err("an update is on trial: upload again after it is confirmed")
            );
            let old_slot = embassy_futures::block_on(crate::overlay::find(&mut u, &old_sha));
            assert!(old_slot.is_some(), "rollback overlay still kept");
        }
    }

    #[test]
    fn overlay_mismatches_are_refused() {
        let u2 = Mutex::<NoopRawMutex, _>::new(RamNor(std::vec![0xFF; 8 << 20]));
        let ovl = [7u8; 2000];
        let sha: [u8; 32] = Sha256::digest(ovl).into();
        let bad = ImageError::BadOverlay.message();
        // This image takes no overlay.
        let file = image_with_overlay("longfred-v1b-ax", 4000, &ovl, sha);
        assert_eq!(upload(&u2, &file, "longfred-v1b-ax"), Err(bad));
        // Footer names another overlay.
        let file = image_with_overlay("longfred-v1b-ax", 4000, &ovl, [1; 32]);
        assert_eq!(
            upload_in(&u2, &file, "longfred-v1b-ax", Some(None), 1000),
            Err(bad)
        );
        // Footer wants an overlay, the file has none.
        let app: Vec<u8> = std::vec![3u8; 4000];
        let footer = Lpc55Footer {
            image_len: 4000,
            name: heapless::String::try_from("longfred-v1b-ax").unwrap(),
            version: heapless::String::try_from("1").unwrap(),
            sha256: Sha256::digest(&app).into(),
            overlay_sha256: sha,
        };
        let file = [app, footer.encode().unwrap().to_vec()].concat();
        assert_eq!(
            upload_in(&u2, &file, "longfred-v1b-ax", Some(None), 1000),
            Err(bad)
        );
        assert_eq!(
            embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
            BootState::Normal,
            "nothing marked"
        );
    }

    #[test]
    fn upload_marks_the_swap_then_boot_confirms() {
        let u2 = Mutex::<NoopRawMutex, _>::new(RamNor(std::vec![0xFF; 8 << 20]));
        // A fresh board: the bootloader never wrote STATE (erased = boot).
        assert_eq!(
            embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
            BootState::Normal
        );
        let file = image("longfred-v1b-rtl", 10_000);
        assert_eq!(upload(&u2, &file, "longfred-v1b-rtl"), Ok(()));
        let dfu = lpc55::DFU_START as usize;
        assert_eq!(
            &u2.try_lock().unwrap().0[dfu..dfu + 10_000],
            &file[..10_000]
        );
        assert_eq!(
            embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
            BootState::Trial,
            "swap requested"
        );
        embassy_futures::block_on(mark_booted(SharedNor::new(&u2))).unwrap();
        assert_eq!(
            embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
            BootState::Normal
        );
    }

    #[test]
    fn wrong_image_or_damage_is_not_marked() {
        let u2 = Mutex::<NoopRawMutex, _>::new(RamNor(std::vec![0xFF; 8 << 20]));
        let file = image("longfred-v1b", 5000);
        assert_eq!(
            upload(&u2, &file, "longfred-v1b-rtl"),
            Err(ImageError::WrongImage.message())
        );
        let mut bad = image("longfred-v1b-rtl", 5000);
        bad[100] ^= 0xFF;
        assert_eq!(
            upload(&u2, &bad, "longfred-v1b-rtl"),
            Err(ImageError::BadDigest.message())
        );
        assert_eq!(
            upload(&u2, &[0u8; 300], "longfred-v1b-rtl"),
            Err(ImageError::BadFooter.message())
        );
        assert_eq!(
            embassy_futures::block_on(boot_state(SharedNor::new(&u2))),
            BootState::Normal,
            "nothing marked"
        );
    }
}
