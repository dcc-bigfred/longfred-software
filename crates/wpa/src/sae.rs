//! WPA3-SAE (IEEE 802.11-2020 §12.4, hostapd `sae.c`) for group 19
//! (NIST P-256): password element by hunting-and-pecking or hash-to-element
//! (H2E), the commit and confirm exchange in Authentication frames
//! (algorithm 3), KCK / PMK / PMKID.
//!
//! The station side only (the Soft-AP stays WPA2-PSK, D23). No other group:
//! an AP insisting on one is answered as unsupported by the caller.
//!
//! Cost on the MCU: P-256 scalar multiplications (one for the commit,
//! two for the shared secret, one more for an H2E password element), each
//! a few tens of milliseconds; the caller may yield between the steps.

use hmac::{Hmac, Mac};
use p256::elliptic_curve::bigint::U256;
use p256::elliptic_curve::generic_array::GenericArray;
use p256::elliptic_curve::group::Group;
use p256::elliptic_curve::hash2curve::{FromOkm, MapToCurve};
use p256::elliptic_curve::ops::Reduce;
use p256::elliptic_curve::point::{AffineCoordinates, DecompressPoint};
use p256::elliptic_curve::sec1::{EncodedPoint, FromEncodedPoint, ToEncodedPoint};
use p256::elliptic_curve::subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use p256::elliptic_curve::{Curve, PrimeField};
use p256::{AffinePoint, FieldElement, NistP256, ProjectivePoint, Scalar};
use sha2::Sha256;

use crate::crypto::kdf_sha256;

type HmacSha256 = Hmac<Sha256>;

/// Authentication algorithm number of SAE.
pub const ALG_SAE: u16 = 3;
/// Authentication transaction sequence number of the commit.
pub const SEQ_COMMIT: u16 = 1;
/// Authentication transaction sequence number of the confirm.
pub const SEQ_CONFIRM: u16 = 2;
/// Finite cyclic group 19 (P-256), the only one here.
pub const GROUP: u16 = 19;
/// Status: the AP wants an anti-clogging token in the commit.
pub const STATUS_ANTI_CLOGGING_TOKEN_REQ: u16 = 76;
/// Status: finite cyclic group not supported.
pub const STATUS_GROUP_NOT_SUPPORTED: u16 = 77;
/// Commit with an H2E password element (instead of status 0).
pub const STATUS_SAE_HASH_TO_ELEMENT: u16 = 126;
/// RSN extension element.
pub const EID_RSNX: u8 = 244;
/// RSNXE capability bit "SAE hash-to-element".
pub const RSNX_SAE_H2E: u8 = 1 << 5;
/// BSS membership selector of an H2E-only BSS (in Supported Rates).
pub const SELECTOR_H2E_ONLY: u8 = 123;

const EID_EXTENSION: u8 = 255;
const EXT_REJECTED_GROUPS: u8 = 92;
const EXT_ANTI_CLOGGING_TOKEN: u8 = 93;
/// Hunting-and-pecking rounds at least (`dragonfly_min_pwe_loop_iter`).
const HNP_MIN_ROUNDS: u8 = 40;
/// Prime p of P-256, big-endian (context of the H&P KDF).
const PRIME: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF,
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// Length of a scalar / coordinate.
pub const LEN: usize = 32;
/// Commit body without token or elements: group, scalar, element.
pub const COMMIT_LEN: usize = 2 + 3 * LEN;
/// Confirm body: send-confirm and the confirm hash.
pub const CONFIRM_LEN: usize = 2 + LEN;

/// What went wrong in the exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaeError {
    /// No password element (no x found in 200 rounds; not in practice).
    NoPwe,
    /// The random source gave no usable scalar.
    Random,
    /// A group other than 19 (status 77 to send).
    Group(u16),
    /// Malformed or invalid peer commit (scalar / element).
    BadCommit,
    /// The peer reflected our own commit (drop silently).
    Reflection,
    /// The shared secret is the point at infinity.
    Identity,
    /// Malformed confirm or wrong confirm hash (wrong password).
    Confirm,
}

/// Password element of a peer pair.
#[derive(Clone, Copy, Debug)]
pub struct Pwe(ProjectivePoint);

impl Pwe {
    /// Affine coordinates `x || y` (tests, logs of vectors).
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 2 * LEN] {
        point_bytes(&self.0.to_affine())
    }
}

/// H2E password-derived point (per SSID and password; reusable for every
/// AP of the network).
#[derive(Clone, Copy, Debug)]
pub struct Pt(ProjectivePoint);

/// `MAX(a, b) || MIN(a, b)`.
fn max_min(a: [u8; 6], b: [u8; 6]) -> [u8; 12] {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    let mut k = [0u8; 12];
    k[..6].copy_from_slice(&hi);
    k[6..].copy_from_slice(&lo);
    k
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let Ok(mut m) = HmacSha256::new_from_slice(key) else {
        return [0; 32];
    };
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

fn point_bytes(p: &AffinePoint) -> [u8; 2 * LEN] {
    let e = p.to_encoded_point(false);
    let mut out = [0u8; 2 * LEN];
    if let (Some(x), Some(y)) = (e.x(), e.y()) {
        out[..LEN].copy_from_slice(x);
        out[LEN..].copy_from_slice(y);
    }
    out
}

fn point_from(b: &[u8]) -> Option<AffinePoint> {
    let x = GenericArray::from_slice(b.get(..LEN)?);
    let y = GenericArray::from_slice(b.get(LEN..2 * LEN)?);
    let e = EncodedPoint::<NistP256>::from_affine_coordinates(x, y, false);
    Option::from(AffinePoint::from_encoded_point(&e))
}

fn scalar_from(b: &[u8]) -> Option<Scalar> {
    let arr: [u8; LEN] = b.get(..LEN)?.try_into().ok()?;
    Option::from(Scalar::from_repr(arr.into()))
}

/// 1 < s (scalars of the exchange are in 2..r−1).
fn above_one(s: &Scalar) -> bool {
    *s != Scalar::ZERO && *s != Scalar::ONE
}

/// Hunting-and-pecking password element (`sae_derive_pwe_ecc`): at least
/// 40 rounds whatever the round that found x (timing).
///
/// # Errors
/// [`SaeError::NoPwe`].
pub fn pwe_hunting_and_pecking(
    password: &[u8],
    addr1: &[u8; 6],
    addr2: &[u8; 6],
) -> Result<Pwe, SaeError> {
    let key = max_min(*addr1, *addr2);
    let mut found = Choice::from(0);
    let mut x = [0u8; LEN];
    let mut odd = Choice::from(0);
    let mut counter = 1u8;
    loop {
        if counter > HNP_MIN_ROUNDS && bool::from(found) {
            break;
        }
        if counter > 200 {
            return Err(SaeError::NoPwe);
        }
        let seed = hmac(&key, &[password, &[counter]]);
        let mut value = [0u8; LEN];
        kdf_sha256(&seed, b"SAE Hunting and Pecking", &PRIME, &mut value);
        let below_p = FieldElement::from_bytes(&value.into()).is_some();
        let on_curve = AffinePoint::decompress(&value.into(), Choice::from(0)).is_some();
        let hit = below_p & on_curve & !found;
        for (d, s) in x.iter_mut().zip(value) {
            d.conditional_assign(&s, hit);
        }
        odd.conditional_assign(&Choice::from(seed[31] & 1), hit);
        found |= hit;
        counter += 1;
    }
    let p: Option<AffinePoint> = AffinePoint::decompress(&x.into(), odd).into();
    p.map(|p| Pwe(p.into())).ok_or(SaeError::NoPwe)
}

/// HKDF-Expand (RFC 5869) with SHA-256 for up to two blocks.
fn hkdf_expand_48(prk: &[u8; 32], info: &[u8]) -> [u8; 48] {
    let t1 = hmac(prk, &[info, &[1]]);
    let t2 = hmac(prk, &[&t1, info, &[2]]);
    let mut out = [0u8; 48];
    out[..32].copy_from_slice(&t1);
    out[32..].copy_from_slice(&t2[..16]);
    out
}

/// H2E password-derived point (`sae_derive_pt_ecc`): two SSWU points of the
/// HKDF of SSID, password and the optional password identifier.
#[must_use]
pub fn pt(ssid: &[u8], password: &[u8], identifier: Option<&[u8]>) -> Pt {
    let seed = hmac(ssid, &[password, identifier.unwrap_or(&[])]);
    let u1 = FieldElement::from_okm(&hkdf_expand_48(&seed, b"SAE Hash to Element u1 P1").into());
    let u2 = FieldElement::from_okm(&hkdf_expand_48(&seed, b"SAE Hash to Element u2 P2").into());
    Pt(u1.map_to_curve() + u2.map_to_curve())
}

/// H2E password element of a peer pair (`sae_derive_pwe_from_pt_ecc`):
/// `(H(0, MAX || MIN) mod (r − 1) + 1) · PT`.
#[must_use]
pub fn pwe_from_pt(pt: &Pt, addr1: &[u8; 6], addr2: &[u8; 6]) -> Pwe {
    let h = hmac(&[0u8; 32], &[&max_min(*addr1, *addr2)]);
    let q1 = NistP256::ORDER.wrapping_sub(&U256::ONE);
    let mut v = U256::from_be_slice(&h);
    // h < 2^256 < 2 (r − 1): one subtraction reduces.
    let (d, borrow) = v.sbb(&q1, p256::elliptic_curve::bigint::Limb::ZERO);
    let ge = Choice::from(u8::from(borrow.0 == 0));
    v = U256::conditional_select(&v, &d, ge);
    v = v.wrapping_add(&U256::ONE);
    let val = <Scalar as Reduce<U256>>::reduce(v);
    Pwe(pt.0 * val)
}

/// Keys of a finished commit exchange.
#[derive(Clone, Copy)]
struct Keys {
    kck: [u8; 32],
    pmk: [u8; 32],
    pmkid: [u8; 16],
}

/// One SAE exchange with a peer (station side).
pub struct Sae {
    pwe: ProjectivePoint,
    h2e: bool,
    rand: Scalar,
    scalar: Scalar,
    element: AffinePoint,
    peer: Option<(Scalar, AffinePoint)>,
    keys: Option<Keys>,
    send_confirm: u16,
}

impl Sae {
    /// New exchange with `pwe`: `rand` / `mask` in 2..r−1 drawn from
    /// `random` (32 bytes per call, a hardware RNG).
    ///
    /// # Errors
    /// [`SaeError::Random`] when 100 draws gave nothing usable.
    pub fn new(
        pwe: &Pwe,
        h2e: bool,
        mut random: impl FnMut() -> [u8; 32],
    ) -> Result<Self, SaeError> {
        for _ in 0..100 {
            if let Ok(s) = Self::with_secrets(pwe, h2e, &random(), &random()) {
                return Ok(s);
            }
        }
        Err(SaeError::Random)
    }

    /// As [`Sae::new`] with given `rand` and `mask` (test vectors).
    ///
    /// # Errors
    /// [`SaeError::Random`] for values out of range.
    pub fn with_secrets(
        pwe: &Pwe,
        h2e: bool,
        rand: &[u8; 32],
        mask: &[u8; 32],
    ) -> Result<Self, SaeError> {
        let (Some(r), Some(m)) = (scalar_from(rand), scalar_from(mask)) else {
            return Err(SaeError::Random);
        };
        let scalar = r + m;
        if !above_one(&r) || !above_one(&m) || !above_one(&scalar) {
            return Err(SaeError::Random);
        }
        let element = (-(pwe.0 * m)).to_affine();
        Ok(Self {
            pwe: pwe.0,
            h2e,
            rand: r,
            scalar,
            element,
            peer: None,
            keys: None,
            send_confirm: 0,
        })
    }

    /// H2E in use (status 126 on the commit).
    #[must_use]
    pub const fn h2e(&self) -> bool {
        self.h2e
    }

    /// Status code of our commit frame.
    #[must_use]
    pub const fn commit_status(&self) -> u16 {
        if self.h2e {
            STATUS_SAE_HASH_TO_ELEMENT
        } else {
            0
        }
    }

    /// Commit body (after algorithm, sequence and status), with the AP's
    /// anti-clogging `token` when it asked for one.
    ///
    /// `None` when `out` is too small.
    pub fn write_commit<const N: usize>(
        &self,
        token: Option<&[u8]>,
        out: &mut heapless::Vec<u8, N>,
    ) -> Option<()> {
        out.extend_from_slice(&GROUP.to_le_bytes()).ok()?;
        if let (Some(t), false) = (token, self.h2e) {
            out.extend_from_slice(t).ok()?;
        }
        out.extend_from_slice(&self.scalar.to_bytes()).ok()?;
        out.extend_from_slice(&point_bytes(&self.element)).ok()?;
        if let (Some(t), true) = (token, self.h2e) {
            let len = u8::try_from(1 + t.len()).ok()?;
            out.extend_from_slice(&[EID_EXTENSION, len, EXT_ANTI_CLOGGING_TOKEN])
                .ok()?;
            out.extend_from_slice(t).ok()?;
        }
        Some(())
    }

    /// The peer's commit body: checks, shared secret, keys
    /// (`sae_parse_commit` + `sae_process_commit`).
    ///
    /// # Errors
    /// [`SaeError::Group`], [`SaeError::BadCommit`], [`SaeError::Reflection`],
    /// [`SaeError::Identity`].
    pub fn process_commit(&mut self, body: &[u8]) -> Result<(), SaeError> {
        let g = body.get(..2).ok_or(SaeError::BadCommit)?;
        let group = u16::from_le_bytes([g[0], g[1]]);
        if group != GROUP {
            return Err(SaeError::Group(group));
        }
        let rest = &body[2..];
        let s = scalar_from(rest).ok_or(SaeError::BadCommit)?;
        if !above_one(&s) {
            return Err(SaeError::BadCommit);
        }
        let coords = rest.get(LEN..3 * LEN).ok_or(SaeError::BadCommit)?;
        // Coordinates below p, point on the curve (`from_encoded_point`).
        for c in coords.chunks_exact(LEN) {
            if c >= &PRIME[..] {
                return Err(SaeError::BadCommit);
            }
        }
        let e = point_from(coords).ok_or(SaeError::BadCommit)?;
        if s == self.scalar && e == self.element {
            return Err(SaeError::Reflection);
        }
        // K = rand · (peer-scalar · PWE + PEER-ELEMENT), k = x(K).
        let k = (self.pwe * s + ProjectivePoint::from(e)) * self.rand;
        if bool::from(k.is_identity()) {
            return Err(SaeError::Identity);
        }
        let kx = k.to_affine().x();
        // H2E: the peer's Rejected Groups element salts the keyseed.
        let mut salt: heapless::Vec<u8, 32> = heapless::Vec::new();
        if self.h2e
            && let Some(r) = find_ext(&rest[3 * LEN..], EXT_REJECTED_GROUPS)
        {
            let _ = salt.extend_from_slice(&r[..r.len().min(32)]);
        }
        if salt.is_empty() {
            let _ = salt.resize(32, 0);
        }
        let keyseed = hmac(&salt, &[&kx]);
        let sum = (self.scalar + s).to_bytes();
        let mut kp = [0u8; 64];
        kdf_sha256(&keyseed, b"SAE KCK and PMK", &sum, &mut kp);
        let mut keys = Keys {
            kck: [0; 32],
            pmk: [0; 32],
            pmkid: [0; 16],
        };
        keys.kck.copy_from_slice(&kp[..32]);
        keys.pmk.copy_from_slice(&kp[32..]);
        keys.pmkid.copy_from_slice(&sum[..16]);
        self.peer = Some((s, e));
        self.keys = Some(keys);
        Ok(())
    }

    /// `CN(KCK, sc, scalar1, element1, scalar2, element2)`.
    fn cn(
        kck: &[u8; 32],
        sc: &[u8],
        a: (&Scalar, &AffinePoint),
        b: (&Scalar, &AffinePoint),
    ) -> [u8; 32] {
        hmac(
            kck,
            &[
                sc,
                &a.0.to_bytes(),
                &point_bytes(a.1),
                &b.0.to_bytes(),
                &point_bytes(b.1),
            ],
        )
    }

    /// Confirm body (send-confirm counter and hash) after
    /// [`Sae::process_commit`].
    ///
    /// # Errors
    /// No peer commit yet.
    pub fn write_confirm(&mut self) -> Result<[u8; CONFIRM_LEN], SaeError> {
        let (Some((ps, pe)), Some(k)) = (self.peer, self.keys) else {
            return Err(SaeError::Confirm);
        };
        self.send_confirm = self.send_confirm.saturating_add(1).min(0xFFFE);
        let sc = self.send_confirm.to_le_bytes();
        let h = Self::cn(&k.kck, &sc, (&self.scalar, &self.element), (&ps, &pe));
        let mut out = [0u8; CONFIRM_LEN];
        out[..2].copy_from_slice(&sc);
        out[2..].copy_from_slice(&h);
        Ok(out)
    }

    /// Check the peer's confirm body.
    ///
    /// # Errors
    /// [`SaeError::Confirm`] (wrong password on one side, or garbage).
    pub fn check_confirm(&self, body: &[u8]) -> Result<(), SaeError> {
        let (Some((ps, pe)), Some(k)) = (self.peer, self.keys) else {
            return Err(SaeError::Confirm);
        };
        let sc = body.get(..2).ok_or(SaeError::Confirm)?;
        let got = body.get(2..CONFIRM_LEN).ok_or(SaeError::Confirm)?;
        let want = Self::cn(&k.kck, sc, (&ps, &pe), (&self.scalar, &self.element));
        if bool::from(want.ct_eq(got)) {
            Ok(())
        } else {
            Err(SaeError::Confirm)
        }
    }

    /// PMK and PMKID once the commit exchange is done.
    #[must_use]
    pub fn pmk(&self) -> Option<([u8; 32], [u8; 16])> {
        self.keys.map(|k| (k.pmk, k.pmkid))
    }

    /// KCK (tests).
    #[must_use]
    pub fn kck(&self) -> Option<[u8; 32]> {
        self.keys.map(|k| k.kck)
    }
}

/// Payload of extension element `ext` in `ies` (after its extension id).
fn find_ext(mut ies: &[u8], ext: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        let e = ies.get(..n)?;
        if e[0] == EID_EXTENSION && e.get(2) == Some(&ext) {
            return e.get(3..);
        }
        ies = &ies[n..];
    }
    None
}

/// Deterministic random bit generator for the exchange's scalars:
/// `HMAC-SHA256(seed, counter)`. `seed` must come from a hardware RNG and
/// never leave the device (not the `SNonce`: that one is sent in clear).
pub fn drbg(seed: &[u8; 32], counter: &mut u32) -> [u8; 32] {
    *counter = counter.wrapping_add(1);
    hmac(seed, &[b"LongFred SAE", &counter.to_le_bytes()])
}

/// Anti-clogging token of a status-76 commit body (`group || token`, H2E:
/// the token in its container element).
#[must_use]
pub fn token_request(body: &[u8], h2e: bool) -> Option<&[u8]> {
    let g = body.get(..2)?;
    if u16::from_le_bytes([g[0], g[1]]) != GROUP {
        return None;
    }
    let rest = &body[2..];
    let t = if h2e {
        find_ext(rest, EXT_ANTI_CLOGGING_TOKEN)?
    } else {
        rest
    };
    (!t.is_empty() && t.len() <= 64).then_some(t)
}

/// RSNXE we send in the association request when H2E is in use.
pub const RSNXE_H2E: [u8; 3] = [EID_RSNX, 1, RSNX_SAE_H2E];

/// The AP supports H2E (RSNXE bit) / requires it (membership selector).
#[must_use]
pub fn ap_h2e(rsnxe: Option<&[u8]>, rates: &[u8]) -> (bool, bool) {
    let required = rates.iter().any(|&r| r & 0x7F == SELECTOR_H2E_ONLY);
    let supported = rsnxe
        .and_then(|r| r.first())
        .is_some_and(|b| b & RSNX_SAE_H2E != 0);
    (supported || required, required)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test vectors")]
mod tests {
    extern crate std;
    use super::*;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        let s: std::string::String = s.split_whitespace().collect();
        let mut out = [0u8; N];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    // IEEE Std 802.11-2020 Annex J.10 (hostapd `common_module_tests.c`).
    const ADDR1: [u8; 6] = [0x4d, 0x3f, 0x2f, 0xff, 0xe3, 0x87];
    const ADDR2: [u8; 6] = [0xa5, 0xd8, 0xaa, 0x95, 0x8e, 0x3c];

    #[test]
    fn annex_j10_hunting_and_pecking() {
        let rand: [u8; 32] =
            hex("992465fd3daa3c60aa6565b7f62a2a7f2e12dd12f198faf4fbed89d7ff1ace94");
        let mask: [u8; 32] =
            hex("9507a90f777a044d6a0830b91ea3d5dd70bece44e1acffb86983b5e1bf9fb322");
        let local_commit: [u8; 98] = hex(
            "13002e2c0f0db52440ad146d967114ce005ce1eab0aa2c2e5c2871b774f6c2575c65d5ad9e00829707aa36ba8b859738\
             fc961d08243505f47c035376d7ac4bc8d7b95083bf43827d0fc31ed778dd3671fd21a46d1091d64b6f9a1e1272621325dbe1",
        );
        let peer_commit: [u8; 98] = hex(
            "1300591b96f3397fb945100848e7b550543b6720d88337ee93fc49fd6df7e08b5223e71b9bb048d3873f20556953a96c\
             91536fd8ee6ca9b4a68a148b056a909be03e83ae208f60f8ef5537858074db0668703239986299 9b511e0a1552a5fea317c2",
        );
        let kck: [u8; 32] = hex("1e733f6d9bd53256287304338831b09a39406d121017073a5c30db36f36cb81a");
        let pmk: [u8; 32] = hex("4e4dfab1a2dd8ac1a91790f953faaa452ae5c6873ab75b63605ba663f8a7fe59");
        let pmkid: [u8; 16] = hex("8747a600eea3f9f22475df58ca1e5498");

        let pwe = pwe_hunting_and_pecking(b"mekmitasdigoat", &ADDR1, &ADDR2).unwrap();
        let mut sae = Sae::with_secrets(&pwe, false, &rand, &mask).unwrap();
        let mut c: heapless::Vec<u8, 128> = heapless::Vec::new();
        sae.write_commit(None, &mut c).unwrap();
        assert_eq!(&c[..], &local_commit[..]);
        sae.process_commit(&peer_commit).unwrap();
        assert_eq!(sae.kck().unwrap(), kck);
        assert_eq!(sae.pmk().unwrap(), (pmk, pmkid));
    }

    #[test]
    fn annex_j10_hash_to_element() {
        let a: [u8; 6] = [0x00, 0x09, 0x5b, 0x66, 0xec, 0x1e];
        let b: [u8; 6] = [0x00, 0x0b, 0x6b, 0xd9, 0x02, 0x46];
        let pt = pt(b"byteme", b"mekmitasdigoat", Some(b"psk4internet"));
        let pwe = pwe_from_pt(&pt, &a, &b);
        let want: [u8; 64] = hex(
            "c93049b9e64000f848201649e999f2b5c22dea69b5632c9df4d633b8aa1f6c1e\
             73634e94b53d82e7383a8d258199d9dc1a5ee8269d060382ccbf33e614ff59a0",
        );
        assert_eq!(pwe.to_bytes(), want);
    }

    /// Two stations with the same password agree; a wrong password fails
    /// the confirm; tokens and H2E frames are laid out as hostapd's.
    #[test]
    fn exchange_both_ways() {
        let mut n = 7u8;
        let mut rnd = || {
            n = n.wrapping_mul(31).wrapping_add(17);
            let mut r = [n; 32];
            r[0] = 0x11;
            r[31] = n;
            r
        };
        for h2e in [false, true] {
            let pwe_of = |pw: &[u8]| {
                if h2e {
                    pwe_from_pt(&pt(b"Yard", pw, None), &ADDR1, &ADDR2)
                } else {
                    pwe_hunting_and_pecking(pw, &ADDR2, &ADDR1).unwrap()
                }
            };
            let mut sta = Sae::new(&pwe_of(b"secret-pass"), h2e, &mut rnd).unwrap();
            let mut ap = Sae::new(&pwe_of(b"secret-pass"), h2e, &mut rnd).unwrap();
            let mut bad = Sae::new(&pwe_of(b"other-pass!"), h2e, &mut rnd).unwrap();
            let (mut cs, mut ca) = (
                heapless::Vec::<u8, 160>::new(),
                heapless::Vec::<u8, 160>::new(),
            );
            sta.write_commit(Some(&[0xAB; 32]), &mut cs).unwrap();
            ap.write_commit(None, &mut ca).unwrap();
            assert_eq!(cs.len(), COMMIT_LEN + 32 + if h2e { 3 } else { 0 });
            // The token sits after the group (H&P) or in a container (H2E),
            // as in the AP's status-76 frame.
            let req = if h2e {
                [&cs[..2], &cs[COMMIT_LEN..]].concat()
            } else {
                cs[..2 + 32].to_vec()
            };
            assert_eq!(token_request(&req, h2e), Some(&[0xAB; 32][..]));
            let peer = if h2e {
                &cs[..COMMIT_LEN]
            } else {
                &[&cs[..2], &cs[34..]].concat()[..]
            };
            ap.process_commit(peer).unwrap();
            sta.process_commit(&ca).unwrap();
            assert_eq!(sta.pmk(), ap.pmk());
            ap.check_confirm(&sta.write_confirm().unwrap()).unwrap();
            sta.check_confirm(&ap.write_confirm().unwrap()).unwrap();
            bad.process_commit(&ca).unwrap();
            assert_eq!(
                ap.check_confirm(&bad.write_confirm().unwrap()),
                Err(SaeError::Confirm)
            );
            // Reflection and foreign groups.
            assert_eq!(ap.process_commit(&ca), Err(SaeError::Reflection));
            let mut g20 = ca.clone();
            g20[0] = 20;
            assert_eq!(ap.process_commit(&g20), Err(SaeError::Group(20)));
        }
    }

    #[test]
    fn h2e_advertisement() {
        assert_eq!(ap_h2e(Some(&[0x20]), &[0x82, 0x84]), (true, false));
        assert_eq!(ap_h2e(None, &[0x82, 0xFB]), (true, true));
        assert_eq!(ap_h2e(Some(&[0x00]), &[0x82]), (false, false));
    }
}
