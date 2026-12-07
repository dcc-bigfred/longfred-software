//! Driver overlay in U2 (plan v1b §5.3, D36): code of a Wi-Fi driver that is
//! linked to run from RAM and kept in U2 instead of the internal flash (the
//! RTL8852BU driver of `longfred-v1b-ax`). The application carries the
//! SHA-256 of its overlay (sealed into the image after linking); the board
//! copies the overlay into its RAM regions at the first dongle start and
//! keeps it there until the next reset.
//!
//! This module (HAL-free): the two slots in U2 — header as in the blob area
//! (written last, after the hash check of the flash copy) — the choice of the
//! slot for a new overlay, and the copy into RAM with the SHA-256 check.
//! Uploads: OTA ([`crate::ota`], overlay before the application) and the
//! Web Serial link ([`crate::usbcfg`], `BlobBegin` with [`OVERLAY_CHIP`]).

use longfred_proto::image::lpc55::{OVERLAY_SLOT_SIZE, OVERLAY_SLOTS};
use sha2::{Digest, Sha256};

use crate::storage::ab::NorFlash;
use crate::usbcfg::blob::{self, BlobWriter};

/// `chip` of an overlay in the slot header and in a Web Serial `BlobBegin`
/// (Wi-Fi module containers use 0–5).
pub const OVERLAY_CHIP: u8 = 0x40;

/// Largest overlay a slot holds.
pub const MAX_LEN: u32 = OVERLAY_SLOT_SIZE - (blob::data_start(0));

/// Why the overlay could not be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The image was not sealed (no digest): built without
    /// `longfred-image-tool seal`.
    NotSealed,
    /// No slot holds the overlay of this image (upload it).
    NotFound,
    /// U2 read failed.
    Flash,
    /// The copy in RAM does not match the digest.
    Digest,
}

/// Slot (base address) and length of the stored overlay with `digest`.
pub async fn find<F: NorFlash>(flash: &mut F, digest: &[u8; 32]) -> Option<(u32, u32)> {
    for base in OVERLAY_SLOTS {
        if let Some(s) = blob::stored(flash, base, OVERLAY_SLOT_SIZE).await
            && s.chip == OVERLAY_CHIP
            && s.sha256 == *digest
        {
            return Some((base, s.len));
        }
    }
    None
}

/// Slot for a new overlay: never the one holding the overlay of the running
/// image (`running`), which must survive an update that is reverted.
///
/// `None` while an update is pending or on trial (bootloader state `Swap`):
/// one slot then holds the overlay of the new image and the other that of
/// the image the bootloader returns to, and neither may be overwritten
/// (`mem-optimizations.md` N1). Uploads wait until the update is confirmed
/// or reverted.
pub async fn spare_slot<F: NorFlash>(flash: &mut F, running: Option<&[u8; 32]>) -> Option<u32> {
    if crate::ota::boot_state(&mut *flash).await == crate::ota::BootState::Trial {
        return None;
    }
    let current = match running {
        Some(d) => find(flash, d).await.map(|(base, _)| base),
        None => None,
    };
    Some(if current == Some(OVERLAY_SLOTS[0]) {
        OVERLAY_SLOTS[1]
    } else {
        OVERLAY_SLOTS[0]
    })
}

/// A [`BlobWriter`] on the spare slot (`None`: see [`spare_slot`]).
pub async fn writer<F: NorFlash>(
    mut flash: F,
    running: Option<&[u8; 32]>,
) -> Option<BlobWriter<F>> {
    let base = spare_slot(&mut flash, running).await?;
    Some(BlobWriter::new(flash, base, OVERLAY_SLOT_SIZE))
}

/// Read chunk. U2 is still on a bit-banged SPI that blocks the executor
/// (~65 ms per 4 KiB at ~0.5 Mbit/s): small chunks with a yield between them
/// keep the encoder, USB0 and the UI running (`mem-optimizations.md` N4;
/// until HS_SPI, B4). [DO WERYFIKACJI na płytce: czas
/// `overlay: … loaded in … ms`.]
const CHUNK: usize = 512;

/// Copy a part of the stored overlay into RAM: the overlay file with
/// `digest` (`len` bytes; it names the file in U2) from byte `offset` into
/// `parts` (in order), and check the SHA-256 of what was copied against
/// `part_digest`. The AX overlay has two such parts, the phases "start" and
/// "run" (D37), which take turns in the same RAM; a part may also be the
/// whole file. On an error the parts hold partial data and must not be run.
///
/// # Errors
/// [`LoadError`].
pub async fn load<F: NorFlash>(
    flash: &mut F,
    digest: &[u8; 32],
    len: u32,
    offset: u32,
    part_digest: &[u8; 32],
    parts: &mut [&mut [u8]],
) -> Result<(), LoadError> {
    if *digest == [0; 32] || *part_digest == [0; 32] {
        return Err(LoadError::NotSealed);
    }
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let (base, stored) = find(flash, digest).await.ok_or(LoadError::NotFound)?;
    // Another length: not the file this image was sealed with.
    let fits = u32::try_from(total)
        .ok()
        .and_then(|t| t.checked_add(offset))
        .is_some_and(|end| end <= len);
    if stored != len || !fits {
        return Err(LoadError::NotFound);
    }
    let mut sha = Sha256::new();
    let mut at = blob::data_start(base) + offset;
    for part in parts.iter_mut() {
        for chunk in part.chunks_mut(CHUNK) {
            flash.read(at, chunk).await.map_err(|_| LoadError::Flash)?;
            sha.update(&*chunk);
            at += u32::try_from(chunk.len()).map_err(|_| LoadError::Flash)?;
            embassy_futures::yield_now().await;
        }
    }
    if sha.finalize().as_slice() == part_digest {
        Ok(())
    } else {
        Err(LoadError::Digest)
    }
}

/// Check that the overlay with `digest` is stored intact (what [`load`]
/// would copy), without a RAM region: the firmware is confirmed after an
/// update only when its overlay would load (`mem-optimizations.md` N2).
///
/// # Errors
/// [`LoadError`].
pub async fn verify<F: NorFlash>(flash: &mut F, digest: &[u8; 32]) -> Result<(), LoadError> {
    if *digest == [0; 32] {
        return Err(LoadError::NotSealed);
    }
    let (base, len) = find(flash, digest).await.ok_or(LoadError::NotFound)?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; CHUNK];
    let mut at = blob::data_start(base);
    let end = at.checked_add(len).ok_or(LoadError::Flash)?;
    while at < end {
        let n = usize::try_from(end - at).map_or(CHUNK, |n| n.min(CHUNK));
        let chunk = &mut buf[..n];
        flash.read(at, chunk).await.map_err(|_| LoadError::Flash)?;
        sha.update(&*chunk);
        at += u32::try_from(n).map_err(|_| LoadError::Flash)?;
        embassy_futures::yield_now().await;
    }
    if sha.finalize().as_slice() == digest {
        Ok(())
    } else {
        Err(LoadError::Digest)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;
    use longfred_proto::webserial::Status;

    struct RamNor(Vec<u8>);

    impl NorFlash for RamNor {
        type Error = ();
        async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
            let a = addr as usize;
            buf.copy_from_slice(self.0.get(a..a + buf.len()).ok_or(())?);
            Ok(())
        }
        async fn erase_sector(&mut self, addr: u32) -> Result<(), ()> {
            let a = addr as usize;
            self.0.get_mut(a..a + 4096).ok_or(())?.fill(0xFF);
            Ok(())
        }
        async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
            for (i, b) in data.iter().enumerate() {
                *self.0.get_mut(addr as usize + i).ok_or(())? &= b;
            }
            Ok(())
        }
    }

    fn block<T>(f: impl core::future::Future<Output = T>) -> T {
        embassy_futures::block_on(f)
    }

    fn ovl(seed: u8, len: usize) -> (Vec<u8>, [u8; 32]) {
        let d: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(seed)).collect();
        let sha = Sha256::digest(&d).into();
        (d, sha)
    }

    /// Upload into the spare slot (as the Web Serial link / OTA do).
    fn install(nor: &mut RamNor, data: &[u8], sha: [u8; 32], running: Option<&[u8; 32]>) {
        block(async {
            let base = spare_slot(nor, running).await.unwrap();
            let mut w = BlobWriter::new(&mut *nor, base, OVERLAY_SLOT_SIZE);
            assert_eq!(
                w.begin(data.len() as u32, sha, OVERLAY_CHIP).await,
                Status::Ok
            );
            for (i, c) in data.chunks(512).enumerate() {
                assert_eq!(w.data((i * 512) as u32, c).await, Status::Ok);
            }
            assert_eq!(w.commit().await, Status::Ok);
        });
    }

    #[test]
    fn load_copies_into_the_parts_and_checks_the_digest() {
        let mut nor = RamNor(std::vec![0xFF; 1 << 20]);
        let (data, sha) = ovl(7, 10_000);
        install(&mut nor, &data, sha, None);
        let (mut a, mut b) = (std::vec![0u8; 6000], std::vec![0u8; 4000]);
        let r = block(load(
            &mut nor,
            &sha,
            10_000,
            0,
            &sha,
            &mut [&mut a[..], &mut b[..]],
        ));
        assert_eq!(r, Ok(()));
        assert_eq!(block(verify(&mut nor, &sha)), Ok(()));
        assert_eq!(block(verify(&mut nor, &[1; 32])), Err(LoadError::NotFound));
        assert_eq!([a, b].concat(), data);
        // Other lengths: another build's overlay.
        let mut c = std::vec![0u8; 9999];
        assert_eq!(
            block(load(&mut nor, &sha, 9999, 0, &sha, &mut [&mut c[..]])),
            Err(LoadError::NotFound)
        );
        let mut c = std::vec![0u8; 10_001];
        assert_eq!(
            block(load(&mut nor, &sha, 10_000, 0, &sha, &mut [&mut c[..]])),
            Err(LoadError::NotFound)
        );
        assert_eq!(
            block(load(&mut nor, &[0; 32], 9999, 0, &sha, &mut [&mut c[..]])),
            Err(LoadError::NotSealed)
        );
        assert_eq!(
            block(load(&mut nor, &sha, 10_000, 0, &[0; 32], &mut [&mut c[..]])),
            Err(LoadError::NotSealed)
        );
        // Damage after the upload is caught on the copy.
        let at = blob::data_start(OVERLAY_SLOTS[0]) as usize + 100;
        nor.0[at] ^= 0x01;
        let mut d = std::vec![0u8; 10_000];
        assert_eq!(
            block(load(&mut nor, &sha, 10_000, 0, &sha, &mut [&mut d[..]])),
            Err(LoadError::Digest)
        );
        assert_eq!(block(verify(&mut nor, &sha)), Err(LoadError::Digest));
    }

    #[test]
    fn phases_load_from_their_offset_with_their_own_digest() {
        // The AX overlay file: phase "start" (two regions), then "run".
        let mut nor = RamNor(std::vec![0xFF; 1 << 20]);
        let (data, sha) = ovl(11, 9000);
        install(&mut nor, &data, sha, None);
        let start_sha: [u8; 32] = Sha256::digest(&data[..5000]).into();
        let run_sha: [u8; 32] = Sha256::digest(&data[5000..]).into();
        let (mut x, mut f) = (std::vec![0u8; 3000], std::vec![0u8; 2000]);
        let r = block(load(
            &mut nor,
            &sha,
            9000,
            0,
            &start_sha,
            &mut [&mut x[..], &mut f[..]],
        ));
        assert_eq!(r, Ok(()));
        assert_eq!([&x[..], &f[..]].concat(), &data[..5000]);
        let (mut x, mut f) = (std::vec![0u8; 2500], std::vec![0u8; 1500]);
        let r = block(load(
            &mut nor,
            &sha,
            9000,
            5000,
            &run_sha,
            &mut [&mut x[..], &mut f[..]],
        ));
        assert_eq!(r, Ok(()));
        assert_eq!([&x[..], &f[..]].concat(), &data[5000..]);
        // The other phase's digest, or a part beyond the file: refused.
        let mut x = std::vec![0u8; 4000];
        assert_eq!(
            block(load(
                &mut nor,
                &sha,
                9000,
                5000,
                &start_sha,
                &mut [&mut x[..]]
            )),
            Err(LoadError::Digest)
        );
        let mut x = std::vec![0u8; 4001];
        assert_eq!(
            block(load(
                &mut nor,
                &sha,
                9000,
                5000,
                &run_sha,
                &mut [&mut x[..]]
            )),
            Err(LoadError::NotFound)
        );
    }

    #[test]
    fn the_running_overlay_survives_updates() {
        let mut nor = RamNor(std::vec![0xFF; 1 << 20]);
        let (a, sha_a) = ovl(3, 5000);
        let (b, sha_b) = ovl(5, 5100);
        let (c, sha_c) = ovl(9, 4900);
        // After ISP: nothing matches, first slot.
        install(&mut nor, &a, sha_a, Some(&sha_a));
        assert_eq!(
            block(find(&mut nor, &sha_a)),
            Some((OVERLAY_SLOTS[0], 5000))
        );
        // Update A → B: B into the other slot, A still there (rollback).
        install(&mut nor, &b, sha_b, Some(&sha_a));
        assert_eq!(
            block(find(&mut nor, &sha_b)),
            Some((OVERLAY_SLOTS[1], 5100))
        );
        assert!(block(find(&mut nor, &sha_a)).is_some());
        // B confirmed, update B → C replaces A, keeps B.
        install(&mut nor, &c, sha_c, Some(&sha_b));
        assert_eq!(
            block(find(&mut nor, &sha_c)),
            Some((OVERLAY_SLOTS[0], 4900))
        );
        assert!(block(find(&mut nor, &sha_b)).is_some());
        assert_eq!(block(find(&mut nor, &sha_a)), None);
    }

    /// Bootloader state of an update that is pending / on trial.
    fn set_trial(nor: &mut RamNor, trial: bool) {
        block(async {
            let mut aligned: crate::ota::Aligned = [0];
            let mut st = embassy_boot::FirmwareState::new(
                crate::ota::U2Part::state(&mut *nor),
                &mut aligned,
            );
            if trial {
                st.mark_updated().await.unwrap();
            } else {
                st.mark_booted().await.unwrap();
            }
        });
    }

    #[test]
    fn no_slot_is_free_while_an_update_is_on_trial() {
        let mut nor = RamNor(std::vec![0xFF; 1 << 20]);
        let (a, sha_a) = ovl(3, 5000);
        let (b, sha_b) = ovl(5, 5100);
        install(&mut nor, &a, sha_a, Some(&sha_a));
        install(&mut nor, &b, sha_b, Some(&sha_a));
        // B swapped in and on trial: A is the fallback, B runs.
        set_trial(&mut nor, true);
        assert_eq!(block(spare_slot(&mut nor, Some(&sha_b))), None);
        assert_eq!(block(spare_slot(&mut nor, None)), None);
        assert!(block(writer(&mut nor, Some(&sha_b))).is_none());
        assert!(block(find(&mut nor, &sha_a)).is_some());
        assert!(block(find(&mut nor, &sha_b)).is_some());
        // Confirmed: A's slot is free again.
        set_trial(&mut nor, false);
        assert_eq!(
            block(spare_slot(&mut nor, Some(&sha_b))),
            Some(OVERLAY_SLOTS[0])
        );
    }
}
