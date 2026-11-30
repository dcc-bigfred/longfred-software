//! Primitives for WPA2-PSK (IEEE 802.11-2020 §12.7).

use aes_kw::KekAes128;
use hmac::{Hmac, Mac};
use sha1::Sha1;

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
    prf_sha1(pmk, b"Pairwise key expansion", &data, &mut out);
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
