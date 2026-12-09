//! Persistence task logic and channels shared by all boards (no HAL).
//!
//! The chip crate supplies a [`PersistBackend`] (ESP: NVS partition; LPC55: U2
//! flash, plan v1b §6.8) and an entropy source; everything else lives here.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_sync::watch::Watch;
use heapless::String;
use log::{info, warn};
use longfred_proto::action::SpeedMultiplier;
use longfred_proto::persist::{
    AP_PSK_LEN, HandsetUuid, Language, MAX_DEVICE_NAME_LEN, MAX_SAVED_LOCOS, MAX_WIFI_HOSTNAME_LEN,
    NetChannels, PersistRecord, PmkCacheEntry, RosterMode, SavedLoco, SavedServer, StaticIpConfig,
    ap_psk_from_entropy, is_valid_ap_psk, wifi_hostname_from_entropy,
};

/// Latest NVS snapshot. `Watch` (not `Signal`) so domain **and** HTTP provisioning
/// can both see the same record; a `Signal` has a single waiter and the HTTP sync
/// task was consuming the boot snapshot before the UI could apply it.
pub static PERSIST_LOADED: Watch<CriticalSectionRawMutex, PersistRecord, 4> = Watch::new();

/// Publish `rec` to [`PERSIST_LOADED`] subscribers.
pub fn publish_persist(rec: &PersistRecord) {
    PERSIST_LOADED.sender().send(rec.clone());
}

/// Signalled after a storage write that requested acknowledgement
/// ([`StorageCmd::SetProgrammingMode`], [`StorageCmd::ReplaceRecord`]).
/// `true` = flash persist succeeded.
pub static STORAGE_ACK: Signal<CriticalSectionRawMutex, bool> = Signal::new();

pub enum StorageCmd {
    SavePassword {
        ssid: String<32>,
        password: String<64>,
    },
    SaveLocos(heapless::Vec<SavedLoco, MAX_SAVED_LOCOS>),
    SaveNetwork(StaticIpConfig),
    SaveDeviceName(String<MAX_DEVICE_NAME_LEN>),
    /// New Soft-AP WPA2 passphrase (Extras → New AP password).
    RegenerateApPsk,
    SaveLanguage(Language),
    SaveRosterMode(RosterMode),
    SaveSpeedMultiplier(SpeedMultiplier),
    SavePairingCode(String<6>),
    SaveServer(SavedServer),
    /// PMK of the network just joined (saves PBKDF2 at the next start).
    SavePmkCache(PmkCacheEntry),
    /// Channels of the network just joined (the next connect scans them
    /// first). Sent only when they changed: [`save_net_channels`].
    SaveNetChannels(NetChannels),
    SetProgrammingMode(bool),
    /// Replace the whole record with the one queued by
    /// [`try_replace_record`] (not in the command: a 1.8 KiB variant made
    /// every channel slot that large, `mem-optimizations.md` R2).
    ReplaceRecord,
    Clear,
}

pub static STORAGE_CTRL: Channel<CriticalSectionRawMutex, StorageCmd, 4> = Channel::new();

/// The record of a pending [`StorageCmd::ReplaceRecord`] (one at a time).
/// A `Vec` of capacity 1 rather than an `Option`: its empty state is all
/// zeros, so the static stays in `.bss` (an `Option` puts 1.8 KiB in `.data`
/// and the same in flash).
static REPLACEMENT: Mutex<CriticalSectionRawMutex, RefCell<heapless::Vec<PersistRecord, 1>>> =
    Mutex::new(RefCell::new(heapless::Vec::new()));

/// Queue `rec` to replace the stored record; the storage task signals
/// [`STORAGE_ACK`] after writing it. `false`: another replacement is pending
/// or the command channel is full (busy).
pub fn try_replace_record(rec: PersistRecord) -> bool {
    let placed = REPLACEMENT.lock(|c| {
        let mut c = c.borrow_mut();
        c.push(rec).is_ok()
    });
    if !placed {
        return false;
    }
    if STORAGE_CTRL.try_send(StorageCmd::ReplaceRecord).is_err() {
        REPLACEMENT.lock(|c| c.borrow_mut().pop());
        return false;
    }
    true
}

/// The stored channel list of the network with `key`, if any.
#[must_use]
pub fn stored_net_channels(key: u32) -> Option<NetChannels> {
    PERSIST_LOADED
        .try_get()
        .and_then(|r| r.net_channels)
        .filter(|n| n.key == key)
}

/// Queue `entry` for the flash unless the stored record holds the same
/// list already (a write per change, not per connect). `false`: the
/// storage task is busy (the list stays in RAM, the next change retries).
pub fn save_net_channels(entry: NetChannels) -> bool {
    if PERSIST_LOADED
        .try_get()
        .is_some_and(|r| r.net_channels.as_ref() == Some(&entry))
    {
        return true;
    }
    STORAGE_CTRL
        .try_send(StorageCmd::SaveNetChannels(entry))
        .is_ok()
}

/// Boot-time NVS snapshot used to choose STA vs programming path.
#[derive(Clone)]
pub struct BootState {
    pub wifi_hostname: heapless::String<MAX_WIFI_HOSTNAME_LEN>,
    pub programming_mode: bool,
    pub has_wifi_credentials: bool,
    pub record: PersistRecord,
}

impl BootState {
    #[must_use]
    pub fn from_record(record: PersistRecord) -> Self {
        Self {
            wifi_hostname: record.wifi_hostname.clone(),
            programming_mode: record.programming_mode,
            has_wifi_credentials: !record.credentials.is_empty(),
            record,
        }
    }
}

/// Where the record lives (one flash sector / region).
#[allow(async_fn_in_trait)]
pub trait PersistBackend {
    /// Read and decode the stored record; `None` when empty or corrupt.
    async fn load(&mut self) -> Option<PersistRecord>;
    /// Encode and store `rec`; `false` on any flash error.
    async fn store(&mut self, rec: &PersistRecord) -> bool;
}

/// Hardware random numbers.
pub trait Entropy {
    fn next_u32(&mut self) -> u32;
}

impl<F: FnMut() -> u32> Entropy for F {
    fn next_u32(&mut self) -> u32 {
        self()
    }
}

/// Fill in UUID, DHCP hostname and Soft-AP password if missing.
/// Returns `true` when `rec` changed and must be stored.
pub fn ensure_identity(rec: &mut PersistRecord, rng: &mut impl Entropy) -> bool {
    let mut dirty = false;
    if rec.device.uuid.is_nil() {
        rec.device.uuid = HandsetUuid::from_random(random_bytes(rng));
        if rec.device.name.is_empty() {
            rec.device.name.clear();
            let _ = rec.device.name.push_str(crate::config::DEFAULT_DEVICE_NAME);
        }
        dirty = true;
    }
    if rec.wifi_hostname.is_empty() {
        rec.wifi_hostname = wifi_hostname_from_entropy(rng.next_u32());
        dirty = true;
    }
    if !is_valid_ap_psk(rec.ap_psk.as_str()) {
        rec.ap_psk = new_ap_psk(rng);
        dirty = true;
    }
    dirty
}

fn random_bytes<const N: usize>(rng: &mut impl Entropy) -> [u8; N] {
    let mut bytes = [0u8; N];
    for chunk in bytes.chunks_mut(4) {
        let word = rng.next_u32().to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
    bytes
}

/// Fresh Soft-AP passphrase (8 chars `[a-z0-9]`, D23).
pub fn new_ap_psk(rng: &mut impl Entropy) -> heapless::String<AP_PSK_LEN> {
    loop {
        let bytes: [u8; 32] = random_bytes(rng);
        // 32 bytes almost never run out (each byte is rejected with p = 4/256).
        if let Some(psk) = ap_psk_from_entropy(&bytes) {
            return psk;
        }
    }
}

/// Apply one command to `rec`. Returns `true` when the sender waits for
/// [`STORAGE_ACK`].
pub fn apply_cmd(rec: &mut PersistRecord, cmd: StorageCmd, rng: &mut impl Entropy) -> bool {
    match cmd {
        StorageCmd::SavePassword { ssid, password } => {
            rec.set_password(ssid.as_str(), password.as_str());
        }
        StorageCmd::SaveLocos(locos) => rec.locos = locos,
        StorageCmd::SaveNetwork(cfg) => rec.network = Some(cfg),
        StorageCmd::SaveDeviceName(name) => rec.device.name = name,
        StorageCmd::RegenerateApPsk => {
            rec.ap_psk = new_ap_psk(rng);
            info!("storage: new Soft-AP password");
        }
        StorageCmd::SaveLanguage(lang) => {
            rec.language = lang;
            rec.language_chosen = true;
        }
        StorageCmd::SaveRosterMode(mode) => rec.roster_mode = mode,
        StorageCmd::SaveSpeedMultiplier(m) => rec.speed_multiplier = m,
        StorageCmd::SavePairingCode(code) => rec.bigfred_pairing_code = code,
        StorageCmd::SaveServer(server) => rec.last_server = Some(server),
        StorageCmd::SavePmkCache(entry) => rec.pmk_cache = Some(entry),
        StorageCmd::SaveNetChannels(entry) => rec.net_channels = Some(entry),
        StorageCmd::SetProgrammingMode(on) => {
            rec.programming_mode = on;
            return true;
        }
        StorageCmd::ReplaceRecord => {
            if let Some(new_rec) = REPLACEMENT.lock(|c| c.borrow_mut().pop()) {
                *rec = new_rec;
                let _ = ensure_identity(rec, rng);
            }
            return true;
        }
        StorageCmd::Clear => {
            *rec = PersistRecord::default();
            let _ = ensure_identity(rec, rng);
        }
    }
    false
}

/// Storage task body: load, fill in identity, publish, then serve
/// [`STORAGE_CTRL`] forever.
pub async fn run(mut backend: impl PersistBackend, mut rng: impl Entropy) -> ! {
    let mut rec = backend.load().await.unwrap_or_default();
    if ensure_identity(&mut rec, &mut rng) && !backend.store(&rec).await {
        warn!("storage: initial persist failed");
    }
    info!("wifi hostname: {}", rec.wifi_hostname.as_str());
    publish_persist(&rec);

    let rx = STORAGE_CTRL.receiver();
    loop {
        let cmd = rx.receive().await;
        let wants_ack = apply_cmd(&mut rec, cmd, &mut rng);
        let ok = backend.store(&rec).await;
        publish_persist(&rec);
        if wants_ack {
            STORAGE_ACK.signal(ok);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_record_goes_through_the_slot_one_at_a_time() {
        let mut new = PersistRecord::default();
        new.programming_mode = true;
        assert!(try_replace_record(new.clone()));
        // A second one while the first is pending: busy.
        assert!(!try_replace_record(PersistRecord::default()));
        let cmd = core::iter::from_fn(|| STORAGE_CTRL.try_receive().ok())
            .find(|c| matches!(c, StorageCmd::ReplaceRecord));
        assert!(cmd.is_some());
        let mut rec = PersistRecord::default();
        let mut rng = || 7u32;
        assert!(apply_cmd(&mut rec, StorageCmd::ReplaceRecord, &mut rng));
        assert!(rec.programming_mode);
        // Slot free again.
        assert!(try_replace_record(PersistRecord::default()));
        let _ = STORAGE_CTRL.try_receive();
        assert!(apply_cmd(&mut rec, StorageCmd::ReplaceRecord, &mut rng));
        assert!(!rec.programming_mode);
    }

    #[test]
    fn a_record_from_before_the_uuid_gets_one_and_keeps_its_settings() {
        let mut rec = PersistRecord::default();
        rec.set_password("Home", "secret");
        let mut seed = 1u32;
        let mut rng = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed
        };
        assert!(ensure_identity(&mut rec, &mut rng));
        let uuid = rec.device.uuid;
        assert!(!uuid.is_nil());
        assert_eq!(rec.find_password("Home"), Some("secret"));
        // For good: not on the next boot, and not when the name changes.
        assert!(!ensure_identity(&mut rec, &mut rng));
        let mut name = String::new();
        let _ = name.push_str("Yard");
        apply_cmd(&mut rec, StorageCmd::SaveDeviceName(name), &mut rng);
        assert_eq!(rec.device.uuid, uuid);
        assert_eq!(rec.device.name.as_str(), "Yard");
        // A factory reset makes another handset of it.
        apply_cmd(&mut rec, StorageCmd::Clear, &mut rng);
        assert_ne!(rec.device.uuid, uuid);
    }
}
