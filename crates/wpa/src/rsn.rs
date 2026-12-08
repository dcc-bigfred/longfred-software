//! RSN element and key data encapsulations (§9.4.2.24, §12.7.2).

/// RSN element for WPA2-PSK with CCMP (group and pairwise), no PMF:
/// version 1, group 00-0F-AC:4, pairwise {00-0F-AC:4}, AKM {00-0F-AC:2},
/// capabilities 0.
pub const RSNE_WPA2_PSK_CCMP: [u8; 22] = [
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00,
    0x00, 0x0F, 0xAC, 0x02, 0x00, 0x00,
];

/// GTK KDE: type 0xDD, OUI 00-0F-AC, data type 1.
const KDE_GTK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x01];
/// IGTK KDE: data type 9 (§12.7.2, PMF).
const KDE_IGTK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x09];
/// CCMP-128 key length (the only group cipher joined).
const CCMP_KEY_LEN: usize = 16;
/// Suites kept per list of [`RsnInfo`]; past it unknown suites give way
/// to known ones.
pub const MAX_SUITES: usize = 8;

/// Suite selectors (OUI 00-0F-AC).
pub mod suite {
    /// CCMP-128.
    pub const CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];
    /// BIP-CMAC-128 (group management).
    pub const BIP_CMAC_128: [u8; 4] = [0x00, 0x0F, 0xAC, 0x06];
    /// AKM PSK.
    pub const AKM_PSK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x02];
    /// AKM FT-PSK.
    pub const AKM_FT_PSK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];
    /// AKM PSK-SHA256.
    pub const AKM_PSK_SHA256: [u8; 4] = [0x00, 0x0F, 0xAC, 0x06];
    /// AKM SAE (WPA3).
    pub const AKM_SAE: [u8; 4] = [0x00, 0x0F, 0xAC, 0x08];
    /// AKM FT-SAE (WPA3 with 802.11r).
    pub const AKM_FT_SAE: [u8; 4] = [0x00, 0x0F, 0xAC, 0x09];
}

/// RSN capabilities: management frame protection required.
pub const CAP_MFPR: u16 = 1 << 6;
/// RSN capabilities: management frame protection capable.
pub const CAP_MFPC: u16 = 1 << 7;

/// Key management of an association.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Akm {
    /// 00-0F-AC:2 — PRF-SHA1, HMAC-SHA1 MIC (descriptor version 2).
    Psk,
    /// 00-0F-AC:6 — KDF-SHA256, AES-CMAC MIC (descriptor version 3).
    PskSha256,
    /// 00-0F-AC:4 — FT-PSK (802.11r): FT key hierarchy, AES-CMAC MIC
    /// (descriptor version 3).
    FtPsk,
    /// 00-0F-AC:8 — SAE (WPA3): PMK from the SAE exchange, KDF-SHA256,
    /// AES-CMAC MIC (AKM-defined descriptor version 0).
    Sae,
    /// 00-0F-AC:9 — FT-SAE: FT key hierarchy over the SAE PMK
    /// (descriptor version 0).
    FtSae,
}

impl Akm {
    /// AKM suite selector.
    #[must_use]
    pub const fn suite(self) -> [u8; 4] {
        match self {
            Self::Psk => suite::AKM_PSK,
            Self::PskSha256 => suite::AKM_PSK_SHA256,
            Self::FtPsk => suite::AKM_FT_PSK,
            Self::Sae => suite::AKM_SAE,
            Self::FtSae => suite::AKM_FT_SAE,
        }
    }

    /// Key descriptor version in key information.
    #[must_use]
    pub const fn descriptor_version(self) -> u16 {
        match self {
            Self::Psk => 2,
            Self::PskSha256 | Self::FtPsk => 3,
            Self::Sae | Self::FtSae => 0,
        }
    }

    /// PTK from KDF-SHA256 (else PRF-SHA1).
    #[must_use]
    pub const fn sha256(self) -> bool {
        !matches!(self, Self::Psk)
    }

    /// FT (802.11r) key hierarchy.
    #[must_use]
    pub const fn ft(self) -> bool {
        matches!(self, Self::FtPsk | Self::FtSae)
    }

    /// SAE authentication before association (WPA3).
    #[must_use]
    pub const fn sae(self) -> bool {
        matches!(self, Self::Sae | Self::FtSae)
    }

    /// AKM of a suite selector we do.
    #[must_use]
    pub fn from_suite(s: [u8; 4]) -> Option<Self> {
        [
            Self::Psk,
            Self::PskSha256,
            Self::FtPsk,
            Self::Sae,
            Self::FtSae,
        ]
        .into_iter()
        .find(|a| a.suite() == s)
    }
}

/// Parsed RSN element.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RsnInfo {
    /// Group data cipher.
    pub group: [u8; 4],
    /// Pairwise ciphers.
    pub pairwise: heapless::Vec<[u8; 4], MAX_SUITES>,
    /// AKM suites.
    pub akms: heapless::Vec<[u8; 4], MAX_SUITES>,
    /// RSN capabilities.
    pub caps: u16,
    /// PMKIDs (FT: PMK-R0Name / PMK-R1Name), at most one kept.
    pub pmkids: heapless::Vec<[u8; 16], 1>,
}

impl RsnInfo {
    /// Parse an RSN element (with its `0x30 len` header). Missing optional
    /// fields take the defaults of §9.4.2.24 (CCMP, PSK... none: AKM list
    /// empty).
    #[must_use]
    #[allow(
        clippy::many_single_char_names,
        reason = "body / position / result as in the element layout"
    )]
    pub fn parse(elem: &[u8]) -> Option<Self> {
        if elem.first() != Some(&0x30) {
            return None;
        }
        let len = usize::from(*elem.get(1)?);
        let b = elem.get(2..2 + len)?;
        if b.get(..2)? != [1, 0] {
            return None;
        }
        let mut r = Self {
            group: suite::CCMP,
            ..Self::default()
        };
        let mut p = 2;
        let suite_at = |p: usize| -> Option<[u8; 4]> { b.get(p..p + 4)?.try_into().ok() };
        if let Some(g) = suite_at(p) {
            r.group = g;
            p += 4;
        } else {
            return Some(r);
        }
        let known_cipher = |s: [u8; 4]| s == suite::CCMP;
        let known_akm = |s: [u8; 4]| Akm::from_suite(s).is_some();
        if !read_list(b, &mut p, &mut r.pairwise, known_cipher)?
            || !read_list(b, &mut p, &mut r.akms, known_akm)?
        {
            return Some(r);
        }
        if let Some(c) = b.get(p..p + 2) {
            r.caps = u16::from_le_bytes([c[0], c[1]]);
            p += 2;
        }
        if let Some(c) = b.get(p..p + 2) {
            let n = usize::from(u16::from_le_bytes([c[0], c[1]]));
            p += 2;
            for i in 0..n {
                if let Some(id) = b.get(p + 16 * i..p + 16 * (i + 1)) {
                    let mut a = [0u8; 16];
                    a.copy_from_slice(id);
                    let _ = r.pmkids.push(a);
                }
            }
        }
        Some(r)
    }

    /// AKM offered.
    #[must_use]
    pub fn has_akm(&self, akm: [u8; 4]) -> bool {
        self.akms.contains(&akm)
    }

    /// PMF capable.
    #[must_use]
    pub const fn mfpc(&self) -> bool {
        self.caps & CAP_MFPC != 0
    }

    /// PMF required.
    #[must_use]
    pub const fn mfpr(&self) -> bool {
        self.caps & CAP_MFPR != 0
    }
}

/// Suite count + list at `*p`; `Some(false)` when the field is absent.
/// A list longer than [`MAX_SUITES`] keeps the suites `known` accepts: a
/// known one replaces an unknown one already kept (never the reverse).
fn read_list(
    b: &[u8],
    p: &mut usize,
    list: &mut heapless::Vec<[u8; 4], MAX_SUITES>,
    known: impl Fn([u8; 4]) -> bool,
) -> Option<bool> {
    let Some(n) = b.get(*p..*p + 2) else {
        return Some(false);
    };
    let n = usize::from(u16::from_le_bytes([n[0], n[1]]));
    *p += 2;
    for _ in 0..n {
        let s: [u8; 4] = b.get(*p..*p + 4)?.try_into().ok()?;
        if list.push(s).is_err()
            && known(s)
            && let Some(slot) = list.iter_mut().find(|x| !known(**x))
        {
            *slot = s;
        }
        *p += 4;
    }
    Some(true)
}

/// RSN element: CCMP group and pairwise, one AKM, capabilities `caps`
/// (group management cipher left at its default, BIP-CMAC-128, as
/// `wpa_supplicant` does).
#[must_use]
pub fn build_rsne(akm: Akm, caps: u16) -> heapless::Vec<u8, 64> {
    let mut v = heapless::Vec::new();
    let _ = v.extend_from_slice(&[0x30, 20, 1, 0]);
    let _ = v.extend_from_slice(&suite::CCMP);
    let _ = v.extend_from_slice(&[1, 0]);
    let _ = v.extend_from_slice(&suite::CCMP);
    let _ = v.extend_from_slice(&[1, 0]);
    let _ = v.extend_from_slice(&akm.suite());
    let _ = v.extend_from_slice(&caps.to_le_bytes());
    v
}

/// Our AKM and capabilities for an AP's RSN element: PSK-SHA256 when offered,
/// else PSK; PMF capable when the AP is (required when it requires it).
/// `None` when the AP offers neither PSK AKM or no CCMP.
#[must_use]
pub fn select(ap: &RsnInfo) -> Option<(Akm, u16)> {
    if !ap.pairwise.contains(&suite::CCMP) || ap.group != suite::CCMP {
        return None;
    }
    let akm = if ap.has_akm(suite::AKM_PSK_SHA256) {
        Akm::PskSha256
    } else if ap.has_akm(suite::AKM_PSK) {
        // Also with PMF required (allowed with plain PSK, §12.6.3).
        Akm::Psk
    } else {
        return None;
    };
    let caps = match (ap.mfpc(), ap.mfpr()) {
        (_, true) => CAP_MFPC | CAP_MFPR,
        (true, false) => CAP_MFPC,
        _ => 0,
    };
    Some((akm, caps))
}

/// As [`select`], preferring FT-PSK when the AP offers it (802.11r,
/// `SoftMAC` stations whose host does the FT protocol).
#[must_use]
pub fn select_ft(ap: &RsnInfo) -> Option<(Akm, u16)> {
    let (akm, caps) = select(ap).or_else(|| {
        // An FT-only AP: same cipher and PMF rules.
        let mut a = ap.clone();
        a.akms.clear();
        let _ = a.akms.push(suite::AKM_PSK);
        select(&a)
    })?;
    if ap.has_akm(suite::AKM_FT_PSK) {
        Some((Akm::FtPsk, caps))
    } else if ap.has_akm(akm.suite()) {
        Some((akm, caps))
    } else {
        None
    }
}

/// WPA3 (SAE, FT-SAE when `ft` and offered) for an AP that offers SAE
/// with CCMP and PMF; PMF required on our side (§12.4). `None` = use PSK
/// (WPA2 / transition networks without SAE support here).
#[must_use]
pub fn select_sae(ap: &RsnInfo, ft: bool) -> Option<(Akm, u16)> {
    if !ap.pairwise.contains(&suite::CCMP) || ap.group != suite::CCMP || !ap.mfpc() {
        return None;
    }
    let akm = if ft && ap.has_akm(suite::AKM_FT_SAE) {
        Akm::FtSae
    } else if ap.has_akm(suite::AKM_SAE) {
        Akm::Sae
    } else if ap.has_akm(suite::AKM_FT_SAE) {
        // FT-SAE only: the initial association is an FT one anyway.
        Akm::FtSae
    } else {
        return None;
    };
    Some((akm, CAP_MFPC | CAP_MFPR))
}

/// `rsne` with a PMKID list of one (FT: PMK-R0Name / PMK-R1Name); the
/// capabilities field is added (0) when missing.
#[must_use]
pub fn with_pmkid(rsne: &[u8], pmkid: &[u8; 16]) -> heapless::Vec<u8, 64> {
    let mut v = heapless::Vec::new();
    let Some(info) = RsnInfo::parse(rsne) else {
        return v;
    };
    let _ = v.extend_from_slice(&[0x30, 0, 1, 0]);
    let _ = v.extend_from_slice(&info.group);
    for list in [&info.pairwise, &info.akms] {
        let n = u16::try_from(list.len()).unwrap_or(0);
        let _ = v.extend_from_slice(&n.to_le_bytes());
        for s in list {
            let _ = v.extend_from_slice(s);
        }
    }
    let _ = v.extend_from_slice(&info.caps.to_le_bytes());
    let _ = v.extend_from_slice(&[1, 0]);
    let _ = v.extend_from_slice(pmkid);
    v[1] = u8::try_from(v.len() - 2).unwrap_or(0);
    v
}

/// Integrity group key (PMF, BIP-CMAC-128).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Igtk {
    /// Key ID (4 or 5).
    pub key_id: u16,
    /// Initial packet number (6 bytes, LE).
    pub ipn: [u8; 6],
    /// Key bytes.
    pub key: [u8; 16],
}

/// IGTK KDE in decrypted key data.
#[must_use]
pub fn find_igtk(key_data: &[u8]) -> Option<Igtk> {
    let mut i = 0;
    while i + 2 <= key_data.len() {
        let id = key_data[i];
        let len = usize::from(key_data[i + 1]);
        if id == 0xDD && len == 0 {
            break;
        }
        let body = key_data.get(i + 2..i + 2 + len)?;
        if id == 0xDD && len == 4 + 2 + 6 + 16 && body[..4] == KDE_IGTK {
            return Some(Igtk {
                key_id: u16::from_le_bytes([body[4], body[5]]),
                ipn: body[6..12].try_into().ok()?,
                key: body[12..28].try_into().ok()?,
            });
        }
        i += 2 + len;
    }
    None
}

/// Append an IGTK KDE.
pub fn push_igtk_kde<const N: usize>(out: &mut heapless::Vec<u8, N>, igtk: &Igtk) -> Option<()> {
    out.extend_from_slice(&[0xDD, 28]).ok()?;
    out.extend_from_slice(&KDE_IGTK).ok()?;
    out.extend_from_slice(&igtk.key_id.to_le_bytes()).ok()?;
    out.extend_from_slice(&igtk.ipn).ok()?;
    out.extend_from_slice(&igtk.key).ok()
}

/// Group key received in message 3 / group message 1.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Gtk {
    /// Key index (1..=3).
    pub index: u8,
    /// Key bytes (16 for CCMP).
    pub key: heapless::Vec<u8, 32>,
    /// Receive sequence counter: last packet number the AP sent with this
    /// key (Key RSC of the EAPOL-Key frame, RSC of the FT GTK subelement);
    /// frames up to it are replays.
    pub rsc: u64,
}

/// Walk decrypted key data and return the GTK KDE, if any. Only a CCMP-128
/// key (16 bytes) is taken: the group cipher joined is CCMP. The RSC comes
/// from the frame, not the KDE (set by the caller).
#[must_use]
pub fn find_gtk(key_data: &[u8]) -> Option<Gtk> {
    let mut i = 0;
    while i + 2 <= key_data.len() {
        let id = key_data[i];
        let len = usize::from(key_data[i + 1]);
        // 0xDD with length 0 is padding: rest is padding.
        if id == 0xDD && len == 0 {
            break;
        }
        let body = key_data.get(i + 2..i + 2 + len)?;
        if id == 0xDD && len >= 6 && body[..4] == KDE_GTK {
            if len != 6 + CCMP_KEY_LEN {
                return None;
            }
            let index = body[4] & 0x03;
            let mut key = heapless::Vec::new();
            key.extend_from_slice(&body[6..]).ok()?;
            return Some(Gtk { index, key, rsc: 0 });
        }
        i += 2 + len;
    }
    None
}

/// Element `id` (with its header) in key data, before the padding.
#[must_use]
pub fn find_elem(key_data: &[u8], id: u8) -> Option<&[u8]> {
    let mut i = 0;
    while i + 2 <= key_data.len() {
        let len = usize::from(key_data[i + 1]);
        if key_data[i] == 0xDD && len == 0 {
            break;
        }
        let elem = key_data.get(i..i + 2 + len)?;
        if elem[0] == id {
            return Some(elem);
        }
        i += 2 + len;
    }
    None
}

/// First RSN element (0x30) in decrypted key data.
#[must_use]
pub fn find_rsne(key_data: &[u8]) -> Option<&[u8]> {
    find_elem(key_data, 0x30)
}

/// Append a GTK KDE.
pub fn push_gtk_kde<const N: usize>(out: &mut heapless::Vec<u8, N>, gtk: &Gtk) -> Option<()> {
    let len = u8::try_from(6 + gtk.key.len()).ok()?;
    out.extend_from_slice(&[0xDD, len]).ok()?;
    out.extend_from_slice(&KDE_GTK).ok()?;
    out.extend_from_slice(&[gtk.index & 0x03, 0]).ok()?;
    out.extend_from_slice(&gtk.key).ok()
}

/// Pad key data for AES key wrap: at least 16 bytes, multiple of 8, padding
/// `0xDD 0x00 ...` (§12.7.2).
pub fn pad_key_data<const N: usize>(out: &mut heapless::Vec<u8, N>) -> Option<()> {
    if out.len() < 16 || !out.len().is_multiple_of(8) {
        out.push(0xDD).ok()?;
        while out.len() < 16 || !out.len().is_multiple_of(8) {
            out.push(0x00).ok()?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsne_parse_build_select() {
        let r = RsnInfo::parse(&RSNE_WPA2_PSK_CCMP).unwrap_or_default();
        assert_eq!(r.akms.as_slice(), &[suite::AKM_PSK]);
        assert_eq!(select(&r), Some((Akm::Psk, 0)));
        assert_eq!(build_rsne(Akm::Psk, 0).as_slice(), &RSNE_WPA2_PSK_CCMP);
        // WPA3 transition AP: SAE + PSK + PSK-SHA256, PMF capable.
        let mut t = RsnInfo::parse(&build_rsne(Akm::PskSha256, CAP_MFPC)).unwrap_or_default();
        let _ = t.akms.push(suite::AKM_SAE);
        assert_eq!(select(&t), Some((Akm::PskSha256, CAP_MFPC)));
        // SAE-only: not ours.
        t.akms.clear();
        let _ = t.akms.push(suite::AKM_SAE);
        assert_eq!(select(&t), None);
        // Short element: defaults.
        let short = RsnInfo::parse(&[0x30, 2, 1, 0]).unwrap_or_default();
        assert_eq!(short.group, suite::CCMP);
    }

    /// An AP offering more AKMs than the list holds (W3): the known ones
    /// survive, whatever their position.
    #[test]
    fn long_akm_lists_keep_the_known_suites() {
        let unknown = |n: u8| [0x00, 0x0F, 0xAC, 0x40 + n];
        let mut akms: Vec<[u8; 4]> = (0..6).map(unknown).collect();
        akms.extend([
            suite::AKM_PSK,
            suite::AKM_FT_PSK,
            suite::AKM_PSK_SHA256,
            suite::AKM_SAE,
            suite::AKM_FT_SAE,
        ]);
        let mut body = vec![1, 0];
        body.extend(suite::CCMP);
        body.extend([1, 0]);
        body.extend(suite::CCMP);
        body.extend(u16::try_from(akms.len()).unwrap_or(0).to_le_bytes());
        for a in &akms {
            body.extend(a);
        }
        body.extend(CAP_MFPC.to_le_bytes());
        let mut e = vec![0x30, u8::try_from(body.len()).unwrap_or(0)];
        e.extend(body);
        let r = RsnInfo::parse(&e).unwrap_or_default();
        assert_eq!(r.akms.len(), MAX_SUITES);
        for a in [
            suite::AKM_PSK,
            suite::AKM_FT_PSK,
            suite::AKM_PSK_SHA256,
            suite::AKM_SAE,
            suite::AKM_FT_SAE,
        ] {
            assert!(r.has_akm(a), "{a:02x?} kept");
        }
        assert_eq!(r.caps, CAP_MFPC, "fields after the list still parsed");
        // The five of the review (no unknown ones): FT-SAE is the fifth.
        let five = [
            suite::AKM_PSK,
            suite::AKM_FT_PSK,
            suite::AKM_PSK_SHA256,
            suite::AKM_SAE,
            suite::AKM_FT_SAE,
        ];
        let mut body = vec![1, 0];
        body.extend(suite::CCMP);
        body.extend([1, 0]);
        body.extend(suite::CCMP);
        body.extend(5u16.to_le_bytes());
        for a in five {
            body.extend(a);
        }
        body.extend(CAP_MFPC.to_le_bytes());
        let mut e = vec![0x30, u8::try_from(body.len()).unwrap_or(0)];
        e.extend(body);
        let r = RsnInfo::parse(&e).unwrap_or_default();
        assert_eq!(r.akms.as_slice(), &five);
        assert_eq!(
            select_sae(&r, true),
            Some((Akm::FtSae, CAP_MFPC | CAP_MFPR))
        );
    }

    #[test]
    fn gtk_kde_must_carry_a_ccmp_key() {
        for len in [0usize, 5, 32] {
            let mut kd: heapless::Vec<u8, 64> = heapless::Vec::new();
            let _ = kd.extend_from_slice(&[0xDD, u8::try_from(6 + len).unwrap_or(0)]);
            let _ = kd.extend_from_slice(&KDE_GTK);
            let _ = kd.extend_from_slice(&[1, 0]);
            let _ = kd.extend_from_slice(&[0x42; 32][..len]);
            let _ = pad_key_data(&mut kd);
            assert_eq!(find_gtk(&kd), None, "key of {len} bytes");
        }
    }

    #[test]
    fn igtk_kde_roundtrip() {
        let g = Igtk {
            key_id: 4,
            ipn: [1, 0, 0, 0, 0, 0],
            key: [0x5C; 16],
        };
        let mut v: heapless::Vec<u8, 64> = heapless::Vec::new();
        let _ = push_igtk_kde(&mut v, &g);
        let _ = pad_key_data(&mut v);
        assert_eq!(find_igtk(&v), Some(g));
    }

    #[test]
    fn gtk_kde_roundtrip_with_padding() {
        let mut kd: heapless::Vec<u8, 128> = heapless::Vec::new();
        let _ = kd.extend_from_slice(&RSNE_WPA2_PSK_CCMP);
        let mut key = heapless::Vec::new();
        let _ = key.extend_from_slice(&[9u8; 16]);
        let gtk = Gtk {
            index: 1,
            key,
            rsc: 0,
        };
        assert!(push_gtk_kde(&mut kd, &gtk).is_some());
        assert!(pad_key_data(&mut kd).is_some());
        assert_eq!(kd.len() % 8, 0);
        assert_eq!(find_gtk(&kd), Some(gtk));
        assert_eq!(find_rsne(&kd), Some(&RSNE_WPA2_PSK_CCMP[..]));
    }
}
