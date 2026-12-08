//! Primitives for WPA2-PSK (IEEE 802.11-2020 §12.7): AKM 2 (PRF-SHA1,
//! HMAC-SHA1 MIC) and AKM 4/6 (KDF-SHA256, AES-128-CMAC MIC).

use aes::Aes128;
use aes::cipher::{BlockEncrypt, generic_array::GenericArray};
use aes_kw::KekAes128;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::Sha256;

/// PMK length (PBKDF2 output).
pub const PMK_LEN: usize = 32;
/// Key confirmation key length (AKM 2).
pub const KCK_LEN: usize = 16;
/// Key encryption key length (AKM 2).
pub const KEK_LEN: usize = 16;
/// Temporal key length (CCMP-128).
pub const TK_LEN: usize = 16;
/// MIC length for AKM 2 (HMAC-SHA1-128).
pub const MIC_LEN: usize = 16;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

/// Crypto failure (wrong key / corrupt frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoError {
    /// AES key unwrap integrity check failed or bad length.
    Unwrap,
    /// Output buffer too small.
    Buffer,
}

/// PMK = PBKDF2-HMAC-SHA1(passphrase, SSID, 4096, 32) (§J.4).
///
/// ~16 000 SHA-1 compressions: seconds on an MCU, so callers cache the result
/// (`TAG_PMK_CACHE`).
#[must_use]
pub fn pmk_from_passphrase(passphrase: &[u8], ssid: &[u8]) -> [u8; PMK_LEN] {
    let mut pmk = [0u8; PMK_LEN];
    pbkdf2::pbkdf2_hmac::<Sha1>(passphrase, ssid, 4096, &mut pmk);
    pmk
}

/// A WPA2 credential of exactly 64 hexadecimal digits is the PSK itself
/// (§J.4.1, `wpa_supplicant` `psk=`): no PBKDF2. `None` for anything else
/// (a passphrase of 8..=63 characters).
#[must_use]
pub fn psk_from_hex(credential: &[u8]) -> Option<[u8; PMK_LEN]> {
    if credential.len() != 2 * PMK_LEN {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut psk = [0u8; PMK_LEN];
    for (out, pair) in psk.iter_mut().zip(credential.chunks_exact(2)) {
        *out = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(psk)
}

/// [`pmk_from_passphrase`] in steps, so a cooperative executor can keep
/// running other tasks (thousands of HMACs take seconds on the MCU):
/// call [`PmkJob::step`] until it returns `true`, then [`PmkJob::pmk`].
pub struct PmkJob {
    key: HmacSha1,
    /// Current output block (1 or 2) and iteration.
    block: u32,
    iter: u32,
    u: [u8; 20],
    t: [u8; 20],
    out: [u8; 40],
}

impl PmkJob {
    const ITERATIONS: u32 = 4096;

    /// `None` for an empty passphrase (HMAC accepts any key length).
    #[must_use]
    pub fn new(passphrase: &[u8], ssid: &[u8]) -> Option<Self> {
        let key = HmacSha1::new_from_slice(passphrase).ok()?;
        let mut job = Self {
            key,
            block: 1,
            iter: 0,
            u: [0; 20],
            t: [0; 20],
            out: [0; 40],
        };
        job.start_block(ssid);
        Some(job)
    }

    fn start_block(&mut self, ssid: &[u8]) {
        let mut m = self.key.clone();
        m.update(ssid);
        m.update(&self.block.to_be_bytes());
        self.u.copy_from_slice(&m.finalize().into_bytes());
        self.t = self.u;
        self.iter = 1;
    }

    /// Run up to `n` iterations; `true` when the PMK is ready. `ssid` must be
    /// the same as in [`PmkJob::new`].
    pub fn step(&mut self, ssid: &[u8], n: u32) -> bool {
        for _ in 0..n {
            if self.block > 2 {
                return true;
            }
            if self.iter < Self::ITERATIONS {
                let mut m = self.key.clone();
                m.update(&self.u);
                self.u.copy_from_slice(&m.finalize().into_bytes());
                for (t, u) in self.t.iter_mut().zip(self.u) {
                    *t ^= u;
                }
                self.iter += 1;
            } else {
                let at = (self.block as usize - 1) * 20;
                self.out[at..at + 20].copy_from_slice(&self.t);
                self.block += 1;
                if self.block <= 2 {
                    self.start_block(ssid);
                }
            }
        }
        self.block > 2
    }

    /// The PMK (valid after [`PmkJob::step`] returned `true`).
    #[must_use]
    pub fn pmk(&self) -> [u8; PMK_LEN] {
        let mut p = [0u8; PMK_LEN];
        p.copy_from_slice(&self.out[..PMK_LEN]);
        p
    }
}

/// PRF-n with HMAC-SHA1 (§12.7.1.2): `HMAC(K, label || 0 || data || i)`.
pub fn prf_sha1(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    let mut i: u8 = 0;
    let mut pos = 0;
    while pos < out.len() {
        // HMAC accepts keys of any length.
        let Ok(mut mac) = HmacSha1::new_from_slice(key) else {
            return;
        };
        mac.update(label);
        mac.update(&[0]);
        mac.update(data);
        mac.update(&[i]);
        let block = mac.finalize().into_bytes();
        let n = (out.len() - pos).min(block.len());
        out[pos..pos + n].copy_from_slice(&block[..n]);
        pos += n;
        i = i.wrapping_add(1);
    }
}

/// EAPOL-Key MIC for key descriptor version 2: HMAC-SHA1 truncated to 128 bits.
#[must_use]
pub fn mic_hmac_sha1(kck: &[u8], frame: &[u8]) -> [u8; MIC_LEN] {
    let mut mic = [0u8; MIC_LEN];
    if let Ok(mut mac) = HmacSha1::new_from_slice(kck) {
        mac.update(frame);
        let full = mac.finalize().into_bytes();
        mic.copy_from_slice(&full[..MIC_LEN]);
    }
    mic
}

/// KDF-Hash-Length with HMAC-SHA256 (§12.7.1.7.2):
/// `HMAC(K, i || label || context || Length)`, `i` from 1, both 16-bit LE,
/// `Length` = `out.len()` in bits.
pub fn kdf_sha256(key: &[u8], label: &[u8], context: &[u8], out: &mut [u8]) {
    let bits = u16::try_from(out.len() * 8).unwrap_or(u16::MAX);
    let mut i: u16 = 1;
    let mut pos = 0;
    while pos < out.len() {
        let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
            return;
        };
        mac.update(&i.to_le_bytes());
        mac.update(label);
        mac.update(context);
        mac.update(&bits.to_le_bytes());
        let block = mac.finalize().into_bytes();
        let n = (out.len() - pos).min(block.len());
        out[pos..pos + n].copy_from_slice(&block[..n]);
        pos += n;
        i = i.wrapping_add(1);
    }
}

fn dbl(b: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut carry = 0u8;
    for i in (0..16).rev() {
        out[i] = (b[i] << 1) | carry;
        carry = b[i] >> 7;
    }
    if carry != 0 {
        out[15] ^= 0x87;
    }
    out
}

/// `a == b` in time independent of where they differ (MIC checks).
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// AES-128-CMAC (RFC 4493).
#[must_use]
pub fn aes_cmac(key: &[u8; 16], msg: &[u8]) -> [u8; 16] {
    let aes = <Aes128 as aes::cipher::KeyInit>::new(GenericArray::from_slice(key));
    let enc = |b: &[u8; 16]| -> [u8; 16] {
        let mut blk = GenericArray::clone_from_slice(b);
        aes.encrypt_block(&mut blk);
        blk.into()
    };
    let l = enc(&[0; 16]);
    let k1 = dbl(&l);
    let k2 = dbl(&k1);
    let n = msg.len().div_ceil(16).max(1);
    let mut x = [0u8; 16];
    for (i, chunk) in msg.chunks(16).enumerate().take(n - 1) {
        let _ = i;
        for (xb, mb) in x.iter_mut().zip(chunk) {
            *xb ^= mb;
        }
        x = enc(&x);
    }
    let last = &msg[(n - 1) * 16..];
    let mut m = [0u8; 16];
    if last.len() == 16 {
        for j in 0..16 {
            m[j] = last[j] ^ k1[j];
        }
    } else {
        m[..last.len()].copy_from_slice(last);
        m[last.len()] = 0x80;
        for j in 0..16 {
            m[j] ^= k2[j];
        }
    }
    for j in 0..16 {
        x[j] ^= m[j];
    }
    enc(&x)
}

/// EAPOL-Key MIC for key descriptor version 3 (AKM 4, 6): AES-128-CMAC.
#[must_use]
pub fn mic_cmac(kck: &[u8], frame: &[u8]) -> [u8; MIC_LEN] {
    let mut k = [0u8; 16];
    if kck.len() == 16 {
        k.copy_from_slice(kck);
    }
    aes_cmac(&k, frame)
}

/// AES key wrap (RFC 3394) of `data` (multiple of 8 bytes) into `out`
/// (`data.len() + 8`).
///
/// # Errors
/// Bad lengths.
pub fn aes_wrap(kek: &[u8; KEK_LEN], data: &[u8], out: &mut [u8]) -> Result<(), CryptoError> {
    KekAes128::from(*kek)
        .wrap(data, out)
        .map_err(|_| CryptoError::Buffer)
}

/// AES key unwrap (RFC 3394) of `data` into `out` (`data.len() - 8`).
///
/// # Errors
/// Integrity check failed (wrong KEK / corrupt frame) or bad lengths.
pub fn aes_unwrap(kek: &[u8; KEK_LEN], data: &[u8], out: &mut [u8]) -> Result<(), CryptoError> {
    KekAes128::from(*kek)
        .unwrap(data, out)
        .map_err(|_| CryptoError::Unwrap)
}

/// Pairwise transient key for AKM 2 + CCMP (48 bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct Ptk {
    /// Signs EAPOL-Key frames.
    pub kck: [u8; KCK_LEN],
    /// Wraps key data (GTK).
    pub kek: [u8; KEK_LEN],
    /// CCMP key installed in the radio.
    pub tk: [u8; TK_LEN],
}

impl core::fmt::Debug for Ptk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Ptk(..)")
    }
}

/// PTK = PRF-384(PMK, "Pairwise key expansion", min(AA,SPA) || max(AA,SPA) ||
/// min(ANonce,SNonce) || max(ANonce,SNonce)) (§12.7.1.3).
#[must_use]
pub fn derive_ptk(
    pmk: &[u8; PMK_LEN],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> Ptk {
    derive_ptk_with(pmk, aa, spa, anonce, snonce, false)
}

/// As [`derive_ptk`]; `sha256` = KDF-SHA256-384 (AKM 00-0F-AC:6, §12.7.1.7.2).
#[must_use]
pub fn derive_ptk_with(
    pmk: &[u8; PMK_LEN],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
    sha256: bool,
) -> Ptk {
    let mut data = [0u8; 6 + 6 + 32 + 32];
    let (a1, a2) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (n1, n2) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    data[..6].copy_from_slice(a1);
    data[6..12].copy_from_slice(a2);
    data[12..44].copy_from_slice(n1);
    data[44..].copy_from_slice(n2);
    let mut out = [0u8; KCK_LEN + KEK_LEN + TK_LEN];
    if sha256 {
        kdf_sha256(pmk, b"Pairwise key expansion", &data, &mut out);
    } else {
        prf_sha1(pmk, b"Pairwise key expansion", &data, &mut out);
    }
    let mut ptk = Ptk {
        kck: [0; KCK_LEN],
        kek: [0; KEK_LEN],
        tk: [0; TK_LEN],
    };
    ptk.kck.copy_from_slice(&out[..16]);
    ptk.kek.copy_from_slice(&out[16..32]);
    ptk.tk.copy_from_slice(&out[32..48]);
    ptk
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> std::vec::Vec<u8> {
        let s: std::string::String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(0))
            .collect()
    }

    /// S7: 64 hex digits are the PSK (either case); 63, 65 or a non-hex
    /// character are a passphrase.
    #[test]
    fn hex_credential_is_the_psk() {
        let s = "0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721AF";
        let psk = psk_from_hex(s.as_bytes()).unwrap_or_default();
        assert_eq!(psk.to_vec(), hex(s));
        assert!(psk_from_hex(&s.as_bytes()[..63]).is_none());
        assert!(psk_from_hex(format!("{s}0").as_bytes()).is_none());
        let bad = s.replace('A', "g");
        assert!(psk_from_hex(bad.as_bytes()).is_none());
        assert!(psk_from_hex(b"password").is_none());
    }

    /// RFC 4493 §4 test vectors.
    #[test]
    fn aes_cmac_rfc4493() {
        let k: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap_or([0; 16]);
        let m = hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        );
        assert_eq!(
            aes_cmac(&k, &[]).to_vec(),
            hex("bb1d6929e95937287fa37d129b756746")
        );
        assert_eq!(
            aes_cmac(&k, &m[..16]).to_vec(),
            hex("070a16b46b4d4144f79bdd9dd04a287c")
        );
        assert_eq!(
            aes_cmac(&k, &m[..40]).to_vec(),
            hex("dfa66747de9ae63030ca32611497c827")
        );
        assert_eq!(
            aes_cmac(&k, &m).to_vec(),
            hex("51f0bebf7e3b9d92fc49741779363cfe")
        );
    }

    /// KDF-SHA256-384 against an independent computation (Python `hmac`).
    #[test]
    fn ptk_kdf_sha256() {
        let ptk = derive_ptk_with(
            &[0x0F; 32],
            &[2, 0, 0, 0, 0, 1],
            &[2, 0, 0, 0, 0, 2],
            &[0x22; 32],
            &[0x11; 32],
            true,
        );
        let want = hex(
            "b3bbb862abf865bd3c7595339e3fc60b3c13d8c545bc6b7e35521f6ac838384a\
             d4780caf38329dca56c375d2933d116f",
        );
        assert_eq!(ptk.kck.to_vec(), want[..16].to_vec());
        assert_eq!(ptk.kek.to_vec(), want[16..32].to_vec());
        assert_eq!(ptk.tk.to_vec(), want[32..].to_vec());
    }

    /// IEEE 802.11 Annex J.4.2 (PSK mapping) test vectors.
    #[test]
    fn pmk_vectors() {
        assert_eq!(
            pmk_from_passphrase(b"password", b"IEEE").to_vec(),
            hex("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e")
        );
        assert_eq!(
            pmk_from_passphrase(b"ThisIsAPassword", b"ThisIsASSID").to_vec(),
            hex("0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af")
        );
    }

    /// IEEE 802.11 Annex J.3 PRF test vector (HMAC-SHA1, "prefix", "Hi There").
    #[test]
    fn incremental_pmk_matches() {
        for (pw, ssid) in [
            (&b"password"[..], &b"IEEE"[..]),
            (b"ThisIsAPassword", b"ThisIsASSID"),
        ] {
            let mut job = PmkJob::new(pw, ssid).unwrap_or_else(|| unreachable!());
            let mut steps = 0;
            while !job.step(ssid, 100) {
                steps += 1;
            }
            assert!(steps > 70, "really incremental");
            assert_eq!(job.pmk(), pmk_from_passphrase(pw, ssid));
        }
    }

    #[test]
    fn prf_vector() {
        let key = [0x0b; 20];
        let mut out = [0u8; 64];
        prf_sha1(&key, b"prefix", b"Hi There", &mut out);
        assert_eq!(
            out.to_vec(),
            hex(
                "bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606e17d8da35402ffee\
                 75df78c3d31e0f889f012120c0862beb67753e7439ae242edb8373698356cf5a"
            )
        );
    }

    /// RFC 3394 §4.1 (128-bit KEK, 128-bit key data).
    #[test]
    fn aes_kw_vector() {
        let kek: [u8; 16] = hex("000102030405060708090A0B0C0D0E0F")
            .try_into()
            .unwrap_or([0; 16]);
        let data = hex("00112233445566778899AABBCCDDEEFF");
        let mut wrapped = [0u8; 24];
        assert!(aes_wrap(&kek, &data, &mut wrapped).is_ok());
        assert_eq!(
            wrapped.to_vec(),
            hex("1FA68B0A8112B447AEF34BD8FB5A7B829D3E862371D2CFE5")
        );
        let mut back = [0u8; 16];
        assert!(aes_unwrap(&kek, &wrapped, &mut back).is_ok());
        assert_eq!(back.to_vec(), data);
        wrapped[3] ^= 1;
        assert_eq!(
            aes_unwrap(&kek, &wrapped, &mut back),
            Err(CryptoError::Unwrap)
        );
    }

    #[test]
    fn ptk_is_symmetric_in_roles() {
        let pmk = [7u8; 32];
        let a = derive_ptk(&pmk, &[1; 6], &[2; 6], &[3; 32], &[4; 32]);
        let b = derive_ptk(&pmk, &[2; 6], &[1; 6], &[4; 32], &[3; 32]);
        assert_eq!(a, b);
    }
}
