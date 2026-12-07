//! Power-loss-safe record store on raw NOR flash: two 4 KiB sectors, A/B
//! (plan v1b §6.8). Each write goes to the sector *not* holding the newest
//! valid copy, so a reset during erase/program always leaves one good record.
//!
//! Sector layout: `magic u32 | seq u32 | len u16 | payload[len] | crc32(payload)`.
//! The payload is the encoded [`PersistRecord`] (which has its own CRC too).

use crate::brief::Brief;
use longfred_proto::persist::{PersistRecord, crc32};

use super::state::PersistBackend;

/// Erase unit and record slot size.
pub const SECTOR: usize = 4096;
/// [`SECTOR`] as a flash address offset.
const SECTOR_ADDR: u32 = 4096;
const _: () = assert!(SECTOR_ADDR as usize == SECTOR);
const MAGIC: u32 = 0x4C46_4142; // "LFAB"
const HEADER: usize = 4 + 4 + 2;

/// Minimal NOR flash access used by the store (sector-aligned erase).
#[allow(async_fn_in_trait)]
pub trait NorFlash {
    /// Driver error (logged only).
    type Error: core::fmt::Debug;
    /// Read `buf.len()` bytes at `addr`.
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), Self::Error>;
    /// Erase the 4 KiB sector at `addr` (aligned).
    async fn erase_sector(&mut self, addr: u32) -> Result<(), Self::Error>;
    /// Program `data` at `addr` (bytes must be erased; page splitting is the driver's job).
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), Self::Error>;
}

impl<T: NorFlash> NorFlash for &mut T {
    type Error = T::Error;

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), Self::Error> {
        (**self).read(addr, buf).await
    }

    async fn erase_sector(&mut self, addr: u32) -> Result<(), Self::Error> {
        (**self).erase_sector(addr).await
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), Self::Error> {
        (**self).write(addr, data).await
    }
}

/// One [`NorFlash`] shared by several users (settings store, Wi-Fi blob
/// writer): each operation locks the bus.
pub struct SharedNor<'a, M: embassy_sync::blocking_mutex::raw::RawMutex, F> {
    inner: &'a embassy_sync::mutex::Mutex<M, F>,
}

// Manual: only the reference is copied (a derive would want `M, F: Clone`).
impl<M: embassy_sync::blocking_mutex::raw::RawMutex, F> Clone for SharedNor<'_, M, F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: embassy_sync::blocking_mutex::raw::RawMutex, F> Copy for SharedNor<'_, M, F> {}

impl<'a, M: embassy_sync::blocking_mutex::raw::RawMutex, F> SharedNor<'a, M, F> {
    #[must_use]
    pub const fn new(inner: &'a embassy_sync::mutex::Mutex<M, F>) -> Self {
        Self { inner }
    }
}

impl<M: embassy_sync::blocking_mutex::raw::RawMutex, F: NorFlash> NorFlash for SharedNor<'_, M, F> {
    type Error = F::Error;

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.inner.lock().await.read(addr, buf).await
    }

    async fn erase_sector(&mut self, addr: u32) -> Result<(), Self::Error> {
        self.inner.lock().await.erase_sector(addr).await
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), Self::Error> {
        self.inner.lock().await.write(addr, data).await
    }
}

/// A/B record store at `base` and `base + SECTOR`.
pub struct AbStore<F> {
    flash: F,
    base: u32,
    /// Slot (0/1) and sequence of the newest valid copy.
    newest: Option<(usize, u32)>,
}

impl<F: NorFlash> AbStore<F> {
    #[must_use]
    pub const fn new(flash: F, base: u32) -> Self {
        Self {
            flash,
            base,
            newest: None,
        }
    }

    fn slot_addr(&self, slot: usize) -> u32 {
        self.base + if slot == 0 { 0 } else { SECTOR_ADDR }
    }

    /// Read slot; `Some((seq, payload_len))` with the payload in `buf` when valid.
    async fn read_slot(&mut self, slot: usize, buf: &mut [u8; SECTOR]) -> Option<(u32, usize)> {
        let addr = self.slot_addr(slot);
        self.flash.read(addr, buf).await.ok()?;
        let magic = u32::from_le_bytes(buf[0..4].try_into().ok()?);
        if magic != MAGIC {
            return None;
        }
        let seq = u32::from_le_bytes(buf[4..8].try_into().ok()?);
        let len = usize::from(u16::from_le_bytes(buf[8..10].try_into().ok()?));
        let end = HEADER.checked_add(len)?;
        let crc_bytes = buf.get(end..end + 4)?;
        let stored = u32::from_le_bytes(crc_bytes.try_into().ok()?);
        (crc32(&buf[HEADER..end]) == stored).then_some((seq, len))
    }

    /// Release the flash (e.g. to share the bus).
    pub fn into_inner(self) -> F {
        self.flash
    }
}

impl<F: NorFlash> PersistBackend for AbStore<F> {
    async fn load(&mut self) -> Option<PersistRecord> {
        // One sector buffer (4 KiB less in the storage task,
        // `mem-optimizations.md` R1): slot 0 is read again only when it is
        // the one to decode.
        let mut buf = [0u8; SECTOR];
        let ra = self.read_slot(0, &mut buf).await;
        let rb = self.read_slot(1, &mut buf).await;
        let mut in_buf = 1;
        // Newest first; fall back to the other copy if the record does not decode.
        let mut order = [(0usize, ra), (1usize, rb)];
        if rb.map(|(s, _)| s) > ra.map(|(s, _)| s) {
            order.swap(0, 1);
        }
        for (slot, info) in order {
            let Some((seq, len)) = info else { continue };
            if slot != in_buf {
                // Changed in between (cannot while the task owns U2): skip.
                if self.read_slot(slot, &mut buf).await != info {
                    continue;
                }
                in_buf = slot;
            }
            if let Some(rec) = PersistRecord::decode(&buf[HEADER..HEADER + len]) {
                self.newest = Some((slot, seq));
                return Some(rec);
            }
        }
        // Remember the highest sequence seen so the next write still advances.
        self.newest = match (ra, rb) {
            (Some((sa, _)), Some((sb, _))) => Some(if sa >= sb { (0, sa) } else { (1, sb) }),
            (Some((s, _)), None) => Some((0, s)),
            (None, Some((s, _))) => Some((1, s)),
            (None, None) => None,
        };
        None
    }

    async fn store(&mut self, rec: &PersistRecord) -> bool {
        let mut buf = [0xFFu8; SECTOR];
        let Some(len) = rec.encode(&mut buf[HEADER..SECTOR - 4]) else {
            log::warn!("storage: record does not fit a sector");
            return false;
        };
        let (target, seq) = match self.newest {
            Some((slot, seq)) => (1 - slot, seq.wrapping_add(1)),
            None => (0, 1),
        };
        buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&seq.to_le_bytes());
        // `len` < SECTOR, fits in u16.
        buf[8..10].copy_from_slice(&u16::try_from(len).unwrap_or(0).to_le_bytes());
        let crc = crc32(&buf[HEADER..HEADER + len]);
        let end = HEADER + len;
        buf[end..end + 4].copy_from_slice(&crc.to_le_bytes());
        let addr = self.slot_addr(target);
        if let Err(e) = self.flash.erase_sector(addr).await {
            log::warn!("storage: erase failed: {e:?}", e = Brief(&e));
            return false;
        }
        if let Err(e) = self.flash.write(addr, &buf[..end + 4]).await {
            log::warn!("storage: write failed: {e:?}", e = Brief(&e));
            return false;
        }
        self.newest = Some((target, seq));
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    /// RAM NOR: erase sets 0xFF, program can only clear bits. Can "cut power"
    /// after N programmed bytes.
    struct FakeNor {
        mem: std::vec::Vec<u8>,
        cut_after: Option<usize>,
        programmed: usize,
    }

    impl FakeNor {
        fn new() -> Self {
            Self {
                mem: std::vec![0xFF; 2 * SECTOR],
                cut_after: None,
                programmed: 0,
            }
        }
    }

    impl NorFlash for FakeNor {
        type Error = ();
        async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
            let a = addr as usize;
            buf.copy_from_slice(&self.mem[a..a + buf.len()]);
            Ok(())
        }
        async fn erase_sector(&mut self, addr: u32) -> Result<(), ()> {
            let a = addr as usize;
            self.mem[a..a + SECTOR].fill(0xFF);
            Ok(())
        }
        async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
            for (i, b) in data.iter().enumerate() {
                if self.cut_after.is_some_and(|c| self.programmed >= c) {
                    return Err(());
                }
                self.mem[addr as usize + i] &= b;
                self.programmed += 1;
            }
            Ok(())
        }
    }

    fn rec(name: &str) -> PersistRecord {
        let mut r = PersistRecord::default();
        r.device.name.clear();
        let _ = r.device.name.push_str(name);
        r
    }

    fn block<F: core::future::Future>(f: F) -> F::Output {
        embassy_futures::block_on(f)
    }

    #[test]
    fn empty_flash_loads_nothing_then_roundtrips() {
        let mut s = AbStore::new(FakeNor::new(), 0);
        assert!(block(s.load()).is_none());
        assert!(block(s.store(&rec("one"))));
        assert!(block(s.store(&rec("two"))));
        let mut fresh = AbStore::new(s.into_inner(), 0);
        assert_eq!(
            block(fresh.load()).map(|r| r.device.name),
            Some(rec("two").device.name)
        );
    }

    #[test]
    fn writes_alternate_sectors() {
        let mut s = AbStore::new(FakeNor::new(), 0);
        let _ = block(s.load());
        assert!(block(s.store(&rec("a"))));
        assert_eq!(s.newest.map(|n| n.0), Some(0));
        assert!(block(s.store(&rec("b"))));
        assert_eq!(s.newest.map(|n| n.0), Some(1));
        assert!(block(s.store(&rec("c"))));
        assert_eq!(s.newest.map(|n| n.0), Some(0));
    }

    #[test]
    fn newest_copy_in_either_slot_wins_and_a_bad_one_falls_back() {
        let mut s = AbStore::new(FakeNor::new(), 0);
        let _ = block(s.load());
        for n in ["a", "b", "c"] {
            assert!(block(s.store(&rec(n))));
        }
        // "c" in slot 0 (seq 3), "b" in slot 1 (seq 2).
        let mut fresh = AbStore::new(s.into_inner(), 0);
        assert_eq!(
            block(fresh.load()).map(|r| r.device.name),
            Some(rec("c").device.name)
        );
        assert_eq!(fresh.newest, Some((0, 3)));
        // Newest copy with a valid CRC but an undecodable record: the older.
        let mut flash = fresh.into_inner();
        let len = usize::from(u16::from_le_bytes([flash.mem[8], flash.mem[9]]));
        flash.mem[HEADER..HEADER + len].fill(0xEE);
        let crc = crc32(&flash.mem[HEADER..HEADER + len]);
        flash.mem[HEADER + len..HEADER + len + 4].copy_from_slice(&crc.to_le_bytes());
        let mut fresh = AbStore::new(flash, 0);
        assert_eq!(
            block(fresh.load()).map(|r| r.device.name),
            Some(rec("b").device.name)
        );
        assert_eq!(fresh.newest, Some((1, 2)));
    }

    #[test]
    fn power_loss_during_write_keeps_previous_record() {
        let mut s = AbStore::new(FakeNor::new(), 0);
        let _ = block(s.load());
        assert!(block(s.store(&rec("good"))));
        let mut flash = s.into_inner();
        // Cut power 20 bytes into programming the next copy.
        flash.cut_after = Some(flash.programmed + 20);
        let mut s = AbStore::new(flash, 0);
        let _ = block(s.load());
        assert!(!block(s.store(&rec("lost"))));
        let mut flash = s.into_inner();
        flash.cut_after = None;
        let mut fresh = AbStore::new(flash, 0);
        assert_eq!(
            block(fresh.load()).map(|r| r.device.name),
            Some(rec("good").device.name)
        );
        // And the next write still goes to the damaged slot, not over "good".
        assert!(block(fresh.store(&rec("next"))));
        let mut again = AbStore::new(fresh.into_inner(), 0);
        assert_eq!(
            block(again.load()).map(|r| r.device.name),
            Some(rec("next").device.name)
        );
    }
}
