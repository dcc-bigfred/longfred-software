//! EAPOL-Key frames (IEEE 802.1X + RSN key descriptor, §12.7.2).
//!
//! Layout (offsets from the start of the 802.1X header):
//! `0 ver, 1 type=3, 2..4 body len, 4 desc=2, 5..7 key info, 7..9 key len,
//! 9..17 replay, 17..49 nonce, 49..65 IV, 65..73 RSC, 73..81 reserved,
//! 81..97 MIC, 97..99 key data len, 99.. key data`.

use crate::crypto::{MIC_LEN, mic_cmac, mic_hmac_sha1};

/// 802.1X version used when sending (802.1X-2004).
pub const EAPOL_VERSION: u8 = 2;
/// 802.1X packet type EAPOL-Key.
pub const EAPOL_KEY: u8 = 3;
/// Key descriptor type RSN.
pub const DESC_RSN: u8 = 2;

const HDR: usize = 4;
const RSC_OFFSET: usize = 65;
const MIC_OFFSET: usize = 81;
const KEY_DATA_OFFSET: usize = 99;

/// Key information bits.
pub mod info {
    /// Descriptor version 2: HMAC-SHA1 MIC, AES key wrap.
    pub const VER_HMAC_SHA1_AES: u16 = 0x0002;
    /// Descriptor version 3: AES-128-CMAC MIC, AES key wrap (AKM 4, 6).
    pub const VER_AES_CMAC: u16 = 0x0003;
    /// Descriptor version field.
    pub const VER_MASK: u16 = 0x0007;
    /// Key type: pairwise (else group).
    pub const PAIRWISE: u16 = 0x0008;
    /// Install the key.
    pub const INSTALL: u16 = 0x0040;
    /// Authenticator expects a reply.
    pub const ACK: u16 = 0x0080;
    /// Frame carries a MIC.
    pub const MIC: u16 = 0x0100;
    /// Keys installed.
    pub const SECURE: u16 = 0x0200;
    /// MIC failure report.
    pub const ERROR: u16 = 0x0400;
    /// Request from the supplicant.
    pub const REQUEST: u16 = 0x0800;
    /// Key data is AES-wrapped.
    pub const ENC_DATA: u16 = 0x1000;
}

/// Largest frame handled (key data up to 128 bytes is plenty for RSNE + GTK).
pub const MAX_FRAME: usize = KEY_DATA_OFFSET + 320;
/// Frame buffer.
pub type Frame = heapless::Vec<u8, MAX_FRAME>;

/// Parsed EAPOL-Key frame (borrows the input).
#[derive(Clone, Copy, Debug)]
pub struct KeyFrame<'a> {
    /// Key information bits ([`info`]).
    pub info: u16,
    /// Pairwise cipher key length (16 for CCMP in messages 1 and 3).
    pub key_len: u16,
    /// Replay counter.
    pub replay: u64,
    /// `ANonce` / `SNonce`.
    pub nonce: &'a [u8; 32],
    /// Key RSC: last packet number of the group key sent with it
    /// (message 3, group message 1; little-endian on the wire).
    pub rsc: u64,
    /// Received MIC.
    pub mic: &'a [u8; MIC_LEN],
    /// Key data (possibly AES-wrapped).
    pub key_data: &'a [u8],
}

impl KeyFrame<'_> {
    /// All of `bits` are set.
    #[must_use]
    pub const fn has(&self, bits: u16) -> bool {
        self.info & bits == bits
    }
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

/// Parse an EAPOL-Key frame with an RSN key descriptor.
#[must_use]
pub fn parse(frame: &[u8]) -> Option<KeyFrame<'_>> {
    if frame.len() < KEY_DATA_OFFSET || frame[1] != EAPOL_KEY || frame[4] != DESC_RSN {
        return None;
    }
    let body_len = usize::from(be16(&frame[2..4]));
    let frame = frame.get(..HDR + body_len)?;
    let kd_len = usize::from(be16(&frame[97..99]));
    let key_data = frame.get(KEY_DATA_OFFSET..KEY_DATA_OFFSET + kd_len)?;
    let mut replay = [0u8; 8];
    replay.copy_from_slice(&frame[9..17]);
    let mut rsc = [0u8; 8];
    rsc.copy_from_slice(&frame[RSC_OFFSET..RSC_OFFSET + 8]);
    Some(KeyFrame {
        info: be16(&frame[5..7]),
        key_len: be16(&frame[7..9]),
        replay: u64::from_be_bytes(replay),
        nonce: frame[17..49].try_into().ok()?,
        rsc: u64::from_le_bytes(rsc),
        mic: frame[81..97].try_into().ok()?,
        key_data,
    })
}

/// Build a frame with a zero MIC (see [`sign`]).
pub fn build(
    out: &mut Frame,
    key_info: u16,
    key_len: u16,
    replay: u64,
    nonce: &[u8; 32],
    key_data: &[u8],
) -> Option<()> {
    out.clear();
    let body = u16::try_from(KEY_DATA_OFFSET - HDR + key_data.len()).ok()?;
    let kd_len = u16::try_from(key_data.len()).ok()?;
    out.extend_from_slice(&[EAPOL_VERSION, EAPOL_KEY]).ok()?;
    out.extend_from_slice(&body.to_be_bytes()).ok()?;
    out.push(DESC_RSN).ok()?;
    out.extend_from_slice(&key_info.to_be_bytes()).ok()?;
    out.extend_from_slice(&key_len.to_be_bytes()).ok()?;
    out.extend_from_slice(&replay.to_be_bytes()).ok()?;
    out.extend_from_slice(nonce).ok()?;
    // IV, RSC, reserved, MIC.
    out.extend_from_slice(&[0u8; 16 + 8 + 8 + MIC_LEN]).ok()?;
    out.extend_from_slice(&kd_len.to_be_bytes()).ok()?;
    out.extend_from_slice(key_data).ok()?;
    Some(())
}

/// Set the Key RSC of a built frame (before [`sign`]).
pub fn set_rsc(frame: &mut [u8], rsc: u64) {
    if let Some(f) = frame.get_mut(RSC_OFFSET..RSC_OFFSET + 8) {
        f.copy_from_slice(&rsc.to_le_bytes());
    }
}

/// MIC by the descriptor version in the frame's key information (the caller
/// checks the version against the negotiated AKM): HMAC-SHA1 for version 2,
/// AES-CMAC for 3 and for the AKM-defined 0 of SAE / FT-SAE.
fn mic_for(frame: &[u8], kck: &[u8]) -> [u8; MIC_LEN] {
    if u16::from_be_bytes([frame[5], frame[6]]) & info::VER_MASK == info::VER_HMAC_SHA1_AES {
        mic_hmac_sha1(kck, frame)
    } else {
        mic_cmac(kck, frame)
    }
}

/// Compute and insert the MIC (frame built with a zero MIC).
pub fn sign(frame: &mut [u8], kck: &[u8]) {
    if frame.len() < KEY_DATA_OFFSET {
        return;
    }
    frame[MIC_OFFSET..MIC_OFFSET + MIC_LEN].fill(0);
    let mic = mic_for(frame, kck);
    frame[MIC_OFFSET..MIC_OFFSET + MIC_LEN].copy_from_slice(&mic);
}

/// Check the MIC of a received frame (constant time compare).
#[must_use]
pub fn verify(frame: &[u8], kck: &[u8]) -> bool {
    let Some(len) = frame
        .get(2..4)
        .map(|b| HDR + usize::from(be16(b)))
        .filter(|&l| l >= KEY_DATA_OFFSET && l <= frame.len() && l <= MAX_FRAME)
    else {
        return false;
    };
    let mut copy = [0u8; MAX_FRAME];
    copy[..len].copy_from_slice(&frame[..len]);
    copy[MIC_OFFSET..MIC_OFFSET + MIC_LEN].fill(0);
    let expected = mic_for(&copy[..len], kck);
    let got = &frame[MIC_OFFSET..MIC_OFFSET + MIC_LEN];
    expected
        .iter()
        .zip(got)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_parse_sign_verify() {
        let mut f = Frame::new();
        let nonce = [5u8; 32];
        let info = info::VER_HMAC_SHA1_AES | info::PAIRWISE | info::MIC;
        assert!(build(&mut f, info, 0, 7, &nonce, &[0x30, 0x02, 1, 0]).is_some());
        let kck = [9u8; 16];
        sign(&mut f, &kck);
        assert!(verify(&f, &kck));
        assert!(!verify(&f, &[8u8; 16]));
        let k = parse(&f).expect("parse");
        assert_eq!(k.info, info);
        assert_eq!(k.replay, 7);
        assert_eq!(k.nonce, &nonce);
        assert_eq!(k.key_data, &[0x30, 0x02, 1, 0]);
        let mut tampered = f.clone();
        tampered[20] ^= 1;
        assert!(!verify(&tampered, &kck));
    }

    #[test]
    fn rejects_short_or_foreign_frames() {
        assert!(parse(&[2, 3, 0, 0]).is_none());
        let mut f = Frame::new();
        assert!(build(&mut f, 0, 0, 0, &[0; 32], &[]).is_some());
        f[4] = 254; // WPA1 descriptor
        assert!(parse(&f).is_none());
        assert!(!verify(&[0u8; 10], &[0; 16]));
    }
}
