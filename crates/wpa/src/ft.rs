//! Fast BSS Transition with PSK (IEEE 802.11r, AKM 00-0F-AC:4; §12.7.1.7,
//! §13): key hierarchy, the FT MIC, Mobility Domain and Fast BSS
//! Transition elements, the GTK / IGTK subelements of the reassociation
//! response. Checked against hostapd's `wpa_common.c`.
//!
//! - PMK-R0 = KDF-SHA256-384(XXKey = PMK, "FT-R0", SSID len ‖ SSID ‖ MDID ‖
//!   R0KH-ID len ‖ R0KH-ID ‖ S0KH-ID)[..32], salt = [32..48];
//!   PMK-R0Name = SHA-256("FT-R0N" ‖ salt)[..16];
//! - PMK-R1 = KDF-SHA256-256(PMK-R0, "FT-R1", R1KH-ID ‖ S1KH-ID);
//!   PMK-R1Name = SHA-256("FT-R1N" ‖ PMK-R0Name ‖ R1KH-ID ‖ S1KH-ID)[..16];
//! - PTK = KDF-SHA256-384(PMK-R1, "FT-PTK", `SNonce` ‖ `ANonce` ‖ BSSID ‖ STA);
//! - MIC = AES-128-CMAC(KCK, STA ‖ AP ‖ seq ‖ RSNE ‖ MDE ‖ FTE with MIC 0
//!   ‖ RIC ‖ RSNXE), RIC and RSNXE when present (`wpa_ft_mic`); the MIC
//!   Control element count says how many elements are covered.

use sha2::{Digest, Sha256};

use crate::crypto::{Ptk, aes_cmac, aes_unwrap, ct_eq, kdf_sha256};
use crate::rsn::{Gtk, Igtk};

/// PMK-R0 level of an FT association (kept for transitions in the same
/// mobility domain).
#[derive(Clone, PartialEq, Eq)]
pub struct R0 {
    /// PMK-R0.
    pub pmk_r0: [u8; 32],
    /// PMK-R0Name.
    pub r0_name: [u8; 16],
    /// R0KH-ID of the mobility domain.
    pub r0kh: heapless::Vec<u8, R0KH_MAX>,
    /// Mobility domain ID.
    pub mdid: [u8; 2],
}

impl core::fmt::Debug for R0 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("R0(..)")
    }
}

impl R0 {
    /// From the PMK and the (re)association response's FTE.
    #[must_use]
    pub fn derive(
        pmk: &[u8; 32],
        ssid: &[u8],
        mdid: [u8; 2],
        r0kh: &[u8],
        s0kh: [u8; 6],
    ) -> Option<Self> {
        let (pmk_r0, r0_name) = pmk_r0(pmk, ssid, mdid, r0kh, s0kh);
        Some(Self {
            pmk_r0,
            r0_name,
            r0kh: heapless::Vec::from_slice(r0kh).ok()?,
            mdid,
        })
    }
}

/// Mobility Domain element ID.
pub const MDE_ID: u8 = 54;
/// Fast BSS Transition element ID.
pub const FTE_ID: u8 = 55;
/// FTE subelement: R1KH-ID.
pub const SUB_R1KH_ID: u8 = 1;
/// FTE subelement: GTK.
pub const SUB_GTK: u8 = 2;
/// FTE subelement: R0KH-ID.
pub const SUB_R0KH_ID: u8 = 3;
/// FTE subelement: IGTK.
pub const SUB_IGTK: u8 = 4;
/// Largest R0KH-ID (§9.4.2.47).
pub const R0KH_MAX: usize = 48;
/// RSN Extension element ID.
pub const RSNXE_ID: u8 = 244;
/// RIC Data element ID (start of a RIC).
const RDE_ID: u8 = 57;
/// MIC Control, first octet: RSNXE Used.
pub const MIC_CTRL_RSNXE_USED: u8 = 0x01;

fn name(parts: &[&[u8]]) -> [u8; 16] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    let d = h.finalize();
    let mut n = [0u8; 16];
    n.copy_from_slice(&d[..16]);
    n
}

/// `(PMK-R0, PMK-R0Name)` (`wpa_derive_pmk_r0`, FT-PSK: `XXKey` = PMK).
#[must_use]
pub fn pmk_r0(
    xxkey: &[u8; 32],
    ssid: &[u8],
    mdid: [u8; 2],
    r0kh: &[u8],
    s0kh: [u8; 6],
) -> ([u8; 32], [u8; 16]) {
    let mut ctx = [0u8; 1 + 32 + 2 + 1 + R0KH_MAX + 6];
    let mut n = 0;
    let ssid = &ssid[..ssid.len().min(32)];
    let r0kh = &r0kh[..r0kh.len().min(R0KH_MAX)];
    for part in [
        &[u8::try_from(ssid.len()).unwrap_or(0)][..],
        ssid,
        &mdid,
        &[u8::try_from(r0kh.len()).unwrap_or(0)],
        r0kh,
        &s0kh,
    ] {
        ctx[n..n + part.len()].copy_from_slice(part);
        n += part.len();
    }
    let mut data = [0u8; 48];
    kdf_sha256(xxkey, b"FT-R0", &ctx[..n], &mut data);
    let mut r0 = [0u8; 32];
    r0.copy_from_slice(&data[..32]);
    (r0, name(&[b"FT-R0N", &data[32..48]]))
}

/// PMK-R1Name (`wpa_derive_pmk_r1_name`).
#[must_use]
pub fn r1_name(r0_name: &[u8; 16], r1kh: [u8; 6], s1kh: [u8; 6]) -> [u8; 16] {
    name(&[b"FT-R1N", r0_name, &r1kh, &s1kh])
}

/// `(PMK-R1, PMK-R1Name)` for the AP with `r1kh` (`wpa_derive_pmk_r1`).
#[must_use]
pub fn pmk_r1(
    pmk_r0: &[u8; 32],
    r0_name: &[u8; 16],
    r1kh: [u8; 6],
    s1kh: [u8; 6],
) -> ([u8; 32], [u8; 16]) {
    let mut ctx = [0u8; 12];
    ctx[..6].copy_from_slice(&r1kh);
    ctx[6..].copy_from_slice(&s1kh);
    let mut r1 = [0u8; 32];
    kdf_sha256(pmk_r0, b"FT-R1", &ctx, &mut r1);
    (r1, r1_name(r0_name, r1kh, s1kh))
}

/// `(PTK, PTKName)` (`wpa_pmk_r1_to_ptk`, CCMP).
#[must_use]
pub fn ptk(
    pmk_r1: &[u8; 32],
    r1_name: &[u8; 16],
    snonce: &[u8; 32],
    anonce: &[u8; 32],
    sta: [u8; 6],
    bssid: [u8; 6],
) -> (Ptk, [u8; 16]) {
    let mut ctx = [0u8; 76];
    ctx[..32].copy_from_slice(snonce);
    ctx[32..64].copy_from_slice(anonce);
    ctx[64..70].copy_from_slice(&bssid);
    ctx[70..].copy_from_slice(&sta);
    let mut out = [0u8; 48];
    kdf_sha256(pmk_r1, b"FT-PTK", &ctx, &mut out);
    let mut p = Ptk {
        kck: [0; 16],
        kek: [0; 16],
        tk: [0; 16],
    };
    p.kck.copy_from_slice(&out[..16]);
    p.kek.copy_from_slice(&out[16..32]);
    p.tk.copy_from_slice(&out[32..]);
    (p, name(&[r1_name, b"FT-PTKN", &ctx[..64], &bssid, &sta]))
}

/// FT MIC (`wpa_ft_mic`, AES-128-CMAC): `seq` 5 for the reassociation
/// request, 6 for the response. `fte` is the whole element; its MIC field
/// is taken as zero.
#[must_use]
pub fn mic(
    kck: &[u8; 16],
    sta: [u8; 6],
    ap: [u8; 6],
    seq: u8,
    rsne: &[u8],
    mde: &[u8],
    fte: &[u8],
) -> Option<[u8; 16]> {
    mic_with(kck, sta, ap, seq, rsne, mde, fte, &[])
}

/// [`mic`] also over an RSNXE (empty = none) after the FTE.
#[must_use]
#[allow(
    clippy::too_many_arguments,
    reason = "the MIC inputs of §13.8.4 in their order"
)]
pub fn mic_with(
    kck: &[u8; 16],
    sta: [u8; 6],
    ap: [u8; 6],
    seq: u8,
    rsne: &[u8],
    mde: &[u8],
    fte: &[u8],
    ext: &[u8],
) -> Option<[u8; 16]> {
    let mut m = [0u8; 6 + 6 + 1 + 64 + 5 + 257 + 18];
    let mut n = 0;
    let fte_len = fte.len();
    if fte_len < 2 + 2 + 16 {
        return None;
    }
    for part in [
        &sta[..],
        &ap,
        &[seq],
        rsne,
        mde,
        &fte[..4],
        &[0u8; 16],
        &fte[20..],
        ext,
    ] {
        m.get_mut(n..n + part.len())?.copy_from_slice(part);
        n += part.len();
    }
    Some(aes_cmac(kck, &m[..n]))
}

/// Mobility Domain element: `(MDID, FT capability and policy)`.
#[must_use]
pub fn parse_mde(e: &[u8]) -> Option<([u8; 2], u8)> {
    if e.first() != Some(&MDE_ID) || e.get(1) != Some(&3) {
        return None;
    }
    Some(([*e.get(2)?, *e.get(3)?], *e.get(4)?))
}

/// Mobility Domain element.
#[must_use]
pub const fn mde(mdid: [u8; 2], cap: u8) -> [u8; 5] {
    [MDE_ID, 3, mdid[0], mdid[1], cap]
}

/// Parsed Fast BSS Transition element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fte<'a> {
    /// Element count of the MIC control field.
    pub element_count: u8,
    /// MIC (zero in the authentication frames).
    pub mic: [u8; 16],
    /// Authenticator nonce.
    pub anonce: [u8; 32],
    /// Supplicant nonce.
    pub snonce: [u8; 32],
    /// R1KH-ID subelement.
    pub r1kh: Option<[u8; 6]>,
    /// R0KH-ID subelement.
    pub r0kh: Option<&'a [u8]>,
    /// GTK subelement (reassociation response).
    pub gtk: Option<&'a [u8]>,
    /// IGTK subelement (reassociation response, PMF).
    pub igtk: Option<&'a [u8]>,
}

/// Parse an FTE (with its header).
#[must_use]
pub fn parse_fte(e: &[u8]) -> Option<Fte<'_>> {
    if e.first() != Some(&FTE_ID) {
        return None;
    }
    let b = e.get(2..2 + usize::from(*e.get(1)?))?;
    let mut f = Fte {
        element_count: *b.get(1)?,
        mic: b.get(2..18)?.try_into().ok()?,
        anonce: b.get(18..50)?.try_into().ok()?,
        snonce: b.get(50..82)?.try_into().ok()?,
        r1kh: None,
        r0kh: None,
        gtk: None,
        igtk: None,
    };
    let mut rest = b.get(82..)?;
    while rest.len() >= 2 {
        let (id, len) = (rest[0], usize::from(rest[1]));
        let v = rest.get(2..2 + len)?;
        match id {
            SUB_R1KH_ID => f.r1kh = v.try_into().ok(),
            SUB_R0KH_ID => f.r0kh = Some(v),
            SUB_GTK => f.gtk = Some(v),
            SUB_IGTK => f.igtk = Some(v),
            _ => {}
        }
        rest = &rest[2 + len..];
    }
    Some(f)
}

/// Build an FTE into `out` (MIC as given; subelements R1KH-ID and R0KH-ID
/// when present). Returns the length.
#[must_use]
pub fn build_fte(
    element_count: u8,
    mic: &[u8; 16],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
    r1kh: Option<[u8; 6]>,
    r0kh: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let mut n = 2;
    let mut put = |b: &[u8], n: &mut usize| -> Option<()> {
        out.get_mut(*n..*n + b.len())?.copy_from_slice(b);
        *n += b.len();
        Some(())
    };
    put(&[0, element_count], &mut n)?;
    put(mic, &mut n)?;
    put(anonce, &mut n)?;
    put(snonce, &mut n)?;
    if let Some(r1) = r1kh {
        put(&[SUB_R1KH_ID, 6], &mut n)?;
        put(&r1, &mut n)?;
    }
    if !r0kh.is_empty() {
        put(&[SUB_R0KH_ID, u8::try_from(r0kh.len()).ok()?], &mut n)?;
        put(r0kh, &mut n)?;
    }
    out[0] = FTE_ID;
    out[1] = u8::try_from(n - 2).ok()?;
    Some(n)
}

/// GTK subelement: Key Info (key ID in bits 0–1), Key Length, RSC (8),
/// wrapped key (`wpa_ft_process_gtk_subelem`). Only a CCMP-128 key (16
/// bytes) is taken.
#[must_use]
pub fn unwrap_gtk(kek: &[u8; 16], sub: &[u8]) -> Option<Gtk> {
    if sub.len() < 11 + 24 || !(sub.len() - 11).is_multiple_of(8) || sub[2] != 16 {
        return None;
    }
    let mut buf = [0u8; 40];
    let n = sub.len() - 11 - 8;
    aes_unwrap(kek, &sub[11..], buf.get_mut(..n)?).ok()?;
    let mut key = heapless::Vec::new();
    key.extend_from_slice(buf.get(..16)?).ok()?;
    Some(Gtk {
        index: sub[0] & 3,
        key,
        rsc: u64::from_le_bytes(sub.get(3..11)?.try_into().ok()?),
    })
}

/// IGTK subelement: Key ID (2), IPN (6), Key Length, wrapped key.
#[must_use]
pub fn unwrap_igtk(kek: &[u8; 16], sub: &[u8]) -> Option<Igtk> {
    if sub.len() != 2 + 6 + 1 + 24 || sub[8] != 16 {
        return None;
    }
    let mut key = [0u8; 16];
    aes_unwrap(kek, &sub[9..], &mut key).ok()?;
    Some(Igtk {
        key_id: u16::from_le_bytes([sub[0], sub[1]]),
        ipn: sub[2..8].try_into().ok()?,
        key,
    })
}

/// First PMKID of an RSNE.
fn rsne_pmkid(rsne: &[u8]) -> Option<[u8; 16]> {
    crate::rsn::RsnInfo::parse(rsne)?.pmkids.first().copied()
}

/// Element `id` (with header) in an element list.
fn find(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        let e = ies.get(..n)?;
        if e[0] == id {
            return Some(e);
        }
        ies = &ies[n..];
    }
    None
}

/// Why an FT transition failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FtError {
    /// Missing or inconsistent RSNE / MDE / FTE (also an unrequested RIC).
    Elements,
    /// R0KH-ID or R1KH-ID of the FTE not the ones of this transition.
    KeyHolder,
    /// PMKID of the RSNE not `PMKR0Name` (authentication) / `PMKR1Name`
    /// (reassociation).
    PmkName,
    /// MIC Control element count not the elements present.
    ElementCount,
    /// RSNXE of the reassociation response differs from the beacon's.
    Rsnxe,
    /// MIC of the reassociation response wrong.
    Mic,
    /// GTK / IGTK could not be unwrapped.
    Keys,
    /// Output buffer too small.
    Buffer,
}

/// Keys of a completed transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FtKeys {
    /// PTK with the target AP (KCK / KEK for later group handshakes).
    pub ptk: Ptk,
    /// Group key of the target.
    pub gtk: Gtk,
    /// Integrity group key (PMF).
    pub igtk: Option<Igtk>,
}

/// FT protocol over the air to `target` (§13.5): authentication (FT
/// algorithm) carries RSNE (`PMKR0Name`), MDE, FTE (`SNonce`, R0KH-ID); the
/// response brings `ANonce` and R1KH-ID; the reassociation request is signed
/// with the new KCK (sequence 5), the response (sequence 6) brings the
/// wrapped GTK / IGTK.
pub struct Transition {
    r0: R0,
    sta: [u8; 6],
    target: [u8; 6],
    snonce: [u8; 32],
    own_rsne: heapless::Vec<u8, 64>,
    mde: [u8; 5],
    /// Own RSNXE (SAE H2E: in the reassociation request, "RSNXE Used"),
    /// empty = none.
    rsnxe: heapless::Vec<u8, 8>,
    /// The target's RSNXE from its beacon (empty = none), compared with the
    /// reassociation response; `None` = not checked.
    ap_rsnxe: Option<heapless::Vec<u8, 16>>,
    /// After the authentication response.
    ptk: Option<Pending>,
}

/// Keys of a transition between the authentication and the reassociation:
/// PTK, `ANonce`, R1KH-ID, `PMKR1Name`.
type Pending = (Ptk, [u8; 32], [u8; 6], [u8; 16]);

impl Transition {
    /// `own_rsne` = our FT RSNE (no PMKID), `mde` of the target (same MDID
    /// as `r0`), `snonce` from the TRNG.
    #[must_use]
    pub fn new(
        r0: R0,
        sta: [u8; 6],
        target: [u8; 6],
        own_rsne: &[u8],
        mde: [u8; 5],
        snonce: [u8; 32],
    ) -> Self {
        Self {
            r0,
            sta,
            target,
            snonce,
            own_rsne: heapless::Vec::from_slice(own_rsne).unwrap_or_default(),
            mde,
            rsnxe: heapless::Vec::new(),
            ap_rsnxe: None,
            ptk: None,
        }
    }

    /// RSN extension elements: `own` (empty = none; SAE H2E) goes into the
    /// reassociation request with "RSNXE Used", `ap` is the target's from
    /// its beacon (empty = none): an RSNXE in the reassociation response
    /// must be that one; it must be there only when ours was sent. One too
    /// long to keep fails the response.
    #[must_use]
    pub fn with_rsnxe(mut self, own: &[u8], ap: &[u8]) -> Self {
        self.rsnxe = heapless::Vec::from_slice(own).unwrap_or_default();
        self.ap_rsnxe = Some(heapless::Vec::from_slice(ap).unwrap_or_else(|_| {
            let mut bad = heapless::Vec::new();
            let _ = bad.extend_from_slice(&[0, 0xFF]);
            bad
        }));
        self
    }

    /// Elements of the FT authentication request into `out`.
    #[must_use]
    pub fn auth_ies(&self, out: &mut [u8]) -> Option<usize> {
        let rsne = crate::rsn::with_pmkid(&self.own_rsne, &self.r0.r0_name);
        let mut n = 0;
        for part in [&rsne[..], &self.mde] {
            out.get_mut(n..n + part.len())?.copy_from_slice(part);
            n += part.len();
        }
        let f = build_fte(
            0,
            &[0; 16],
            &[0; 32],
            &self.snonce,
            None,
            &self.r0.r0kh,
            out.get_mut(n..)?,
        )?;
        Some(n + f)
    }

    /// Authentication response elements → reassociation request elements
    /// (RSNE with `PMKR1Name`, MDE, signed FTE) into `out`.
    ///
    /// # Errors
    /// [`FtError`].
    pub fn on_auth_response(&mut self, ies: &[u8], out: &mut [u8]) -> Result<usize, FtError> {
        let mde = find(ies, MDE_ID).ok_or(FtError::Elements)?;
        let fte =
            parse_fte(find(ies, FTE_ID).ok_or(FtError::Elements)?).ok_or(FtError::Elements)?;
        if mde != self.mde || fte.snonce != self.snonce {
            return Err(FtError::Elements);
        }
        if fte.r0kh != Some(&self.r0.r0kh[..]) {
            return Err(FtError::KeyHolder);
        }
        let pmkid = rsne_pmkid(find(ies, 48).ok_or(FtError::Elements)?);
        if !pmkid.is_some_and(|id| ct_eq(&id, &self.r0.r0_name)) {
            return Err(FtError::PmkName);
        }
        let r1kh = fte.r1kh.ok_or(FtError::KeyHolder)?;
        let (pmk_r1, r1n) = pmk_r1(&self.r0.pmk_r0, &self.r0.r0_name, r1kh, self.sta);
        let (p, _) = ptk(
            &pmk_r1,
            &r1n,
            &self.snonce,
            &fte.anonce,
            self.sta,
            self.target,
        );
        let rsne = crate::rsn::with_pmkid(&self.own_rsne, &r1n);
        let mut n = 0;
        for part in [&rsne[..], &self.mde] {
            out.get_mut(n..n + part.len())
                .ok_or(FtError::Buffer)?
                .copy_from_slice(part);
            n += part.len();
        }
        let fs = n;
        let used = !self.rsnxe.is_empty();
        let f = build_fte(
            3 + u8::from(used),
            &[0; 16],
            &fte.anonce,
            &self.snonce,
            Some(r1kh),
            &self.r0.r0kh,
            out.get_mut(n..).ok_or(FtError::Buffer)?,
        )
        .ok_or(FtError::Buffer)?;
        n += f;
        let fe = n;
        if used {
            out[fs + 2] |= MIC_CTRL_RSNXE_USED;
            out.get_mut(n..n + self.rsnxe.len())
                .ok_or(FtError::Buffer)?
                .copy_from_slice(&self.rsnxe);
            n += self.rsnxe.len();
        }
        let m = mic_with(
            &p.kck,
            self.sta,
            self.target,
            5,
            &rsne,
            &self.mde,
            &out[fs..fe],
            &self.rsnxe,
        )
        .ok_or(FtError::Buffer)?;
        out[fs + 4..fs + 20].copy_from_slice(&m);
        self.ptk = Some((p, fte.anonce, r1kh, r1n));
        Ok(n)
    }

    /// Check the reassociation response elements (MIC, nonces) and unwrap
    /// the group keys.
    ///
    /// # Errors
    /// [`FtError`].
    pub fn on_reassoc_response(&self, ies: &[u8]) -> Result<FtKeys, FtError> {
        let (p, anonce, r1kh, r1n) = self.ptk.as_ref().ok_or(FtError::Elements)?;
        let rsne = find(ies, 48).ok_or(FtError::Elements)?;
        let mde = find(ies, MDE_ID).ok_or(FtError::Elements)?;
        let fte_e = find(ies, FTE_ID).ok_or(FtError::Elements)?;
        let fte = parse_fte(fte_e).ok_or(FtError::Elements)?;
        if fte.anonce != *anonce || fte.snonce != self.snonce || mde != self.mde {
            return Err(FtError::Elements);
        }
        if fte.r0kh != Some(&self.r0.r0kh[..]) || fte.r1kh != Some(*r1kh) {
            return Err(FtError::KeyHolder);
        }
        if !rsne_pmkid(rsne).is_some_and(|id| ct_eq(&id, r1n)) {
            return Err(FtError::PmkName);
        }
        // No resources were requested: a RIC is not ours to cover.
        if find(ies, RDE_ID).is_some() {
            return Err(FtError::Elements);
        }
        let ext = find(ies, RSNXE_ID);
        // The AP returns its RSNXE when ours was in the request ("RSNXE
        // Used"); without ours it may leave it out (hostapd does,
        // `wpa_supplicant` only wants it back after using its own). One
        // that is present must be the beacon's (and is under the MIC).
        if let Some(ap) = &self.ap_rsnxe {
            let ok = match ext {
                Some(e) => e == ap.as_slice(),
                None => self.rsnxe.is_empty() || ap.is_empty(),
            };
            if !ok {
                return Err(FtError::Rsnxe);
            }
        }
        if fte.element_count != 3 + u8::from(ext.is_some()) {
            return Err(FtError::ElementCount);
        }
        let m = mic_with(
            &p.kck,
            self.sta,
            self.target,
            6,
            rsne,
            mde,
            fte_e,
            ext.unwrap_or(&[]),
        )
        .ok_or(FtError::Buffer)?;
        if !ct_eq(&m, &fte.mic) {
            return Err(FtError::Mic);
        }
        let gtk = unwrap_gtk(&p.kek, fte.gtk.ok_or(FtError::Keys)?).ok_or(FtError::Keys)?;
        let igtk = match fte.igtk {
            Some(i) => Some(unwrap_igtk(&p.kek, i).ok_or(FtError::Keys)?),
            None => None,
        };
        Ok(FtKeys {
            ptk: p.clone(),
            gtk,
            igtk,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test vectors")]
mod tests {
    use super::*;
    use crate::crypto::aes_wrap;

    fn h(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    const S0KH: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const R1KH: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    const BSSID: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];

    /// Values computed with hostapd's `wpa_common.c` (FT-PSK, CCMP) for
    /// PMK = 00..1f, SSID "LongNet", MDID a1b2, R0KH-ID "r0kh.example".
    #[test]
    fn key_hierarchy_matches_hostapd() {
        let xx: [u8; 32] = core::array::from_fn(|i| i as u8);
        let (r0, r0n) = pmk_r0(&xx, b"LongNet", [0xA1, 0xB2], b"r0kh.example", S0KH);
        assert_eq!(
            r0.to_vec(),
            h("b587b7665ecc31ba5814b1817ae0beff6f725cdb6b5629fdcbef2ef9aa5f23c9")
        );
        assert_eq!(r0n.to_vec(), h("eaa93fc0ab6e113615623c95d0d38292"));
        let (r1, r1n) = pmk_r1(&r0, &r0n, R1KH, S0KH);
        assert_eq!(
            r1.to_vec(),
            h("ea271bb67cf075e4737d01f56dd01dfbc1a0bb2405e8c08539bd779640106eee")
        );
        assert_eq!(r1n.to_vec(), h("9213e5f8e48d029a43ff13ee4dfbe7f1"));
        let sn: [u8; 32] = core::array::from_fn(|i| 0x10 + i as u8);
        let an: [u8; 32] = core::array::from_fn(|i| 0x80 + i as u8);
        let (p, pn) = ptk(&r1, &r1n, &sn, &an, S0KH, BSSID);
        assert_eq!(p.kck.to_vec(), h("da1d2b06eaa0aecffadc407ff09f9631"));
        assert_eq!(p.kek.to_vec(), h("8a50e2fc2759f5b6cd06c9dc4e669046"));
        assert_eq!(p.tk.to_vec(), h("96a1b2bc59fb30894f1dd5cef5eece02"));
        assert_eq!(pn.to_vec(), h("2c861702a8e3cc068c2527c5f9b8b2dd"));

        // MIC over RSNE (with PMKR1Name), MDE, FTE (count 3, R1KH-ID, R0KH-ID).
        let rsne = crate::rsn::with_pmkid(&crate::rsn::build_rsne(crate::rsn::Akm::FtPsk, 0), &r1n);
        assert_eq!(
            rsne.to_vec(),
            h("30260100000fac040100000fac040100000fac04000001009213e5f8e48d029a43ff13ee4dfbe7f1")
        );
        let mut fte = [0u8; 256];
        let n = build_fte(3, &[0; 16], &an, &sn, Some(R1KH), b"r0kh.example", &mut fte).unwrap();
        let m = mic(
            &p.kck,
            S0KH,
            BSSID,
            5,
            &rsne,
            &mde([0xA1, 0xB2], 1),
            &fte[..n],
        )
        .unwrap();
        assert_eq!(m.to_vec(), h("ff352bc0d9b5a2887b19ae0c8d5800e4"));
        let f = parse_fte(&fte[..n]).unwrap();
        assert_eq!(
            (f.element_count, f.r1kh, f.r0kh),
            (3, Some(R1KH), Some(&b"r0kh.example"[..]))
        );
    }

    #[test]
    fn transition_over_the_air() {
        let pmk = [0x42u8; 32];
        let own = crate::rsn::build_rsne(crate::rsn::Akm::FtPsk, 0);
        let r0 = R0::derive(&pmk, b"Yard", [0xA1, 0xB2], b"r0kh", S0KH).unwrap();
        let md = mde([0xA1, 0xB2], 1);
        let mut t = Transition::new(r0.clone(), S0KH, BSSID, &own, md, [0x11; 32]);
        let mut req = [0u8; 256];
        let n = t.auth_ies(&mut req).unwrap();
        let rf = parse_fte(find(&req[..n], FTE_ID).unwrap()).unwrap();
        let rr = crate::rsn::RsnInfo::parse(find(&req[..n], 48).unwrap()).unwrap();
        assert_eq!(rr.pmkids[0], r0.r0_name);
        assert_eq!((rf.snonce, rf.r0kh), ([0x11; 32], Some(&b"r0kh"[..])));

        // Target AP: derives the same PMK-R1 / PTK from its R1KH-ID.
        let anonce = [0x22; 32];
        let (r1, r1n) = pmk_r1(&r0.pmk_r0, &r0.r0_name, R1KH, S0KH);
        let (p, _) = ptk(&r1, &r1n, &[0x11; 32], &anonce, S0KH, BSSID);
        let mut resp = crate::rsn::with_pmkid(&own, &r0.r0_name).to_vec();
        resp.extend(md);
        let mut f = [0u8; 160];
        let m = build_fte(
            0,
            &[0; 16],
            &anonce,
            &[0x11; 32],
            Some(R1KH),
            b"r0kh",
            &mut f,
        )
        .unwrap();
        resp.extend(&f[..m]);
        let mut rq = [0u8; 256];
        let rn = t.on_auth_response(&resp, &mut rq).unwrap();
        // The reassociation request MIC verifies with the AP's KCK.
        let rsne1 = find(&rq[..rn], 48).unwrap();
        let fte1 = find(&rq[..rn], FTE_ID).unwrap();
        let want = mic(&p.kck, S0KH, BSSID, 5, rsne1, &md, fte1).unwrap();
        assert_eq!(parse_fte(fte1).unwrap().mic, want);
        assert_eq!(crate::rsn::RsnInfo::parse(rsne1).unwrap().pmkids[0], r1n);

        // Reassociation response: FTE with GTK subelement, MIC sequence 6.
        let mut gsub = vec![1u8, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut w = [0u8; 24];
        aes_wrap(&p.kek, &[0x33; 16], &mut w).unwrap();
        gsub.extend(w);
        let mut fte2 = f[..m].to_vec();
        fte2[3] = 3;
        fte2.push(SUB_GTK);
        fte2.push(u8::try_from(gsub.len()).unwrap());
        fte2.extend(&gsub);
        fte2[1] = u8::try_from(fte2.len() - 2).unwrap();
        let rsne2 = crate::rsn::with_pmkid(&own, &r1n);
        let m2 = mic(&p.kck, S0KH, BSSID, 6, &rsne2, &md, &fte2).unwrap();
        fte2[4..20].copy_from_slice(&m2);
        let mut ies = rsne2.to_vec();
        ies.extend(md);
        ies.extend(&fte2);
        let k = t.on_reassoc_response(&ies).unwrap();
        assert_eq!(
            (k.ptk.tk, k.gtk.index, k.gtk.key.as_slice()),
            (p.tk, 1, &[0x33u8; 16][..])
        );
        // A forged MIC is refused.
        let mut bad = ies.clone();
        let at = bad.len() - fte2.len() + 4;
        bad[at] ^= 1;
        assert_eq!(t.on_reassoc_response(&bad), Err(FtError::Mic));
    }

    /// The target AP of `transition_with_rsnxe`: its reassociation
    /// response with a given element count, R1KH-ID, PMKID and RSNXE.
    struct Target {
        p: Ptk,
        anonce: [u8; 32],
        md: [u8; 5],
        own: heapless::Vec<u8, 64>,
    }

    impl Target {
        fn response(&self, count: u8, r1kh: [u8; 6], pmkid: &[u8; 16], rsnxe: &[u8]) -> Vec<u8> {
            let mut f = [0u8; 160];
            let m = build_fte(
                count,
                &[0; 16],
                &self.anonce,
                &[0x11; 32],
                Some(r1kh),
                b"r0kh",
                &mut f,
            )
            .unwrap();
            let mut fte = f[..m].to_vec();
            let mut gsub = vec![1u8, 0, 16, 9, 0, 0, 0, 0, 0, 0, 0];
            let mut w = [0u8; 24];
            aes_wrap(&self.p.kek, &[0x33; 16], &mut w).unwrap();
            gsub.extend(w);
            fte.push(SUB_GTK);
            fte.push(u8::try_from(gsub.len()).unwrap());
            fte.extend(&gsub);
            fte[1] = u8::try_from(fte.len() - 2).unwrap();
            let rsne = crate::rsn::with_pmkid(&self.own, pmkid);
            let mic = mic_with(&self.p.kck, S0KH, BSSID, 6, &rsne, &self.md, &fte, rsnxe).unwrap();
            fte[4..20].copy_from_slice(&mic);
            let mut ies = rsne.to_vec();
            ies.extend(self.md);
            ies.extend(&fte);
            ies.extend(rsnxe);
            ies
        }
    }

    /// F4: FT-SAE with H2E: RSNXE in the reassociation request ("RSNXE
    /// Used", counted and covered by the MIC); the response is checked for
    /// R1KH-ID, PMKR1Name, element count, RSNXE against the beacon and the
    /// MIC over the elements present; GTK RSC taken from the subelement.
    #[test]
    fn transition_with_rsnxe() {
        let pmk = [0x42u8; 32];
        let own = crate::rsn::build_rsne(crate::rsn::Akm::FtSae, 0xC0);
        let r0 = R0::derive(&pmk, b"Yard", [0xA1, 0xB2], b"r0kh", S0KH).unwrap();
        let md = mde([0xA1, 0xB2], 1);
        let h2e = [RSNXE_ID, 1, 0x20];
        let mut t =
            Transition::new(r0.clone(), S0KH, BSSID, &own, md, [0x11; 32]).with_rsnxe(&h2e, &h2e);
        let anonce = [0x22; 32];
        let (r1, r1n) = pmk_r1(&r0.pmk_r0, &r0.r0_name, R1KH, S0KH);
        let (p, _) = ptk(&r1, &r1n, &[0x11; 32], &anonce, S0KH, BSSID);
        let mut f = [0u8; 160];
        let m = build_fte(
            0,
            &[0; 16],
            &anonce,
            &[0x11; 32],
            Some(R1KH),
            b"r0kh",
            &mut f,
        )
        .unwrap();
        let auth = |pmkid: &[u8; 16]| {
            let mut v = crate::rsn::with_pmkid(&own, pmkid).to_vec();
            v.extend(md);
            v.extend(&f[..m]);
            v
        };
        let mut rq = [0u8; 300];
        // Authentication response naming another PMKR0Name: refused.
        assert_eq!(
            t.on_auth_response(&auth(&[0xEE; 16]), &mut rq),
            Err(FtError::PmkName)
        );
        let rn = t.on_auth_response(&auth(&r0.r0_name), &mut rq).unwrap();
        let rsne1 = find(&rq[..rn], 48).unwrap();
        let fte1 = find(&rq[..rn], FTE_ID).unwrap();
        assert_eq!(find(&rq[..rn], RSNXE_ID), Some(&h2e[..]));
        assert_eq!(
            (fte1[2], fte1[3]),
            (MIC_CTRL_RSNXE_USED, 4),
            "RSNXE Used, four elements"
        );
        let want = mic_with(&p.kck, S0KH, BSSID, 5, rsne1, &md, fte1, &h2e).unwrap();
        assert_eq!(parse_fte(fte1).unwrap().mic, want);

        let target = Target {
            p,
            anonce,
            md,
            own: own.clone(),
        };
        let k = t
            .on_reassoc_response(&target.response(4, R1KH, &r1n, &h2e))
            .unwrap();
        assert_eq!((k.gtk.index, k.gtk.rsc), (1, 9));
        assert_eq!(
            t.on_reassoc_response(&target.response(3, R1KH, &r1n, &h2e)),
            Err(FtError::ElementCount)
        );
        assert_eq!(
            t.on_reassoc_response(&target.response(3, R1KH, &r1n, &[])),
            Err(FtError::Rsnxe),
            "RSNXE stripped"
        );
        assert_eq!(
            t.on_reassoc_response(&target.response(4, [9; 6], &r1n, &h2e)),
            Err(FtError::KeyHolder)
        );
        assert_eq!(
            t.on_reassoc_response(&target.response(4, R1KH, &[0xEE; 16], &h2e)),
            Err(FtError::PmkName)
        );
    }

    /// Without RSNXE of ours in the request (FT-PSK, SAE without H2E) the
    /// target may leave its RSNXE out of the reassociation response, as
    /// hostapd does, even when its beacon has one; one that is there must
    /// still be the beacon's.
    #[test]
    fn missing_rsnxe_tolerated_when_ours_was_not_sent() {
        let pmk = [0x42u8; 32];
        let own = crate::rsn::build_rsne(crate::rsn::Akm::FtPsk, 0);
        let r0 = R0::derive(&pmk, b"Yard", [0xA1, 0xB2], b"r0kh", S0KH).unwrap();
        let md = mde([0xA1, 0xB2], 1);
        let beacon_rsnxe = [RSNXE_ID, 1, 0x20];
        let mut t = Transition::new(r0.clone(), S0KH, BSSID, &own, md, [0x11; 32])
            .with_rsnxe(&[], &beacon_rsnxe);
        let anonce = [0x22; 32];
        let (r1, r1n) = pmk_r1(&r0.pmk_r0, &r0.r0_name, R1KH, S0KH);
        let (p, _) = ptk(&r1, &r1n, &[0x11; 32], &anonce, S0KH, BSSID);
        let mut f = [0u8; 160];
        let m = build_fte(
            0,
            &[0; 16],
            &anonce,
            &[0x11; 32],
            Some(R1KH),
            b"r0kh",
            &mut f,
        )
        .unwrap();
        let mut auth = crate::rsn::with_pmkid(&own, &r0.r0_name).to_vec();
        auth.extend(md);
        auth.extend(&f[..m]);
        let mut rq = [0u8; 300];
        let rn = t.on_auth_response(&auth, &mut rq).unwrap();
        assert_eq!(find(&rq[..rn], RSNXE_ID), None, "no RSNXE of ours");
        let target = Target {
            p,
            anonce,
            md,
            own: own.clone(),
        };
        // hostapd: no RSNXE back, three elements under the MIC.
        let k = t
            .on_reassoc_response(&target.response(3, R1KH, &r1n, &[]))
            .unwrap();
        assert_eq!(k.gtk.index, 1);
        // Present: the beacon's, counted and under the MIC.
        assert!(
            t.on_reassoc_response(&target.response(4, R1KH, &r1n, &beacon_rsnxe))
                .is_ok()
        );
        // Present but not the beacon's: refused.
        assert_eq!(
            t.on_reassoc_response(&target.response(4, R1KH, &r1n, &[RSNXE_ID, 1, 0x00])),
            Err(FtError::Rsnxe)
        );
    }

    #[test]
    fn gtk_and_igtk_subelements() {
        let kek = [9u8; 16];
        let mut sub = vec![2, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut wrapped = [0u8; 24];
        aes_wrap(&kek, &[0x33; 16], &mut wrapped).unwrap();
        sub.extend(wrapped);
        let g = unwrap_gtk(&kek, &sub).unwrap();
        assert_eq!((g.index, g.key.as_slice()), (2, &[0x33u8; 16][..]));
        let mut isub = vec![4, 0, 7, 0, 0, 0, 0, 0, 16];
        aes_wrap(&kek, &[0x5A; 16], &mut wrapped).unwrap();
        isub.extend(wrapped);
        let i = unwrap_igtk(&kek, &isub).unwrap();
        assert_eq!((i.key_id, i.ipn[0], i.key), (4, 7, [0x5A; 16]));
    }
}
