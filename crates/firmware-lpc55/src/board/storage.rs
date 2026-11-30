//! Temporary persistence for bring-up (B0): keeps the record in RAM.
//!
//! Replaced by the GD25Q64 (U2) backend with A/B sectors in B4 (plan v1b §6.8).
//! Every reset starts from defaults; a warning is logged.

use longfred_app::storage::PersistBackend;
use longfred_proto::persist::PersistRecord;

/// RAM-only record store.
#[derive(Default)]
pub struct VolatileStore {
    record: Option<PersistRecord>,
}

impl PersistBackend for VolatileStore {
    async fn load(&mut self) -> Option<PersistRecord> {
        log::warn!("storage: volatile (U2 flash driver not written yet, B4)");
        self.record.clone()
    }

    async fn store(&mut self, rec: &PersistRecord) -> bool {
        self.record = Some(rec.clone());
        true
    }
}
