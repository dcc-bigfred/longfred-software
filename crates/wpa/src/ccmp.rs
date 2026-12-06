//! CCMP-128 (IEEE 802.11-2020 §12.5.3) in software, for what a `SoftMAC`
//! host does itself (mac80211 with `IEEE80211_KEY_FLAG_SW_MGMT_TX`):
//! protected management frames out, and frames the hardware left
//! encrypted. Also the CCMP header (`GENERATE_IV`) for frames the hardware
//! encrypts. No I/O, no allocation.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

/// CCMP header length.
pub const HDR_LEN: usize = 8;
/// MIC length (CCM M = 8).
pub const MIC_LEN: usize = 8;

/// Why a frame could not be decrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcmpError {
    /// Not a protected frame with a CCMP header, or too short.
    Format,
    /// MIC mismatch.
    Mic,
    /// Output buffer too small.
    Buffer,
}

/// MAC header length of a frame (3- or 4-address, `QoS`; no HT control field).
#[must_use]
pub fn header_len(f: &[u8]) -> Option<usize> {
    let (fc0, fc1) = (*f.first()?, *f.get(1)?);
    let mut n = 24;
    if fc0 & 0x0C == 0x08 {
        if fc1 & 0x03 == 0x03 {
            n += 6;
        }
        if fc0 & 0x80 != 0 {
            n += 2;
        }
    }
    (f.len() >= n).then_some(n)
}

/// `(PN, key ID)` of a protected frame's CCMP header.
#[must_use]
pub fn pn_of(f: &[u8]) -> Option<(u64, u8)> {
    let h = header_len(f)?;
    let c = f.get(h..h + HDR_LEN)?;
    if c[3] & 0x20 == 0 {
        return None;
    }
    let pn = u64::from_le_bytes([c[0], c[1], c[4], c[5], c[6], c[7], 0, 0]);
    Some((pn, c[3] >> 6))
}

/// CCMP header for `pn` / `key_id`.
#[must_use]
pub fn ccmp_header(pn: u64, key_id: u8) -> [u8; HDR_LEN] {
    let p = pn.to_le_bytes();
    [
        p[0],
        p[1],
        0,
        0x20 | (key_id & 3) << 6,
        p[2],
        p[3],
        p[4],
        p[5],
    ]
}

/// Nonce and AAD (§12.5.3.3.3–4) of a frame header `h` (protected bit set
/// or not; it is forced in the AAD).
fn nonce_aad(h: &[u8], pn: u64) -> ([u8; 13], [u8; 30], usize) {
    let (fc0, fc1) = (h[0], h[1]);
    let data = fc0 & 0x0C == 0x08;
    let mgmt = fc0 & 0x0C == 0x00;
    let qos = data && fc0 & 0x80 != 0;
    let a4 = data && fc1 & 0x03 == 0x03;
    let mut aad = [0u8; 30];
    // Subtype bits masked in data frames; retry, power management, more data
    // cleared; protected set; order cleared for QoS data.
    aad[0] = if data { fc0 & 0x8F } else { fc0 };
    aad[1] = (fc1 & 0xC7 | 0x40) & if qos { 0x7F } else { 0xFF };
    aad[2..20].copy_from_slice(&h[4..22]);
    aad[20] = h[22] & 0x0F;
    let mut n = 22;
    if a4 {
        aad[n..n + 6].copy_from_slice(&h[24..30]);
        n += 6;
    }
    let mut prio = 0;
    if qos {
        let qc = h[if a4 { 30 } else { 24 }];
        prio = qc & 0x0F;
        aad[n] = prio;
        n += 2;
    }
    let mut nonce = [0u8; 13];
    // Management bit (802.11w) for management frames.
    nonce[0] = prio | if mgmt { 0x10 } else { 0 };
    nonce[1..7].copy_from_slice(&h[10..16]);
    nonce[7..13].copy_from_slice(&pn.to_be_bytes()[2..]);
    (nonce, aad, n)
}

struct Ccm {
    aes: Aes128,
    nonce: [u8; 13],
}

impl Ccm {
    fn enc(&self, b: &mut [u8; 16]) {
        let mut blk = GenericArray::clone_from_slice(b);
        self.aes.encrypt_block(&mut blk);
        b.copy_from_slice(&blk);
    }

    fn ctr(&self, i: u16) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[0] = 0x01;
        a[1..14].copy_from_slice(&self.nonce);
        a[14..].copy_from_slice(&i.to_be_bytes());
        self.enc(&mut a);
        a
    }

    fn crypt(&self, data: &mut [u8]) {
        for (i, c) in data.chunks_mut(16).enumerate() {
            let s = self.ctr(u16::try_from(i + 1).unwrap_or(0));
            for (b, k) in c.iter_mut().zip(s) {
                *b ^= k;
            }
        }
    }
}

/// CBC-MAC with the AAD tail and plaintext padded separately.
fn mac_split(ccm: &Ccm, aad: &[u8], pt: &[u8]) -> [u8; 16] {
    let mut x = [0u8; 16];
    x[0] = 0x59;
    x[1..14].copy_from_slice(&ccm.nonce);
    x[14..].copy_from_slice(&u16::try_from(pt.len()).unwrap_or(0).to_be_bytes());
    ccm.enc(&mut x);
    let mut a = [0u8; 48];
    a[..2].copy_from_slice(&u16::try_from(aad.len()).unwrap_or(0).to_be_bytes());
    a[2..2 + aad.len()].copy_from_slice(aad);
    let alen = (2 + aad.len()).div_ceil(16) * 16;
    for c in a[..alen].chunks(16).chain(pt.chunks(16)) {
        for (xb, b) in x.iter_mut().zip(c) {
            *xb ^= b;
        }
        ccm.enc(&mut x);
    }
    x
}

fn ccm(tk: &[u8; 16], nonce: [u8; 13]) -> Ccm {
    Ccm {
        aes: Aes128::new(GenericArray::from_slice(tk)),
        nonce,
    }
}

/// Encrypt a plaintext MPDU into `out`: header (protected bit set), CCMP
/// header, ciphertext, MIC. Returns the length.
#[must_use]
pub fn encrypt(tk: &[u8; 16], frame: &[u8], pn: u64, key_id: u8, out: &mut [u8]) -> Option<usize> {
    let hl = header_len(frame)?;
    let body = &frame[hl..];
    let n = hl + HDR_LEN + body.len() + MIC_LEN;
    let dst = out.get_mut(..n)?;
    dst[..hl].copy_from_slice(&frame[..hl]);
    dst[1] |= 0x40;
    dst[hl..hl + HDR_LEN].copy_from_slice(&ccmp_header(pn, key_id));
    let (nonce, aad, alen) = nonce_aad(&dst[..hl], pn);
    let c = ccm(tk, nonce);
    let t = mac_split(&c, &aad[..alen], body);
    let ct = &mut dst[hl + HDR_LEN..n - MIC_LEN];
    ct.copy_from_slice(body);
    c.crypt(ct);
    let s0 = c.ctr(0);
    for (i, m) in dst[n - MIC_LEN..].iter_mut().enumerate() {
        *m = t[i] ^ s0[i];
    }
    Some(n)
}

/// Decrypt a protected MPDU into `out`: header (protected bit cleared) and
/// plaintext. Returns `(length, PN, key ID)`; the caller checks replay.
///
/// # Errors
/// [`CcmpError`].
pub fn decrypt(tk: &[u8; 16], frame: &[u8], out: &mut [u8]) -> Result<(usize, u64, u8), CcmpError> {
    let hl = header_len(frame).ok_or(CcmpError::Format)?;
    if frame[1] & 0x40 == 0 || frame.len() < hl + HDR_LEN + MIC_LEN {
        return Err(CcmpError::Format);
    }
    let (pn, key_id) = pn_of(frame).ok_or(CcmpError::Format)?;
    let ct = &frame[hl + HDR_LEN..frame.len() - MIC_LEN];
    let n = hl + ct.len();
    let dst = out.get_mut(..n).ok_or(CcmpError::Buffer)?;
    dst[..hl].copy_from_slice(&frame[..hl]);
    let (nonce, aad, alen) = nonce_aad(&frame[..hl], pn);
    let c = ccm(tk, nonce);
    let pt = &mut dst[hl..];
    pt.copy_from_slice(ct);
    c.crypt(pt);
    let t = mac_split(&c, &aad[..alen], pt);
    let s0 = c.ctr(0);
    let mic = &frame[frame.len() - MIC_LEN..];
    let diff = (0..MIC_LEN).fold(0u8, |d, i| d | (t[i] ^ s0[i] ^ mic[i]));
    if diff != 0 {
        dst.fill(0);
        return Err(CcmpError::Mic);
    }
    dst[1] &= !0x40;
    Ok((n, pn, key_id))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test vectors")]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// IEEE 802.11 CCMP test MPDU (also reproduced with an independent
    /// AES-CCM implementation): data frame, retry bit set, PN 0xB5039776E70C.
    #[test]
    fn standard_vector() {
        let key: [u8; 16] = h("c97c1f67ce371185514a8a19f2bdd52f").try_into().unwrap();
        let mut plain = h("0848c32c0fd2e128a57c5030f1844408abaea5b8fcba8033");
        plain[1] &= !0x40;
        plain.extend(h("f8ba1a55d02f85ae967bb62fb6cda8eb7e78a050"));
        let want = h(
            "0848c32c0fd2e128a57c5030f1844408abaea5b8fcba80330ce70020769703b5\
             f3d0a2fe9a3dbf2342a643e43246e80c3c04d0197845ce0b16f97623",
        );
        let mut out = [0u8; 128];
        let n = encrypt(&key, &plain, 0xB503_9776_E70C, 0, &mut out).unwrap();
        assert_eq!(&out[..n], &want[..]);
        let mut back = [0u8; 128];
        let (m, pn, kid) = decrypt(&key, &want, &mut back).unwrap();
        assert_eq!((pn, kid), (0xB503_9776_E70C, 0));
        assert_eq!(&back[..m], &plain[..]);
        let mut bad = want.clone();
        bad[40] ^= 1;
        assert_eq!(decrypt(&key, &bad, &mut back), Err(CcmpError::Mic));
    }

    #[test]
    fn management_frame_round_trip() {
        let key = [7u8; 16];
        let mut deauth = vec![0xC0, 0, 0, 0];
        deauth.extend([1; 6]);
        deauth.extend([2; 6]);
        deauth.extend([1; 6]);
        deauth.extend([0x10, 0]);
        deauth.extend([3, 0]);
        let mut out = [0u8; 64];
        let n = encrypt(&key, &deauth, 5, 0, &mut out).unwrap();
        assert_eq!(n, deauth.len() + HDR_LEN + MIC_LEN);
        let mut back = [0u8; 64];
        let (m, pn, _) = decrypt(&key, &out[..n], &mut back).unwrap();
        assert_eq!((&back[..m], pn), (&deauth[..], 5));
    }
}
