//! Wi-Fi module firmware store in external NOR flash (plan v1b §6.8, §9.3,
//! D13, D35). The Web Serial page uploads the `LFAB` container; this module
//! only stores bytes and checks SHA-256 — the Wi-Fi drivers parse the
//! container.
//!
//! Area layout: sector 0 = header (written last, after the hash check), data
//! from the next sector. An interrupted upload leaves an erased header, so a
//! half-written blob is never taken as valid.

use crate::brief::Brief;
use longfred_proto::webserial::{BlobState, Status};
use sha2::{Digest, Sha256};

use crate::storage::ab::{NorFlash, SECTOR};

/// Area in U2: 0x210000, 3 MiB (plan §6.8, D35: files of all three Wi-Fi
/// chips, RTL8852B firmware images and tables included). Until 2026-12-01 it
/// was 0x010000, 1 MiB — a container stored there is simply not found
/// (upload again).
pub const BLOB_BASE: u32 = 0x0021_0000;
pub const BLOB_SIZE: u32 = 0x0030_0000;

const SECTOR_U32: u32 = 4096;
/// Start of the stored container (after the header sector).
pub const BLOB_DATA: u32 = BLOB_BASE + SECTOR_U32;
const _: () = assert!(SECTOR_U32 as usize == SECTOR);
const MAGIC: u32 = 0x4257_464C; // "LFWB"
const HEADER_LEN: usize = 4 + 4 + 4 + 32;
const READBACK: usize = 256;
const READBACK_U32: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    len: u32,
    chip: u8,
    sha256: [u8; 32],
}

impl Header {
    fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4..8].copy_from_slice(&self.len.to_le_bytes());
        b[8] = self.chip;
        b[12..44].copy_from_slice(&self.sha256);
        b
    }

    fn decode(b: &[u8; HEADER_LEN]) -> Option<Self> {
        let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        if word(0) != MAGIC {
            return None;
        }
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&b[12..44]);
        Some(Self {
            len: word(4),
            chip: b[8],
            sha256,
        })
    }
}

/// Header of a verified upload in an area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stored {
    /// Bytes stored from [`data_start`].
    pub len: u32,
    /// `chip` of the upload (`BlobBegin`).
    pub chip: u8,
    /// SHA-256 checked on the flash copy before the header was written.
    pub sha256: [u8; 32],
}

/// Header of the verified upload in the area at `base`, `None` when it holds
/// none (reads only the header; the hash was checked at upload time).
pub async fn stored<F: NorFlash>(flash: &mut F, base: u32, size: u32) -> Option<Stored> {
    let mut b = [0u8; HEADER_LEN];
    flash.read(base, &mut b).await.ok()?;
    let h = Header::decode(&b)?;
    (h.len > 0 && h.len <= size.saturating_sub(SECTOR_U32)).then_some(Stored {
        len: h.len,
        chip: h.chip,
        sha256: h.sha256,
    })
}

/// Length of the verified container stored at `base`, `None` when the area
/// holds no valid upload.
pub async fn stored_len<F: NorFlash>(flash: &mut F, base: u32, size: u32) -> Option<u32> {
    stored(flash, base, size).await.map(|s| s.len)
}

/// First data byte of the area at `base` (after the header sector).
#[must_use]
pub const fn data_start(base: u32) -> u32 {
    base + SECTOR_U32
}

enum State {
    Empty,
    Receiving {
        expect: Header,
        next: u32,
        erased_end: u32,
    },
    Valid(Header),
}

/// Sequential writer + verifier for the blob area.
pub struct BlobWriter<F> {
    flash: F,
    base: u32,
    size: u32,
    state: State,
}

impl<F: NorFlash> BlobWriter<F> {
    #[must_use]
    pub const fn new(flash: F, base: u32, size: u32) -> Self {
        Self {
            flash,
            base,
            size,
            state: State::Empty,
        }
    }

    fn data_base(&self) -> u32 {
        data_start(self.base)
    }

    /// Use another area (an upload in progress is dropped).
    pub fn retarget(&mut self, base: u32, size: u32) {
        self.base = base;
        self.size = size;
        self.state = State::Empty;
    }

    /// The flash, e.g. to pick the area before [`Self::retarget`].
    pub fn flash_mut(&mut self) -> &mut F {
        &mut self.flash
    }

    /// Largest blob the area holds.
    #[must_use]
    pub fn capacity(&self) -> u32 {
        self.size.saturating_sub(SECTOR_U32)
    }

    /// Read the header at boot.
    pub async fn load(&mut self) {
        let mut b = [0u8; HEADER_LEN];
        self.state = match self.flash.read(self.base, &mut b).await {
            Ok(()) => match Header::decode(&b) {
                Some(h) if h.len > 0 && h.len <= self.capacity() => State::Valid(h),
                _ => State::Empty,
            },
            Err(e) => {
                log::warn!("blob: header read failed: {e:?}", e = Brief(&e));
                State::Empty
            }
        };
    }

    /// `(state, length, bytes received)`.
    #[must_use]
    pub fn status(&self) -> (BlobState, u32, u32) {
        match &self.state {
            State::Empty => (BlobState::Empty, 0, 0),
            State::Receiving { expect, next, .. } => (BlobState::Receiving, expect.len, *next),
            State::Valid(h) => (BlobState::Valid, h.len, h.len),
        }
    }

    /// Start an upload; invalidates the stored blob first.
    pub async fn begin(&mut self, len: u32, sha256: [u8; 32], chip: u8) -> Status {
        if len == 0 || len > self.capacity() {
            return Status::TooLarge;
        }
        self.state = State::Empty;
        if self.flash.erase_sector(self.base).await.is_err() {
            return Status::FlashError;
        }
        self.state = State::Receiving {
            expect: Header { len, chip, sha256 },
            next: 0,
            erased_end: 0,
        };
        Status::Ok
    }

    /// Write the next chunk. A repeated chunk ending exactly at the current
    /// position (lost acknowledgement) is accepted without writing.
    pub async fn data(&mut self, offset: u32, data: &[u8]) -> Status {
        let data_base = self.data_base();
        let State::Receiving {
            expect,
            next,
            erased_end,
        } = &mut self.state
        else {
            return Status::BlobState;
        };
        let Ok(n) = u32::try_from(data.len()) else {
            return Status::BadRequest;
        };
        if offset.checked_add(n) == Some(*next) && offset < *next {
            return Status::Ok;
        }
        if offset != *next {
            return Status::BlobState;
        }
        let end = offset + n;
        if end > expect.len {
            return Status::TooLarge;
        }
        while *erased_end < end {
            if self
                .flash
                .erase_sector(data_base + *erased_end)
                .await
                .is_err()
            {
                return Status::FlashError;
            }
            *erased_end += SECTOR_U32;
        }
        if self.flash.write(data_base + offset, data).await.is_err() {
            return Status::FlashError;
        }
        *next = end;
        Status::Ok
    }

    /// Check SHA-256 of the flash copy and write the header.
    pub async fn commit(&mut self) -> Status {
        let State::Receiving { expect, next, .. } = &self.state else {
            return Status::BlobState;
        };
        let expect = *expect;
        if *next != expect.len {
            return Status::BlobState;
        }
        let mut hasher = Sha256::new();
        let mut buf = [0u8; READBACK];
        let mut at = 0u32;
        while at < expect.len {
            let chunk = (expect.len - at).min(READBACK_U32);
            let n = usize::try_from(chunk).unwrap_or(READBACK);
            if self
                .flash
                .read(self.data_base() + at, &mut buf[..n])
                .await
                .is_err()
            {
                return Status::FlashError;
            }
            hasher.update(&buf[..n]);
            at += chunk;
        }
        if hasher.finalize().as_slice() != expect.sha256 {
            self.state = State::Empty;
            return Status::BlobHash;
        }
        if self.flash.write(self.base, &expect.encode()).await.is_err() {
            return Status::FlashError;
        }
        self.state = State::Valid(expect);
        Status::Ok
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    struct RamNor(std::vec::Vec<u8>);

    impl NorFlash for RamNor {
        type Error = ();
        async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
            let a = addr as usize;
            buf.copy_from_slice(self.0.get(a..a + buf.len()).ok_or(())?);
            Ok(())
        }
        async fn erase_sector(&mut self, addr: u32) -> Result<(), ()> {
            let a = addr as usize;
            assert_eq!(a % SECTOR, 0);
            self.0.get_mut(a..a + SECTOR).ok_or(())?.fill(0xFF);
            Ok(())
        }
        async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
            for (i, b) in data.iter().enumerate() {
                let cell = self.0.get_mut(addr as usize + i).ok_or(())?;
                *cell &= b;
            }
            Ok(())
        }
    }

    fn block<T>(f: impl core::future::Future<Output = T>) -> T {
        embassy_futures::block_on(f)
    }

    fn sha(data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
    }

    const SIZE: u32 = 4 * SECTOR_U32;

    fn writer() -> BlobWriter<RamNor> {
        // Area at 0x1000 in a 20 KiB "flash", pre-filled with garbage.
        BlobWriter::new(RamNor(std::vec![0x5A; 5 * SECTOR]), SECTOR_U32, SIZE)
    }

    fn upload(w: &mut BlobWriter<RamNor>, data: &[u8], chunk: usize) {
        assert_eq!(block(w.begin(data.len() as u32, sha(data), 2)), Status::Ok);
        for (i, c) in data.chunks(chunk).enumerate() {
            assert_eq!(block(w.data((i * chunk) as u32, c)), Status::Ok);
        }
    }

    #[test]
    fn upload_spanning_sectors_verifies_and_survives_reload() {
        let data: std::vec::Vec<u8> = (0..9000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut w = writer();
        upload(&mut w, &data, 500);
        assert_eq!(w.status(), (BlobState::Receiving, 9000, 9000));
        assert_eq!(block(w.commit()), Status::Ok);
        assert_eq!(w.status(), (BlobState::Valid, 9000, 9000));
        let mut again = BlobWriter::new(w.flash, SECTOR_U32, SIZE);
        block(again.load());
        assert_eq!(again.status().0, BlobState::Valid);
    }

    #[test]
    fn wrong_hash_is_rejected_and_not_valid_after_reload() {
        let data = [1u8; 3000];
        let mut w = writer();
        assert_eq!(block(w.begin(3000, [0; 32], 0)), Status::Ok);
        for (i, c) in data.chunks(512).enumerate() {
            assert_eq!(block(w.data((i * 512) as u32, c)), Status::Ok);
        }
        assert_eq!(block(w.commit()), Status::BlobHash);
        let mut again = BlobWriter::new(w.flash, SECTOR_U32, SIZE);
        block(again.load());
        assert_eq!(again.status().0, BlobState::Empty);
    }

    #[test]
    fn order_and_size_are_enforced() {
        let mut w = writer();
        assert_eq!(block(w.data(0, &[1])), Status::BlobState);
        assert_eq!(block(w.begin(SIZE, [0; 32], 0)), Status::TooLarge);
        assert_eq!(block(w.begin(10, [0; 32], 0)), Status::Ok);
        assert_eq!(block(w.data(4, &[1])), Status::BlobState);
        assert_eq!(block(w.data(0, &[1; 6])), Status::Ok);
        // Resent chunk after a lost ACK: accepted, not rewritten.
        assert_eq!(block(w.data(0, &[1; 6])), Status::Ok);
        assert_eq!(block(w.data(6, &[1; 5])), Status::TooLarge);
        assert_eq!(block(w.commit()), Status::BlobState);
    }

    #[test]
    fn stored_len_reads_the_header() {
        let data = [3u8; 700];
        let mut w = writer();
        assert_eq!(block(stored_len(&mut w.flash, SECTOR_U32, SIZE)), None);
        upload(&mut w, &data, 256);
        assert_eq!(block(w.commit()), Status::Ok);
        assert_eq!(block(stored_len(&mut w.flash, SECTOR_U32, SIZE)), Some(700));
    }

    #[test]
    fn new_upload_invalidates_old_blob() {
        let data = [9u8; 100];
        let mut w = writer();
        upload(&mut w, &data, 64);
        assert_eq!(block(w.commit()), Status::Ok);
        assert_eq!(block(w.begin(50, [0; 32], 0)), Status::Ok);
        let mut again = BlobWriter::new(w.flash, SECTOR_U32, SIZE);
        block(again.load());
        assert_eq!(again.status().0, BlobState::Empty);
    }
}
