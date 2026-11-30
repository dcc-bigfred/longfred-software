//! Persistence on ESP32-C6: NVS partition in the SPI flash.
//!
//! Channels, commands and the task logic are in [`state`] (shared by all boards).

pub use longfred_app::storage::*;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_hal::rng::Rng;
use esp_storage::FlashStorage;
use heapless::String;
use log::warn;
use longfred_proto::persist::{MAX_WIFI_HOSTNAME_LEN, PersistRecord};

/// Flash mutex shared by NVS persistence and HTTP OTA.
pub type SharedFlash = Mutex<CriticalSectionRawMutex, FlashStorage<'static>>;

const SECTOR: usize = 4096;

/// `read_partition_table` rejects a buffer longer than [`PARTITION_TABLE_MAX_LEN`]
/// (0xC00). A 4 KiB sector-sized buffer used to make every NVS load/store fail.
fn load(flash: &mut FlashStorage<'_>) -> Option<PersistRecord> {
    let mut pt_buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let pt = match read_partition_table(flash, &mut pt_buf) {
        Ok(pt) => pt,
        Err(e) => {
            warn!("storage: partition table read failed: {e:?}");
            return None;
        }
    };
    let nvs = match pt.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)) {
        Ok(Some(nvs)) => nvs,
        Ok(None) => {
            warn!("storage: nvs partition not found");
            return None;
        }
        Err(e) => {
            warn!("storage: nvs lookup failed: {e:?}");
            return None;
        }
    };
    let mut region = nvs.as_embedded_storage(flash);
    let mut sector = [0u8; SECTOR];
    if ReadNorFlash::read(&mut region, 0, &mut sector).is_err() {
        warn!("storage: nvs sector read failed");
        return None;
    }
    PersistRecord::decode(&sector)
}

fn persist(flash: &mut FlashStorage<'_>, rec: &PersistRecord) -> bool {
    let mut pt_buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let pt = match read_partition_table(flash, &mut pt_buf) {
        Ok(pt) => pt,
        Err(e) => {
            warn!("storage: partition table read failed: {e:?}");
            return false;
        }
    };
    let nvs = match pt.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)) {
        Ok(Some(nvs)) => nvs,
        Ok(None) => {
            warn!("storage: nvs partition not found");
            return false;
        }
        Err(e) => {
            warn!("storage: nvs lookup failed: {e:?}");
            return false;
        }
    };
    let mut region = nvs.as_embedded_storage(flash);
    let mut sector = [0xFFu8; SECTOR];
    if rec.encode(&mut sector).is_none() {
        warn!("storage: encode failed");
        return false;
    }
    // Trailing 0xFF is padding so the write length stays a multiple of the
    // flash word (4 B). `encode` returns a variable size that is usually not.
    if let Err(e) = region.erase(0, SECTOR as u32) {
        warn!("storage: erase failed: {e:?}");
        return false;
    }
    if let Err(e) = NorFlash::write(&mut region, 0, &sector) {
        warn!("storage: write failed: {e:?}");
        return false;
    }
    true
}

/// Synchronous NVS write (boot path before the storage task runs).
pub fn write_record(flash: &mut FlashStorage<'_>, rec: &PersistRecord) {
    if !persist(flash, rec) {
        warn!("storage: write_record failed");
    }
}

fn hw_entropy() -> u32 {
    Rng::new().random()
}

/// Load NVS and ensure device id, DHCP hostname and AP password exist (called
/// before embassy-net init).
pub fn ensure_boot(flash: &mut FlashStorage<'_>, boot_entropy: u32) -> BootState {
    let mut rec = load(flash).unwrap_or_default();
    let mut first = Some(boot_entropy);
    let mut rng = move || first.take().unwrap_or_else(hw_entropy);
    if state::ensure_identity(&mut rec, &mut rng) && !persist(flash, &rec) {
        warn!("storage: boot persist failed");
    }
    BootState::from_record(rec)
}

/// Load NVS and ensure device id + DHCP hostname exist (called before embassy-net init).
pub fn ensure_boot_hostname(
    flash: &mut FlashStorage<'_>,
    boot_entropy: u32,
) -> String<MAX_WIFI_HOSTNAME_LEN> {
    ensure_boot(flash, boot_entropy).wifi_hostname
}

/// NVS partition behind the flash mutex shared with HTTP OTA.
struct EspNvs(&'static SharedFlash);

impl state::PersistBackend for EspNvs {
    async fn load(&mut self) -> Option<PersistRecord> {
        let mut g = self.0.lock().await;
        load(&mut g)
    }

    async fn store(&mut self, rec: &PersistRecord) -> bool {
        let mut g = self.0.lock().await;
        persist(&mut g, rec)
    }
}

#[embassy_executor::task]
pub async fn task(flash: &'static SharedFlash, boot_entropy: u32) {
    let mut first = Some(boot_entropy);
    let rng = move || first.take().unwrap_or_else(hw_entropy);
    state::run(EspNvs(flash), rng).await
}
