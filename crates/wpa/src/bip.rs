//! BIP-CMAC-128 (IEEE 802.11-2020 §12.5.4): integrity of group-addressed
//! robust management frames (broadcast deauthentication / disassociation)
//! with the IGTK. The MIC is in the Management MIC element (MME, ID 76),
//! the last element of the body: key ID (2), IPN (6), MIC (8).

use crate::crypto::aes_cmac;

/// MME element ID.
pub const MME_ID: u8 = 76;
/// MME body length.
pub const MME_LEN: usize = 16;

/// Why a BIP check or signature failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BipError {
    /// No MME at the end of the frame.
    NoMme,
    /// MIC mismatch.
    Mic,
    /// Output buffer too small.
    Buffer,
}

/// AAD: frame control with retry, power management and more data cleared,
/// then A1, A2, A3.
fn aad(f: &[u8]) -> [u8; 20] {
    let mut a = [0u8; 20];
    a[0] = f[0];
    a[1] = f[1] & !0x38;
    a[2..20].copy_from_slice(&f[4..22]);
    a
}

fn mic(igtk: &[u8; 16], f: &[u8]) -> [u8; 8] {
    // AAD ‖ body with the MIC field zeroed; at most a management frame.
    let mut m = [0u8; 20 + 2304];
    let body = &f[24..];
    let n = 20 + body.len();
    m[..20].copy_from_slice(&aad(f));
    m[20..n].copy_from_slice(body);
    m[n - 8..n].fill(0);
    let full = aes_cmac(igtk, &m[..n]);
    let mut t = [0u8; 8];
    t.copy_from_slice(&full[..8]);
    t
}

/// Verify the MME of a management frame. Returns `(key ID, IPN)`; the
/// caller checks the key ID and that the IPN increased.
///
/// # Errors
/// [`BipError`].
pub fn verify(igtk: &[u8; 16], f: &[u8]) -> Result<(u16, u64), BipError> {
    if f.len() < 24 + 2 + MME_LEN || f.len() > 24 + 2304 {
        return Err(BipError::NoMme);
    }
    let e = &f[f.len() - 2 - MME_LEN..];
    if e[0] != MME_ID || usize::from(e[1]) != MME_LEN {
        return Err(BipError::NoMme);
    }
    let key_id = u16::from_le_bytes([e[2], e[3]]);
    let ipn = u64::from_le_bytes([e[4], e[5], e[6], e[7], e[8], e[9], 0, 0]);
    let want = mic(igtk, f);
    let diff = want
        .iter()
        .zip(&e[10..18])
        .fold(0u8, |d, (a, b)| d | (a ^ b));
    if diff != 0 {
        return Err(BipError::Mic);
    }
    Ok((key_id, ipn))
}

/// Append an MME to `frame` (AP side and tests). Returns the length.
///
/// # Errors
/// Buffer too small.
pub fn sign(
    igtk: &[u8; 16],
    key_id: u16,
    ipn: u64,
    frame: &[u8],
    out: &mut [u8],
) -> Result<usize, BipError> {
    let n = frame.len() + 2 + MME_LEN;
    let o = out.get_mut(..n).ok_or(BipError::Buffer)?;
    o[..frame.len()].copy_from_slice(frame);
    let e = &mut o[frame.len()..];
    e[0] = MME_ID;
    e[1] = 16; // MME_LEN
    e[2..4].copy_from_slice(&key_id.to_le_bytes());
    e[4..10].copy_from_slice(&ipn.to_le_bytes()[..6]);
    e[10..18].fill(0);
    let t = mic(igtk, o);
    o[n - 8..].copy_from_slice(&t);
    Ok(n)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test vectors")]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_and_aad_masking() {
        let igtk = [0x4Bu8; 16];
        let mut deauth = vec![0xC0, 0x08, 0, 0];
        deauth.extend([0xFF; 6]);
        deauth.extend([2; 6]);
        deauth.extend([2; 6]);
        deauth.extend([0x20, 0]);
        deauth.extend([7, 0]);
        let mut out = [0u8; 64];
        let n = sign(&igtk, 4, 9, &deauth, &mut out).unwrap();
        assert_eq!(verify(&igtk, &out[..n]), Ok((4, 9)));
        // Retry bit is outside the MIC (masked in the AAD).
        let mut retried = out[..n].to_vec();
        retried[1] ^= 0x08;
        assert_eq!(verify(&igtk, &retried), Ok((4, 9)));
        // The reason code is covered.
        let mut forged = out[..n].to_vec();
        forged[24] = 1;
        assert_eq!(verify(&igtk, &forged), Err(BipError::Mic));
        assert_eq!(verify(&igtk, &deauth), Err(BipError::NoMme));
    }
}
