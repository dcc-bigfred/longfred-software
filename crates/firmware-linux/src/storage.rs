//! Settings in a file, in the layout of the NVS sector (4 KiB, same codec).

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use longfred_app::storage::PersistBackend;
use longfred_proto::persist::PersistRecord;

/// Size of the NVS sector the record is encoded into.
const SECTOR: usize = 4096;

pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub const fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Write to a temporary file in the same directory, then rename it over
    /// the old one: a crash leaves either the old or the new settings.
    fn write(&self, sector: &[u8]) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let mut file = fs::File::create(&tmp)?;
        file.write_all(sector)?;
        file.sync_all()?;
        fs::rename(&tmp, &self.path)
    }
}

impl PersistBackend for FileStore {
    async fn load(&mut self) -> Option<PersistRecord> {
        match fs::read(&self.path) {
            Ok(bytes) => {
                let rec = PersistRecord::decode(&bytes);
                if rec.is_none() {
                    log::warn!("storage: {} does not hold a record", self.path.display());
                }
                rec
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("storage: read {}: {e}", self.path.display());
                None
            }
        }
    }

    async fn store(&mut self, rec: &PersistRecord) -> bool {
        // 0xFF padding, as in erased flash.
        let mut sector = [0xFFu8; SECTOR];
        if rec.encode(&mut sector).is_none() {
            log::warn!("storage: encode failed");
            return false;
        }
        match self.write(&sector) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("storage: write {}: {e}", self.path.display());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use embassy_futures::block_on;
    use longfred_proto::persist::Language;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("longfred-emu-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn a_stored_record_comes_back() {
        let path = temp("roundtrip.bin");
        let mut store = FileStore::new(path.clone());
        assert_eq!(block_on(store.load()), None, "no file yet");
        let rec = PersistRecord {
            language: Language::Pl,
            language_chosen: true,
            ..PersistRecord::default()
        };
        assert!(block_on(store.store(&rec)));
        assert_eq!(block_on(store.load()), Some(rec));
        assert_eq!(
            fs::metadata(&path).ok().map(|m| m.len()),
            Some(SECTOR as u64)
        );
        assert!(!path.with_extension("bin.tmp").exists());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_damaged_file_loads_as_empty() {
        let path = temp("damaged.bin");
        assert!(fs::write(&path, [0x12u8; 64]).is_ok());
        let mut store = FileStore::new(path.clone());
        assert_eq!(block_on(store.load()), None);
        let _ = fs::remove_file(path);
    }
}
