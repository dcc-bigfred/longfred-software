//! NVS persistence record serialization (host-testable).

use crate::action::SpeedMultiplier;
use crate::caps::LocoSource;
use crate::command::{LocoId, Protocol};

pub const MAGIC: u32 = 0x4C46_5031; // "LFP1"
pub const VERSION: u16 = 6;
pub const MAX_CREDENTIALS: usize = 8;
pub const MAX_SAVED_LOCOS: usize = 12;
pub const MAX_DEVICE_NAME_LEN: usize = 32;
pub const MAX_WIFI_HOSTNAME_LEN: usize = 16;
pub const MAX_BIGFRED_LOGIN_LEN: usize = 32;
pub const MAX_BIGFRED_PIN_LEN: usize = 16;
pub const MAX_BIGFRED_PAIRING_CODE_LEN: usize = 6;
pub const MAX_STATIC_ROSTER_NAME_LEN: usize = 32;
pub const WIFI_HOSTNAME_PREFIX: &str = "longred_";
pub const WIFI_HOSTNAME_SUFFIX_LEN: usize = 6;

const TAG_CRED: u8 = 1;
const TAG_LOCO: u8 = 2;
const TAG_NET: u8 = 3;
const TAG_DEV: u8 = 4;
const TAG_HOST: u8 = 5;
const TAG_LANG: u8 = 6;
const TAG_PROG: u8 = 7;
const TAG_BIGFRED: u8 = 8;
const TAG_ROSTER: u8 = 9;
const TAG_LANG_CHOSEN: u8 = 10;
const TAG_SERVER: u8 = 11;
/// First extension tag. Tags `>= TAG_EXT_FIRST` (added in v6) are TLV:
/// `tag, len: u8, payload[len]`, so a decoder that does not know a tag skips it.
const TAG_EXT_FIRST: u8 = 12;
const TAG_AP_PSK: u8 = 12;
const TAG_PMK_CACHE: u8 = 13;
const TAG_DISPLAY: u8 = 14;
const TAG_NET_CHANNELS: u8 = 15;
const TAG_SPEED_MULTIPLIER: u8 = 16;
const TAG_UUID: u8 = 17;

/// Soft-AP WPA2 passphrase length (8 chars `[a-z0-9]`, generated on first boot).
pub const AP_PSK_LEN: usize = 8;
/// WPA PMK length (PBKDF2-SHA1 output).
pub const PMK_LEN: usize = 32;
/// Channels remembered for one network ([`NetChannels`]).
pub const MAX_NET_CHANNELS: usize = 8;

/// UI language (stored in NVS).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Language {
    #[default]
    En = 0,
    Pl = 1,
    De = 2,
}

impl Language {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::En),
            1 => Some(Self::Pl),
            2 => Some(Self::De),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Credential {
    pub ssid: heapless::String<32>,
    pub password: heapless::String<64>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SavedLoco {
    pub throttle: u8,
    pub slot: u8,
    pub addr: heapless::String<8>,
}

/// Preferred locomotive source (NVS `TAG_ROSTER`). Maps to [`LocoSource`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RosterMode {
    /// Prefer the station's live roster ([`LocoSource::ServerRoster`]).
    #[default]
    Auto = 0,
    /// Prefer `persist.static_roster` ([`LocoSource::StaticRoster`]).
    Static = 1,
    /// Manual DCC address ([`LocoSource::AddressOnly`]).
    AddressOnly = 2,
}

impl RosterMode {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Auto),
            1 => Some(Self::Static),
            2 => Some(Self::AddressOnly),
            _ => None,
        }
    }

    /// Cycle Auto → Static → AddressOnly → Auto (Extras row).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Auto => Self::Static,
            Self::Static => Self::AddressOnly,
            Self::AddressOnly => Self::Auto,
        }
    }

    /// NVS preference as a [`LocoSource`]. Effective source is resolved separately.
    #[must_use]
    pub const fn as_source(self) -> LocoSource {
        match self {
            Self::Auto => LocoSource::ServerRoster,
            Self::Static => LocoSource::StaticRoster,
            Self::AddressOnly => LocoSource::AddressOnly,
        }
    }
}

/// Static roster entry (address + optional display name).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct StaticRosterEntry {
    pub addr: heapless::String<8>,
    pub name: heapless::String<MAX_STATIC_ROSTER_NAME_LEN>,
}

impl StaticRosterEntry {
    /// Name if set, otherwise the address string.
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            self.addr.as_str()
        } else {
            self.name.as_str()
        }
    }

    fn dcc_addr(&self) -> u16 {
        LocoId::parse(self.addr.as_str())
            .map(|id| id.addr)
            .unwrap_or(u16::MAX)
    }
}

/// Sort static roster entries by DCC address ascending.
pub fn sort_static_roster_by_dcc_addr(entries: &mut [StaticRosterEntry]) {
    crate::model::insertion_sort_by(entries, |a, b| {
        a.dcc_addr()
            .cmp(&b.dcc_addr())
            .then_with(|| a.addr.as_str().cmp(b.addr.as_str()))
            .then_with(|| a.name.as_str().cmp(b.name.as_str()))
    });
}

/// Last command-station endpoint (WiThrottle / Z21).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SavedServer {
    pub ip: [u8; 4],
    pub port: u16,
    pub protocol: Protocol,
}

/// Client IPv4 configuration (DHCP or static).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StaticIpConfig {
    pub dhcp: bool,
    pub ip: [u8; 4],
    pub prefix_len: u8,
    pub gateway: Option<[u8; 4]>,
    pub dns: Option<[u8; 4]>,
}

impl Default for StaticIpConfig {
    fn default() -> Self {
        Self {
            dhcp: true,
            ip: [0, 0, 0, 0],
            prefix_len: 24,
            gateway: None,
            dns: None,
        }
    }
}

/// Cached WPA PMK for one network (PBKDF2 with 4096 iterations is slow on MCUs).
///
/// `key` is [`pmk_cache_key`] of the SSID and passphrase the PMK was derived from;
/// a mismatch means the cache is stale and the PMK must be recomputed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PmkCacheEntry {
    pub key: u32,
    pub pmk: [u8; PMK_LEN],
}

/// Cache key for [`PmkCacheEntry`]: CRC32 over `ssid`, a 0 separator and `passphrase`.
///
/// Not a security boundary (the PMK itself is stored next to it); it only detects
/// that the SSID or passphrase changed since the PMK was derived.
#[must_use]
pub fn pmk_cache_key(ssid: &str, passphrase: &str) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in ssid
        .as_bytes()
        .iter()
        .chain(&[0u8])
        .chain(passphrase.as_bytes())
    {
        crc = crc32_step(crc, b);
    }
    !crc
}

/// Channels on which the last joined network was seen (a mesh of several
/// APs: one SSID, several channels), so the next connect scans those first.
///
/// `key` is [`net_channels_key`] of the SSID; another SSID ignores the list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NetChannels {
    pub key: u32,
    pub channels: heapless::Vec<u8, MAX_NET_CHANNELS>,
}

/// Key of [`NetChannels`]: CRC32 of the SSID.
#[must_use]
pub fn net_channels_key(ssid: &str) -> u32 {
    crc32(ssid.as_bytes())
}

/// Display options stored in NVS (`TAG_DISPLAY`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DisplaySettings {
    /// Panel mounted upside down (e.g. Waveshare module on J5).
    pub rotate_180: bool,
}

/// Length of a UUID in its canonical text form.
pub const UUID_TEXT_LEN: usize = 36;

/// Identity of this handset (random UUID, version 4). Made on the first boot and
/// kept for good: command stations know the handset by it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HandsetUuid([u8; 16]);

impl HandsetUuid {
    /// Not assigned yet.
    pub const NIL: Self = Self([0; 16]);

    /// Sets the version and variant bits on 16 random bytes.
    #[must_use]
    pub const fn from_random(mut bytes: [u8; 16]) -> Self {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(bytes)
    }

    #[must_use]
    pub fn is_nil(&self) -> bool {
        *self == Self::NIL
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Throttle ID for `LocoNet` slots, 1000..=9999: never 0 (slot without a
    /// throttle) and below the values reserved for computers.
    #[must_use]
    pub fn loconet_id(&self) -> u16 {
        let [a, b, c, d, ..] = self.0;
        1000 + (u32::from_be_bytes([a, b, c, d]) % 9000) as u16
    }

    /// Canonical text form, lower case.
    #[must_use]
    pub fn to_text(&self) -> heapless::String<UUID_TEXT_LEN> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = heapless::String::new();
        for (i, b) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                let _ = s.push('-');
            }
            let _ = s.push(HEX[usize::from(b >> 4)] as char);
            let _ = s.push(HEX[usize::from(b & 0x0f)] as char);
        }
        s
    }
}

/// WiThrottle client identity (`N{name}` / `HU{uuid}`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceIdentity {
    pub name: heapless::String<MAX_DEVICE_NAME_LEN>,
    pub uuid: HandsetUuid,
}

impl Default for DeviceIdentity {
    fn default() -> Self {
        let mut name = heapless::String::new();
        let _ = name.push_str("LongFred");
        Self {
            name,
            uuid: HandsetUuid::NIL,
        }
    }
}

impl DeviceIdentity {
    pub const fn empty() -> Self {
        Self {
            name: heapless::String::new(),
            uuid: HandsetUuid::NIL,
        }
    }
}

const WIFI_HOSTNAME_ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// DHCP client hostname (`longred_` + 6 alphanumeric chars).
pub fn wifi_hostname_from_entropy(entropy: u32) -> heapless::String<MAX_WIFI_HOSTNAME_LEN> {
    let mut s = heapless::String::new();
    let _ = s.push_str(WIFI_HOSTNAME_PREFIX);
    let mut state = entropy;
    for _ in 0..WIFI_HOSTNAME_SUFFIX_LEN {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let idx = (state >> 16) as usize % WIFI_HOSTNAME_ALPHABET.len();
        let _ = s.push(WIFI_HOSTNAME_ALPHABET[idx] as char);
    }
    s
}

/// Soft-AP WPA2 passphrase: [`AP_PSK_LEN`] chars from `[a-z0-9]`.
///
/// Uses rejection sampling over `entropy` bytes (bytes `>= 252` are discarded so
/// every character is equally likely). Returns `None` when `entropy` runs out
/// before the passphrase is complete; pass at least 16 bytes from a hardware RNG.
#[must_use]
pub fn ap_psk_from_entropy(entropy: &[u8]) -> Option<heapless::String<AP_PSK_LEN>> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const LIMIT: u8 = 252; // 7 * 36
    let mut s = heapless::String::new();
    for &b in entropy {
        if s.len() == AP_PSK_LEN {
            break;
        }
        if b >= LIMIT {
            continue;
        }
        s.push(ALPHABET[usize::from(b) % ALPHABET.len()] as char)
            .ok()?;
    }
    (s.len() == AP_PSK_LEN).then_some(s)
}

/// `true` when `psk` is a valid Soft-AP passphrase ([`AP_PSK_LEN`] chars `[a-z0-9]`).
#[must_use]
pub fn is_valid_ap_psk(psk: &str) -> bool {
    psk.len() == AP_PSK_LEN
        && psk
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PersistRecord {
    pub credentials: heapless::Vec<Credential, MAX_CREDENTIALS>,
    pub locos: heapless::Vec<SavedLoco, MAX_SAVED_LOCOS>,
    /// `None` = use DHCP (no saved preference).
    pub network: Option<StaticIpConfig>,
    pub device: DeviceIdentity,
    pub wifi_hostname: heapless::String<MAX_WIFI_HOSTNAME_LEN>,
    pub language: Language,
    /// `false` until the user confirms a language (boot wizard or Extras).
    pub language_chosen: bool,
    /// Last successfully selected command station.
    pub last_server: Option<SavedServer>,
    pub programming_mode: bool,
    pub bigfred_login: heapless::String<MAX_BIGFRED_LOGIN_LEN>,
    pub bigfred_pin: heapless::String<MAX_BIGFRED_PIN_LEN>,
    pub bigfred_pairing_code: heapless::String<MAX_BIGFRED_PAIRING_CODE_LEN>,
    pub static_roster: heapless::Vec<StaticRosterEntry, MAX_SAVED_LOCOS>,
    pub roster_mode: RosterMode,
    /// Soft-AP WPA2 passphrase; empty until generated on first boot (v6).
    pub ap_psk: heapless::String<AP_PSK_LEN>,
    /// Cached PMK of the last joined WPA network (v6).
    pub pmk_cache: Option<PmkCacheEntry>,
    /// Display options (v6).
    pub display: DisplaySettings,
    /// Size of one encoder step.
    pub speed_multiplier: SpeedMultiplier,
    /// Channels of the last joined network (v6 extension tag).
    pub net_channels: Option<NetChannels>,
}

impl Default for PersistRecord {
    fn default() -> Self {
        Self {
            credentials: heapless::Vec::new(),
            locos: heapless::Vec::new(),
            network: None,
            device: DeviceIdentity::default(),
            wifi_hostname: heapless::String::new(),
            language: Language::default(),
            language_chosen: false,
            last_server: None,
            programming_mode: false,
            bigfred_login: heapless::String::new(),
            bigfred_pin: heapless::String::new(),
            bigfred_pairing_code: heapless::String::new(),
            static_roster: heapless::Vec::new(),
            roster_mode: RosterMode::default(),
            ap_psk: heapless::String::new(),
            pmk_cache: None,
            display: DisplaySettings::default(),
            speed_multiplier: SpeedMultiplier::default(),
            net_channels: None,
        }
    }
}

impl PersistRecord {
    pub fn find_password(&self, ssid: &str) -> Option<&str> {
        self.credentials
            .iter()
            .find(|c| c.ssid.as_str() == ssid)
            .map(|c| c.password.as_str())
    }

    /// Most recently saved Wi-Fi credential (boot auto-connect).
    pub fn last_credential(&self) -> Option<&Credential> {
        self.credentials.last()
    }

    /// Replace existing password or append; evict oldest when full.
    /// An update moves the credential to the end so [`last_credential`] is MRU.
    pub fn set_password(&mut self, ssid: &str, pw: &str) {
        if let Some(i) = self
            .credentials
            .iter()
            .position(|c| c.ssid.as_str() == ssid)
        {
            let mut c = self.credentials.remove(i);
            c.password.clear();
            let _ = c.password.push_str(pw);
            let _ = self.credentials.push(c);
            return;
        }
        let mut cred = Credential {
            ssid: heapless::String::new(),
            password: heapless::String::new(),
        };
        let _ = cred.ssid.push_str(ssid);
        let _ = cred.password.push_str(pw);
        if self.credentials.push(cred).is_err() {
            let _ = self.credentials.remove(0);
            let mut cred = Credential {
                ssid: heapless::String::new(),
                password: heapless::String::new(),
            };
            let _ = cred.ssid.push_str(ssid);
            let _ = cred.password.push_str(pw);
            let _ = self.credentials.push(cred);
        }
    }

    pub fn encode(&self, buf: &mut [u8]) -> Option<usize> {
        let mut off = 0;
        off = write_u32(buf, off, MAGIC)?;
        off = write_u16(buf, off, VERSION)?;
        off = write_u16(buf, off, self.credentials.len() as u16)?;
        off = write_u16(buf, off, self.locos.len() as u16)?;

        for c in &self.credentials {
            off = write_u8(buf, off, TAG_CRED)?;
            let ssid_len = c.ssid.len() as u8;
            let pw_len = c.password.len() as u8;
            off = write_u8(buf, off, ssid_len)?;
            off = write_u8(buf, off, pw_len)?;
            off = write_bytes(buf, off, c.ssid.as_bytes())?;
            off = write_bytes(buf, off, c.password.as_bytes())?;
        }
        for l in &self.locos {
            off = write_u8(buf, off, TAG_LOCO)?;
            off = write_u8(buf, off, l.throttle)?;
            off = write_u8(buf, off, l.slot)?;
            let addr_len = l.addr.len() as u8;
            off = write_u8(buf, off, addr_len)?;
            off = write_bytes(buf, off, l.addr.as_bytes())?;
        }

        if let Some(n) = &self.network {
            off = write_u8(buf, off, TAG_NET)?;
            off = write_u8(buf, off, n.dhcp as u8)?;
            off = write_bytes(buf, off, &n.ip)?;
            off = write_u8(buf, off, n.prefix_len)?;
            let gw = n.gateway.unwrap_or([0, 0, 0, 0]);
            off = write_u8(buf, off, n.gateway.is_some() as u8)?;
            off = write_bytes(buf, off, &gw)?;
            let dns = n.dns.unwrap_or([0, 0, 0, 0]);
            off = write_u8(buf, off, n.dns.is_some() as u8)?;
            off = write_bytes(buf, off, &dns)?;
        }

        off = write_u8(buf, off, TAG_DEV)?;
        let name_len = self.device.name.len() as u8;
        off = write_u8(buf, off, name_len)?;
        off = write_bytes(buf, off, self.device.name.as_bytes())?;
        // Former four-digit id. The tag keeps its layout; the UUID has its own.
        off = write_u16(buf, off, 0)?;

        if !self.wifi_hostname.is_empty() {
            off = write_u8(buf, off, TAG_HOST)?;
            let host_len = self.wifi_hostname.len() as u8;
            off = write_u8(buf, off, host_len)?;
            off = write_bytes(buf, off, self.wifi_hostname.as_bytes())?;
        }

        off = write_u8(buf, off, TAG_LANG)?;
        off = write_u8(buf, off, self.language.as_u8())?;

        off = write_u8(buf, off, TAG_LANG_CHOSEN)?;
        off = write_u8(buf, off, self.language_chosen as u8)?;

        if let Some(s) = self.last_server {
            off = write_u8(buf, off, TAG_SERVER)?;
            off = write_bytes(buf, off, &s.ip)?;
            off = write_u16(buf, off, s.port)?;
            off = write_u8(buf, off, s.protocol.as_u8())?;
        }

        off = write_u8(buf, off, TAG_PROG)?;
        off = write_u8(buf, off, self.programming_mode as u8)?;

        if !self.bigfred_login.is_empty()
            || !self.bigfred_pin.is_empty()
            || !self.bigfred_pairing_code.is_empty()
        {
            off = write_u8(buf, off, TAG_BIGFRED)?;
            let login_len = self.bigfred_login.len() as u8;
            let pin_len = self.bigfred_pin.len() as u8;
            let code_len = self.bigfred_pairing_code.len() as u8;
            off = write_u8(buf, off, login_len)?;
            off = write_u8(buf, off, pin_len)?;
            off = write_bytes(buf, off, self.bigfred_login.as_bytes())?;
            off = write_bytes(buf, off, self.bigfred_pin.as_bytes())?;
            off = write_u8(buf, off, code_len)?;
            off = write_bytes(buf, off, self.bigfred_pairing_code.as_bytes())?;
        }

        off = write_u8(buf, off, TAG_ROSTER)?;
        off = write_u8(buf, off, self.roster_mode.as_u8())?;
        off = write_u8(buf, off, self.static_roster.len() as u8)?;
        for e in &self.static_roster {
            let addr_len = e.addr.len() as u8;
            let name_len = e.name.len() as u8;
            off = write_u8(buf, off, addr_len)?;
            off = write_u8(buf, off, name_len)?;
            off = write_bytes(buf, off, e.addr.as_bytes())?;
            off = write_bytes(buf, off, e.name.as_bytes())?;
        }

        if !self.device.uuid.is_nil() {
            off = write_ext(buf, off, TAG_UUID, self.device.uuid.as_bytes())?;
        }
        if !self.ap_psk.is_empty() {
            off = write_ext(buf, off, TAG_AP_PSK, self.ap_psk.as_bytes())?;
        }
        if let Some(p) = &self.pmk_cache {
            let mut payload = [0u8; 4 + PMK_LEN];
            payload[..4].copy_from_slice(&p.key.to_le_bytes());
            payload[4..].copy_from_slice(&p.pmk);
            off = write_ext(buf, off, TAG_PMK_CACHE, &payload)?;
        }
        if self.display != DisplaySettings::default() {
            let flags = u8::from(self.display.rotate_180);
            off = write_ext(buf, off, TAG_DISPLAY, &[flags])?;
        }
        if let Some(n) = &self.net_channels {
            let mut payload = [0u8; 4 + MAX_NET_CHANNELS];
            payload[..4].copy_from_slice(&n.key.to_le_bytes());
            payload[4..4 + n.channels.len()].copy_from_slice(&n.channels);
            off = write_ext(buf, off, TAG_NET_CHANNELS, &payload[..4 + n.channels.len()])?;
        }
        if self.speed_multiplier != SpeedMultiplier::default() {
            let v = self.speed_multiplier.as_u8();
            off = write_ext(buf, off, TAG_SPEED_MULTIPLIER, &[v])?;
        }

        let crc = crc32(&buf[0..off]);
        off = write_u32(buf, off, crc)?;
        Some(off)
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < 12 {
            return None;
        }
        let mut off = 0;
        let magic = read_u32(buf, &mut off)?;
        if magic != MAGIC {
            return None;
        }
        let version = read_u16(buf, &mut off)?;
        // Records from newer firmware decode too: legacy tags keep their layout and
        // unknown extension tags are skipped by length (downgrade keeps settings).
        if version == 0 {
            return None;
        }
        let cred_count = read_u16(buf, &mut off)? as usize;
        let loco_count = read_u16(buf, &mut off)? as usize;

        let mut rec = PersistRecord::default();
        for _ in 0..cred_count {
            let tag = read_u8(buf, &mut off)?;
            if tag != TAG_CRED {
                return None;
            }
            let ssid_len = read_u8(buf, &mut off)? as usize;
            let pw_len = read_u8(buf, &mut off)? as usize;
            let ssid_bytes = read_slice(buf, &mut off, ssid_len)?;
            let pw_bytes = read_slice(buf, &mut off, pw_len)?;
            let mut cred = Credential {
                ssid: heapless::String::new(),
                password: heapless::String::new(),
            };
            let _ = cred.ssid.push_str(core::str::from_utf8(ssid_bytes).ok()?);
            let _ = cred.password.push_str(core::str::from_utf8(pw_bytes).ok()?);
            let _ = rec.credentials.push(cred);
        }
        for _ in 0..loco_count {
            let tag = read_u8(buf, &mut off)?;
            if tag != TAG_LOCO {
                return None;
            }
            let throttle = read_u8(buf, &mut off)?;
            let slot = read_u8(buf, &mut off)?;
            let addr_len = read_u8(buf, &mut off)? as usize;
            let addr_bytes = read_slice(buf, &mut off, addr_len)?;
            let mut loco = SavedLoco {
                throttle,
                slot,
                addr: heapless::String::new(),
            };
            let _ = loco.addr.push_str(core::str::from_utf8(addr_bytes).ok()?);
            let _ = rec.locos.push(loco);
        }

        if version < 2 {
            if off + 4 > buf.len() {
                return None;
            }
            let stored_crc = read_u32(buf, &mut off)?;
            if stored_crc != crc32(&buf[..off - 4]) {
                return None;
            }
            sort_static_roster_by_dcc_addr(&mut rec.static_roster);
            return Some(rec);
        }

        // v2+: tags then CRC, then optional 0xFF sector padding. Try CRC before
        // treating the next byte as a tag so a padded 4 KiB flash sector decodes.
        loop {
            if off + 4 <= buf.len() {
                let stored = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?);
                if stored == crc32(&buf[..off]) {
                    sort_static_roster_by_dcc_addr(&mut rec.static_roster);
                    return Some(rec);
                }
            } else {
                return None;
            }
            let tag = read_u8(buf, &mut off)?;
            match tag {
                TAG_NET => {
                    let dhcp = read_u8(buf, &mut off)? != 0;
                    let mut ip = [0u8; 4];
                    read_bytes_into(buf, &mut off, &mut ip)?;
                    let prefix_len = read_u8(buf, &mut off)?;
                    let has_gw = read_u8(buf, &mut off)? != 0;
                    let mut gw = [0u8; 4];
                    read_bytes_into(buf, &mut off, &mut gw)?;
                    let gateway = has_gw.then_some(gw);
                    let has_dns = read_u8(buf, &mut off)? != 0;
                    let mut dns = [0u8; 4];
                    read_bytes_into(buf, &mut off, &mut dns)?;
                    let dns = has_dns.then_some(dns);
                    rec.network = Some(StaticIpConfig {
                        dhcp,
                        ip,
                        prefix_len,
                        gateway,
                        dns,
                    });
                }
                TAG_DEV => {
                    let name_len = read_u8(buf, &mut off)? as usize;
                    let name_bytes = read_slice(buf, &mut off, name_len)?;
                    rec.device.name.clear();
                    let _ = rec
                        .device
                        .name
                        .push_str(core::str::from_utf8(name_bytes).ok()?);
                    let _former_id = read_u16(buf, &mut off)?;
                }
                TAG_HOST => {
                    let host_len = read_u8(buf, &mut off)? as usize;
                    let host_bytes = read_slice(buf, &mut off, host_len)?;
                    rec.wifi_hostname.clear();
                    let _ = rec
                        .wifi_hostname
                        .push_str(core::str::from_utf8(host_bytes).ok()?);
                }
                TAG_LANG => {
                    let lang = read_u8(buf, &mut off)?;
                    rec.language = Language::from_u8(lang)?;
                }
                TAG_LANG_CHOSEN => {
                    rec.language_chosen = read_u8(buf, &mut off)? != 0;
                }
                TAG_SERVER => {
                    let mut ip = [0u8; 4];
                    read_bytes_into(buf, &mut off, &mut ip)?;
                    let port = read_u16(buf, &mut off)?;
                    // Unknown protocol (newer firmware): drop the saved server only.
                    rec.last_server = Protocol::from_u8(read_u8(buf, &mut off)?)
                        .map(|protocol| SavedServer { ip, port, protocol });
                }
                TAG_PROG => {
                    rec.programming_mode = read_u8(buf, &mut off)? != 0;
                }
                TAG_BIGFRED => {
                    let login_len = read_u8(buf, &mut off)? as usize;
                    let pin_len = read_u8(buf, &mut off)? as usize;
                    let login_bytes = read_slice(buf, &mut off, login_len)?;
                    let pin_bytes = read_slice(buf, &mut off, pin_len)?;
                    rec.bigfred_login.clear();
                    let _ = rec
                        .bigfred_login
                        .push_str(core::str::from_utf8(login_bytes).ok()?);
                    rec.bigfred_pin.clear();
                    let _ = rec
                        .bigfred_pin
                        .push_str(core::str::from_utf8(pin_bytes).ok()?);
                    if version >= 5 {
                        let code_len = read_u8(buf, &mut off)? as usize;
                        if code_len > MAX_BIGFRED_PAIRING_CODE_LEN {
                            return None;
                        }
                        let code_bytes = read_slice(buf, &mut off, code_len)?;
                        if !code_bytes.iter().all(u8::is_ascii_digit) {
                            return None;
                        }
                        rec.bigfred_pairing_code.clear();
                        let _ = rec
                            .bigfred_pairing_code
                            .push_str(core::str::from_utf8(code_bytes).ok()?);
                    }
                }
                TAG_ROSTER => {
                    let mode = read_u8(buf, &mut off)?;
                    rec.roster_mode = RosterMode::from_u8(mode)?;
                    let count = read_u8(buf, &mut off)? as usize;
                    rec.static_roster.clear();
                    for _ in 0..count {
                        let addr_len = read_u8(buf, &mut off)? as usize;
                        let name_len = read_u8(buf, &mut off)? as usize;
                        let addr_bytes = read_slice(buf, &mut off, addr_len)?;
                        let name_bytes = read_slice(buf, &mut off, name_len)?;
                        let mut entry = StaticRosterEntry::default();
                        let _ = entry.addr.push_str(core::str::from_utf8(addr_bytes).ok()?);
                        let _ = entry.name.push_str(core::str::from_utf8(name_bytes).ok()?);
                        let _ = rec.static_roster.push(entry);
                    }
                }
                tag if tag >= TAG_EXT_FIRST => {
                    let len = read_u8(buf, &mut off)? as usize;
                    let payload = read_slice(buf, &mut off, len)?;
                    rec.apply_ext_tag(tag, payload);
                }
                _ => return None,
            }
        }
    }

    /// Apply one v6+ extension tag. Malformed payloads leave the field at its default
    /// so a damaged optional setting never discards the whole record.
    fn apply_ext_tag(&mut self, tag: u8, payload: &[u8]) {
        match tag {
            TAG_UUID => {
                if let Ok(bytes) = <[u8; 16]>::try_from(payload) {
                    self.device.uuid = HandsetUuid(bytes);
                }
            }
            TAG_AP_PSK => {
                if let Ok(psk) = core::str::from_utf8(payload)
                    && is_valid_ap_psk(psk)
                {
                    self.ap_psk.clear();
                    let _ = self.ap_psk.push_str(psk);
                }
            }
            TAG_PMK_CACHE => {
                if payload.len() == 4 + PMK_LEN {
                    let key = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let mut pmk = [0u8; PMK_LEN];
                    pmk.copy_from_slice(&payload[4..]);
                    self.pmk_cache = Some(PmkCacheEntry { key, pmk });
                }
            }
            TAG_DISPLAY => {
                if let Some(&flags) = payload.first() {
                    self.display.rotate_180 = flags & 1 != 0;
                }
            }
            TAG_NET_CHANNELS => {
                if let (Some(k), Some(ch)) = (payload.get(..4), payload.get(4..))
                    && let Ok(channels) = heapless::Vec::from_slice(ch)
                    && !channels.is_empty()
                    && !channels.contains(&0)
                {
                    let key = u32::from_le_bytes([k[0], k[1], k[2], k[3]]);
                    self.net_channels = Some(NetChannels { key, channels });
                }
            }
            TAG_SPEED_MULTIPLIER => {
                if let Some(m) = payload.first().and_then(|v| SpeedMultiplier::from_u8(*v)) {
                    self.speed_multiplier = m;
                }
            }
            _ => {}
        }
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc = crc32_step(crc, b);
    }
    !crc
}

const fn crc32_step(mut crc: u32, b: u8) -> u32 {
    crc ^= b as u32;
    let mut i = 0;
    while i < 8 {
        if crc & 1 != 0 {
            crc = (crc >> 1) ^ 0xEDB8_8320;
        } else {
            crc >>= 1;
        }
        i += 1;
    }
    crc
}

fn write_ext(buf: &mut [u8], off: usize, tag: u8, payload: &[u8]) -> Option<usize> {
    let len = u8::try_from(payload.len()).ok()?;
    let off = write_u8(buf, off, tag)?;
    let off = write_u8(buf, off, len)?;
    write_bytes(buf, off, payload)
}

fn write_u8(buf: &mut [u8], off: usize, v: u8) -> Option<usize> {
    buf.get_mut(off).map(|b| {
        *b = v;
        off + 1
    })
}

fn write_u16(buf: &mut [u8], off: usize, v: u16) -> Option<usize> {
    let bytes = v.to_le_bytes();
    write_bytes(buf, off, &bytes)
}

fn write_u32(buf: &mut [u8], off: usize, v: u32) -> Option<usize> {
    let bytes = v.to_le_bytes();
    write_bytes(buf, off, &bytes)
}

fn write_bytes(buf: &mut [u8], off: usize, data: &[u8]) -> Option<usize> {
    let end = off.checked_add(data.len())?;
    buf.get_mut(off..end)?.copy_from_slice(data);
    Some(end)
}

fn read_u8(buf: &[u8], off: &mut usize) -> Option<u8> {
    let v = *buf.get(*off)?;
    *off += 1;
    Some(v)
}

fn read_u16(buf: &[u8], off: &mut usize) -> Option<u16> {
    let bytes = read_slice(buf, off, 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(buf: &[u8], off: &mut usize) -> Option<u32> {
    let bytes = read_slice(buf, off, 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_slice<'a>(buf: &'a [u8], off: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = off.checked_add(len)?;
    let slice = buf.get(*off..end)?;
    *off = end;
    Some(slice)
}

fn read_bytes_into(buf: &[u8], off: &mut usize, out: &mut [u8; 4]) -> Option<()> {
    let slice = read_slice(buf, off, 4)?;
    out.copy_from_slice(slice);
    Some(())
}

/// Encode v1 record bytes for backward-compat decode tests.
#[cfg(test)]
fn encode_v1(rec: &PersistRecord) -> Option<heapless::Vec<u8, 512>> {
    let mut buf = [0u8; 512];
    let mut off = 0;
    off = write_u32(&mut buf, off, MAGIC)?;
    off = write_u16(&mut buf, off, 1)?;
    off = write_u16(&mut buf, off, rec.credentials.len() as u16)?;
    off = write_u16(&mut buf, off, rec.locos.len() as u16)?;
    for c in &rec.credentials {
        off = write_u8(&mut buf, off, TAG_CRED)?;
        let ssid_len = c.ssid.len() as u8;
        let pw_len = c.password.len() as u8;
        off = write_u8(&mut buf, off, ssid_len)?;
        off = write_u8(&mut buf, off, pw_len)?;
        off = write_bytes(&mut buf, off, c.ssid.as_bytes())?;
        off = write_bytes(&mut buf, off, c.password.as_bytes())?;
    }
    for l in &rec.locos {
        off = write_u8(&mut buf, off, TAG_LOCO)?;
        off = write_u8(&mut buf, off, l.throttle)?;
        off = write_u8(&mut buf, off, l.slot)?;
        let addr_len = l.addr.len() as u8;
        off = write_u8(&mut buf, off, addr_len)?;
        off = write_bytes(&mut buf, off, l.addr.as_bytes())?;
    }
    let crc = crc32(&buf[0..off]);
    off = write_u32(&mut buf, off, crc)?;
    let mut out = heapless::Vec::new();
    let _ = out.extend_from_slice(&buf[..off]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_empty() {
        let rec = PersistRecord::default();
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn roundtrip_full() {
        let mut rec = PersistRecord::default();
        rec.set_password("HomeNet", "secret123");
        rec.set_password("ClubWiFi", "pass");
        let mut loco = SavedLoco {
            throttle: b'0',
            slot: 0,
            addr: heapless::String::new(),
        };
        let _ = loco.addr.push_str("S42");
        let _ = rec.locos.push(loco);
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn roundtrip_network_static() {
        let mut rec = PersistRecord::default();
        rec.network = Some(StaticIpConfig {
            dhcp: false,
            ip: [192, 168, 1, 50],
            prefix_len: 24,
            gateway: Some([192, 168, 1, 1]),
            dns: None,
        });
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn roundtrip_network_dhcp() {
        let mut rec = PersistRecord::default();
        rec.network = Some(StaticIpConfig {
            dhcp: true,
            ..Default::default()
        });
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn decode_v1_compat() {
        let mut rec = PersistRecord::default();
        rec.set_password("net", "pw");
        let bytes = encode_v1(&rec).unwrap();
        let decoded = PersistRecord::decode(&bytes).unwrap();
        assert_eq!(decoded.credentials, rec.credentials);
        assert_eq!(decoded.locos, rec.locos);
        assert!(decoded.network.is_none());
        assert!(decoded.device.uuid.is_nil());
    }

    #[test]
    fn roundtrip_device() {
        let mut rec = PersistRecord::default();
        rec.device.name.clear();
        let _ = rec.device.name.push_str("MyPilot");
        rec.device.uuid = HandsetUuid::from_random([7; 16]);
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.device, rec.device);
    }

    #[test]
    fn decode_v2_without_device_tag() {
        let mut rec = PersistRecord::default();
        rec.network = Some(StaticIpConfig::default());
        let mut buf = [0u8; 512];
        let mut off = 0;
        off = write_u32(&mut buf, off, MAGIC).unwrap();
        off = write_u16(&mut buf, off, 2).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u8(&mut buf, off, TAG_NET).unwrap();
        off = write_u8(&mut buf, off, 1).unwrap();
        off = write_bytes(&mut buf, off, &[0, 0, 0, 0]).unwrap();
        off = write_u8(&mut buf, off, 24).unwrap();
        off = write_u8(&mut buf, off, 0).unwrap();
        off = write_bytes(&mut buf, off, &[0, 0, 0, 0]).unwrap();
        off = write_u8(&mut buf, off, 0).unwrap();
        off = write_bytes(&mut buf, off, &[0, 0, 0, 0]).unwrap();
        let crc = crc32(&buf[0..off]);
        off = write_u32(&mut buf, off, crc).unwrap();
        let decoded = PersistRecord::decode(&buf[..off]).unwrap();
        assert!(decoded.network.is_some());
        assert!(decoded.device.uuid.is_nil());
    }

    #[test]
    fn wifi_hostname_from_entropy_format() {
        let host = wifi_hostname_from_entropy(0x1234_5678);
        assert!(host.starts_with(WIFI_HOSTNAME_PREFIX));
        assert_eq!(
            host.len(),
            WIFI_HOSTNAME_PREFIX.len() + WIFI_HOSTNAME_SUFFIX_LEN
        );
        for c in host[WIFI_HOSTNAME_PREFIX.len()..].chars() {
            assert!(c.is_ascii_digit() || ('a'..='z').contains(&c));
        }
    }

    #[test]
    fn roundtrip_wifi_hostname() {
        let mut rec = PersistRecord::default();
        rec.wifi_hostname = wifi_hostname_from_entropy(99);
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.wifi_hostname, rec.wifi_hostname);
    }

    #[test]
    fn roundtrip_language() {
        let mut rec = PersistRecord::default();
        rec.language = Language::Pl;
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.language, Language::Pl);
    }

    #[test]
    fn decode_without_lang_defaults_en() {
        let mut buf = [0u8; 512];
        let mut off = 0;
        off = write_u32(&mut buf, off, MAGIC).unwrap();
        off = write_u16(&mut buf, off, 3).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u8(&mut buf, off, TAG_DEV).unwrap();
        off = write_u8(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 1234).unwrap();
        let crc = crc32(&buf[0..off]);
        off = write_u32(&mut buf, off, crc).unwrap();
        let decoded = PersistRecord::decode(&buf[..off]).unwrap();
        assert_eq!(decoded.language, Language::En);
        assert!(!decoded.language_chosen);
        assert!(decoded.last_server.is_none());
        assert!(
            decoded.device.uuid.is_nil(),
            "the former id is not an identity"
        );
        assert!(!decoded.programming_mode);
        assert!(decoded.bigfred_login.is_empty());
        assert!(decoded.bigfred_pin.is_empty());
        assert!(decoded.static_roster.is_empty());
        assert_eq!(decoded.roster_mode, RosterMode::Auto);
    }

    #[test]
    fn roundtrip_programming_mode() {
        let mut rec = PersistRecord::default();
        rec.programming_mode = true;
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert!(decoded.programming_mode);
    }

    #[test]
    fn decode_ignores_ff_sector_padding() {
        let mut rec = PersistRecord::default();
        rec.programming_mode = true;
        let _ = rec.wifi_hostname.push_str("longred_abcdef");
        rec.device.uuid = HandsetUuid::from_random([9; 16]);
        let mut buf = [0xFFu8; 4096];
        let n = rec.encode(&mut buf).unwrap();
        assert!(n % 4 != 0 || n < 4096);
        let decoded = PersistRecord::decode(&buf).expect("padded sector");
        assert!(decoded.programming_mode);
        assert_eq!(decoded.wifi_hostname.as_str(), "longred_abcdef");
        assert_eq!(decoded.device, rec.device);
    }

    #[test]
    fn roundtrip_bigfred_creds() {
        let mut rec = PersistRecord::default();
        let _ = rec.bigfred_login.push_str("operator");
        let _ = rec.bigfred_pin.push_str("1234");
        let _ = rec.bigfred_pairing_code.push_str("120945");
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.bigfred_login.as_str(), "operator");
        assert_eq!(decoded.bigfred_pin.as_str(), "1234");
        assert_eq!(decoded.bigfred_pairing_code.as_str(), "120945");
    }

    #[test]
    fn decode_v4_bigfred_defaults_pairing_code() {
        let mut buf = [0u8; 128];
        let mut off = 0;
        off = write_u32(&mut buf, off, MAGIC).unwrap();
        off = write_u16(&mut buf, off, 4).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u8(&mut buf, off, TAG_BIGFRED).unwrap();
        off = write_u8(&mut buf, off, 3).unwrap();
        off = write_u8(&mut buf, off, 4).unwrap();
        off = write_bytes(&mut buf, off, b"ops").unwrap();
        off = write_bytes(&mut buf, off, b"1234").unwrap();
        let crc = crc32(&buf[..off]);
        off = write_u32(&mut buf, off, crc).unwrap();
        let decoded = PersistRecord::decode(&buf[..off]).unwrap();
        assert_eq!(decoded.bigfred_login.as_str(), "ops");
        assert_eq!(decoded.bigfred_pin.as_str(), "1234");
        assert!(decoded.bigfred_pairing_code.is_empty());
    }

    #[test]
    fn roundtrip_static_roster() {
        let mut rec = PersistRecord::default();
        rec.roster_mode = RosterMode::Static;
        let mut e = StaticRosterEntry::default();
        let _ = e.addr.push_str("L1234");
        let _ = e.name.push_str("Pacific");
        let _ = rec.static_roster.push(e);
        let mut e2 = StaticRosterEntry::default();
        let _ = e2.addr.push_str("S99");
        let _ = rec.static_roster.push(e2);
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.roster_mode, RosterMode::Static);
        assert_eq!(decoded.static_roster.len(), 2);
        assert_eq!(decoded.static_roster[0].addr.as_str(), "S99");
        assert!(decoded.static_roster[0].name.is_empty());
        assert_eq!(decoded.static_roster[1].addr.as_str(), "L1234");
        assert_eq!(decoded.static_roster[1].name.as_str(), "Pacific");
    }

    #[test]
    fn roundtrip_roster_mode_address_only() {
        let mut rec = PersistRecord::default();
        rec.roster_mode = RosterMode::AddressOnly;
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.roster_mode, RosterMode::AddressOnly);
        assert_eq!(
            decoded.roster_mode.as_source(),
            crate::caps::LocoSource::AddressOnly
        );
        assert_eq!(RosterMode::from_u8(2), Some(RosterMode::AddressOnly));
        assert_eq!(RosterMode::from_u8(3), None);
        assert_eq!(RosterMode::Auto.next(), RosterMode::Static);
        assert_eq!(RosterMode::Static.next(), RosterMode::AddressOnly);
        assert_eq!(RosterMode::AddressOnly.next(), RosterMode::Auto);
    }

    #[test]
    fn decode_v3_missing_v4_tags_defaults() {
        let mut buf = [0u8; 512];
        let mut off = 0;
        off = write_u32(&mut buf, off, MAGIC).unwrap();
        off = write_u16(&mut buf, off, 3).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u8(&mut buf, off, TAG_LANG).unwrap();
        off = write_u8(&mut buf, off, Language::De.as_u8()).unwrap();
        let crc = crc32(&buf[0..off]);
        off = write_u32(&mut buf, off, crc).unwrap();
        let decoded = PersistRecord::decode(&buf[..off]).unwrap();
        assert_eq!(decoded.language, Language::De);
        assert!(!decoded.language_chosen);
        assert!(decoded.last_server.is_none());
        assert!(!decoded.programming_mode);
        assert!(decoded.bigfred_login.is_empty());
        assert_eq!(decoded.roster_mode, RosterMode::Auto);
        assert!(decoded.static_roster.is_empty());
    }

    #[test]
    fn uuid_is_a_canonical_random_one() {
        let uuid = HandsetUuid::from_random([0xff; 16]);
        assert_eq!(
            uuid.to_text().as_str(),
            "ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        assert!(!uuid.is_nil());
        // All-zero random bytes still make a valid UUID, not the nil one.
        let zero = HandsetUuid::from_random([0; 16]);
        assert_eq!(
            zero.to_text().as_str(),
            "00000000-0000-4000-8000-000000000000"
        );
        assert!(!zero.is_nil());
    }

    #[test]
    fn loconet_id_stays_in_the_throttle_range() {
        for b in [0, 0x55, 0xff] {
            let id = HandsetUuid::from_random([b; 16]).loconet_id();
            assert!((1000..=9999).contains(&id), "{id}");
        }
    }

    #[test]
    fn a_damaged_uuid_tag_keeps_the_record() {
        let mut rec = PersistRecord::default();
        rec.set_password("Home", "secret");
        rec.apply_ext_tag(TAG_UUID, &[1, 2, 3]);
        assert!(rec.device.uuid.is_nil());
        assert_eq!(rec.find_password("Home"), Some("secret"));
    }

    #[test]
    fn set_password_replace() {
        let mut rec = PersistRecord::default();
        rec.set_password("net", "old");
        rec.set_password("net", "new");
        assert_eq!(rec.credentials.len(), 1);
        assert_eq!(rec.find_password("net"), Some("new"));
    }

    #[test]
    fn set_password_moves_updated_to_end() {
        let mut rec = PersistRecord::default();
        rec.set_password("a", "1");
        rec.set_password("b", "2");
        rec.set_password("a", "3");
        assert_eq!(rec.last_credential().unwrap().ssid.as_str(), "a");
        assert_eq!(rec.find_password("a"), Some("3"));
    }

    #[test]
    fn roundtrip_language_chosen() {
        let mut rec = PersistRecord::default();
        rec.language = Language::Pl;
        rec.language_chosen = true;
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert!(decoded.language_chosen);
        assert_eq!(decoded.language, Language::Pl);
    }

    #[test]
    fn decode_without_lang_chosen_defaults_false() {
        let mut buf = [0u8; 512];
        let mut off = 0;
        off = write_u32(&mut buf, off, MAGIC).unwrap();
        off = write_u16(&mut buf, off, 4).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u16(&mut buf, off, 0).unwrap();
        off = write_u8(&mut buf, off, TAG_LANG).unwrap();
        off = write_u8(&mut buf, off, Language::En.as_u8()).unwrap();
        let crc = crc32(&buf[0..off]);
        off = write_u32(&mut buf, off, crc).unwrap();
        let decoded = PersistRecord::decode(&buf[..off]).unwrap();
        assert!(!decoded.language_chosen);
        assert_eq!(decoded.language, Language::En);
    }

    #[test]
    fn roundtrip_last_server() {
        let mut rec = PersistRecord::default();
        rec.last_server = Some(SavedServer {
            ip: [192, 168, 0, 111],
            port: 2560,
            protocol: Protocol::WiThrottle,
        });
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded.last_server, rec.last_server);
    }

    #[test]
    fn set_password_eviction() {
        let mut rec = PersistRecord::default();
        for i in 0..MAX_CREDENTIALS {
            let mut ssid = heapless::String::<8>::new();
            let _ = write_ssid(&mut ssid, i);
            rec.set_password(ssid.as_str(), "pw");
        }
        rec.set_password("overflow", "x");
        assert_eq!(rec.credentials.len(), MAX_CREDENTIALS);
        assert!(rec.find_password("0").is_none());
        assert_eq!(rec.find_password("overflow"), Some("x"));
    }

    fn write_ssid(s: &mut heapless::String<8>, i: usize) -> Result<(), ()> {
        let d = (b'0' + i as u8) as char;
        s.clear();
        s.push(d).map_err(|_| ())
    }

    #[test]
    fn decode_invalid() {
        assert!(PersistRecord::decode(&[]).is_none());
        assert!(PersistRecord::decode(&[0u8; 4]).is_none());
        let mut buf = [0u8; 32];
        buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        assert!(PersistRecord::decode(&buf).is_none());
    }

    /// Encode `rec`, then rewrite the version field and re-append the CRC.
    /// `extra` is inserted just before the CRC (raw tag bytes).
    fn encode_patched(rec: &PersistRecord, version: u16, extra: &[u8]) -> heapless::Vec<u8, 1024> {
        let mut buf = [0u8; 1024];
        let n = rec.encode(&mut buf).unwrap();
        let body = n - 4; // strip CRC
        let mut out: heapless::Vec<u8, 1024> = heapless::Vec::new();
        out.extend_from_slice(&buf[..body]).unwrap();
        out[4..6].copy_from_slice(&version.to_le_bytes());
        out.extend_from_slice(extra).unwrap();
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes()).unwrap();
        out
    }

    #[test]
    fn roundtrip_v6_extension_fields() {
        let mut rec = PersistRecord::default();
        let _ = rec.ap_psk.push_str("k3x9q0ab");
        rec.pmk_cache = Some(PmkCacheEntry {
            key: pmk_cache_key("HomeNet", "secret123"),
            pmk: [0xA5; PMK_LEN],
        });
        rec.display.rotate_180 = true;
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        let decoded = PersistRecord::decode(&buf[..n]).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn speed_multiplier_roundtrip_and_bad_value() {
        for m in SpeedMultiplier::ALL {
            let rec = PersistRecord {
                speed_multiplier: m,
                ..PersistRecord::default()
            };
            let mut buf = [0u8; 512];
            let n = rec.encode(&mut buf).unwrap();
            let back = PersistRecord::decode(&buf[..n]).unwrap();
            assert_eq!(back.speed_multiplier, m);
        }
        let buf = encode_patched(
            &PersistRecord::default(),
            VERSION,
            &[TAG_SPEED_MULTIPLIER, 1, 9],
        );
        let back = PersistRecord::decode(&buf).unwrap();
        assert_eq!(back.speed_multiplier, SpeedMultiplier::X1);
    }

    #[test]
    fn decode_v5_record_defaults_v6_fields() {
        let mut rec = PersistRecord::default();
        rec.set_password("HomeNet", "secret123");
        let bytes = encode_patched(&rec, 5, &[]);
        let decoded = PersistRecord::decode(&bytes).unwrap();
        assert_eq!(decoded.credentials, rec.credentials);
        assert!(decoded.ap_psk.is_empty());
        assert!(decoded.pmk_cache.is_none());
        assert_eq!(decoded.display, DisplaySettings::default());
    }

    #[test]
    fn decode_skips_unknown_extension_tag_from_newer_firmware() {
        let mut rec = PersistRecord::default();
        let _ = rec.ap_psk.push_str("abcd1234");
        // Tag 200 from a future version: TLV with a 3-byte payload.
        let bytes = encode_patched(&rec, VERSION + 1, &[200, 3, 1, 2, 3]);
        let decoded = PersistRecord::decode(&bytes).unwrap();
        assert_eq!(decoded.ap_psk.as_str(), "abcd1234");
    }

    #[test]
    fn decode_malformed_extension_payload_keeps_default() {
        let rec = PersistRecord::default();
        // TAG_AP_PSK with an invalid passphrase, TAG_PMK_CACHE with a short payload.
        let bytes = encode_patched(
            &rec,
            VERSION,
            &[TAG_AP_PSK, 3, b'A', b'!', b'x', TAG_PMK_CACHE, 2, 0, 0],
        );
        let decoded = PersistRecord::decode(&bytes).unwrap();
        assert!(decoded.ap_psk.is_empty());
        assert!(decoded.pmk_cache.is_none());
    }

    /// S1: the channel list of the network round-trips next to the PMK
    /// cache; a record written before it (no tag) still loads without one,
    /// and a damaged payload leaves the rest of the record intact.
    #[test]
    fn net_channels_roundtrip_and_old_records() {
        let mut rec = PersistRecord::default();
        rec.set_password("Hall", "secret123");
        rec.pmk_cache = Some(PmkCacheEntry {
            key: pmk_cache_key("Hall", "secret123"),
            pmk: [0x5A; PMK_LEN],
        });
        let mut old = [0u8; 512];
        let n_old = rec.encode(&mut old).unwrap();
        let decoded = PersistRecord::decode(&old[..n_old]).unwrap();
        assert_eq!(decoded.net_channels, None, "record from before the tag");
        assert_eq!(decoded.pmk_cache, rec.pmk_cache);

        rec.net_channels = Some(NetChannels {
            key: net_channels_key("Hall"),
            channels: heapless::Vec::from_slice(&[1, 6, 11, 36, 100]).unwrap(),
        });
        let mut buf = [0u8; 512];
        let n = rec.encode(&mut buf).unwrap();
        assert_eq!(n, n_old + 2 + 4 + 5, "one TLV more");
        assert_eq!(PersistRecord::decode(&buf[..n]).unwrap(), rec);
        assert_ne!(net_channels_key("Hall"), net_channels_key("Hall2"));

        // Nine channels (one too many), a zero channel, a short key: ignored.
        for bad in [
            &[TAG_NET_CHANNELS, 13, 1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8, 9][..],
            &[TAG_NET_CHANNELS, 6, 1, 2, 3, 4, 6, 0],
            &[TAG_NET_CHANNELS, 3, 1, 2, 3],
        ] {
            let mut r = PersistRecord::default();
            r.set_password("Hall", "secret123");
            let bytes = encode_patched(&r, VERSION, bad);
            let d = PersistRecord::decode(&bytes).unwrap();
            assert_eq!(d.net_channels, None);
            assert_eq!(d.find_password("Hall"), Some("secret123"));
        }
    }

    #[test]
    fn decode_unknown_server_protocol_drops_only_last_server() {
        let mut rec = PersistRecord::default();
        rec.set_password("HomeNet", "secret123");
        let server = [TAG_SERVER, 10, 0, 0, 1, 0x30, 0x2F, 0xEE];
        let bytes = encode_patched(&rec, VERSION, &server);
        let decoded = PersistRecord::decode(&bytes).unwrap();
        assert!(decoded.last_server.is_none());
        assert_eq!(decoded.find_password("HomeNet"), Some("secret123"));
    }

    #[test]
    fn ap_psk_from_entropy_is_valid_and_rejects_biased_bytes() {
        let psk = ap_psk_from_entropy(&[0, 35, 36, 251, 252, 255, 10, 71, 1, 2]).unwrap();
        // 252 and 255 are discarded; 36 → 'a', 251 % 36 = 35 → '9', 71 % 36 = 35 → '9'.
        assert_eq!(psk.as_str(), "a9a9k9bc");
        assert!(is_valid_ap_psk(psk.as_str()));
        assert!(ap_psk_from_entropy(&[255; 32]).is_none());
        assert!(ap_psk_from_entropy(&[1, 2, 3]).is_none());
    }

    #[test]
    fn pmk_cache_key_depends_on_ssid_and_passphrase() {
        let a = pmk_cache_key("net", "password1");
        assert_ne!(a, pmk_cache_key("net", "password2"));
        assert_ne!(a, pmk_cache_key("net2", "password1"));
        // Separator: ("ab","c") must differ from ("a","bc").
        assert_ne!(pmk_cache_key("ab", "c"), pmk_cache_key("a", "bc"));
    }
}
