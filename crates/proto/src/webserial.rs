//! USB0 CDC-ACM configuration protocol of `LongFred` v1b, spoken by the Web
//! Serial page `tools/webserial/index.html` (plan v1b §11.2, D24).
//!
//! **Frame:** `COBS(kind u8 | seq u16 LE | body | crc16 LE) 0x00`.
//! CRC-16/CCITT-FALSE (poly `0x1021`, init `0xFFFF`) over `kind | seq | body`.
//! Every request gets exactly one response with the same `seq` and
//! `kind | 0x80`; the response body starts with a [`Status`] byte.
//!
//! | kind | request body | response payload (after status) |
//! |---|---|---|
//! | `0x01` Hello | — | JSON [`Info`] |
//! | `0x02` `GetSettings` | — | JSON as `GET /api/v1/settings` |
//! | `0x03` `PutSettings` | JSON as `PUT /api/v1/settings` | — |
//! | `0x04` `RegenerateApPsk` | — | — |
//! | `0x05` `SetDisplay` | `rotate_180 u8` | — |
//! | `0x10` `BlobBegin` | `len u32, sha256[32], chip u8` | — (`chip` `0x40`: driver overlay, D36) |
//! | `0x11` `BlobData` | `offset u32, data[≤ 512]` | — |
//! | `0x12` `BlobCommit` | — | — (SHA-256 checked on the flash copy) |
//! | `0x13` `BlobStatus` | — | `state u8, len u32, received u32` |
//! | `0x20` `EnterIsp` | — | — (then ROM ISP over USB0) |
//! | `0x21` Reboot | — | — (then reset) |
//!
//! Integers are little-endian. The same layout is implemented in JavaScript
//! by the page; keep both in sync.

use serde::Serialize;

/// Protocol revision reported in [`Info`].
pub const PROTOCOL_VERSION: u8 = 1;
/// Largest request/response body (settings JSON is ≤ 1536 B).
pub const MAX_BODY: usize = 2048;
/// Largest [`Request::BlobData`] chunk.
pub const MAX_BLOB_CHUNK: usize = 512;
/// Header (kind + seq) and CRC around the body.
const OVERHEAD: usize = 1 + 2 + 2;
/// Largest decoded frame.
pub const MAX_RAW: usize = MAX_BODY + OVERHEAD;
/// Largest encoded frame including the `0x00` delimiter.
pub const MAX_ENCODED: usize = MAX_RAW + MAX_RAW / 254 + 2;
/// Response kind bit.
pub const RESPONSE: u8 = 0x80;

pub mod kind {
    pub const HELLO: u8 = 0x01;
    pub const GET_SETTINGS: u8 = 0x02;
    pub const PUT_SETTINGS: u8 = 0x03;
    pub const REGENERATE_AP_PSK: u8 = 0x04;
    pub const SET_DISPLAY: u8 = 0x05;
    pub const BLOB_BEGIN: u8 = 0x10;
    pub const BLOB_DATA: u8 = 0x11;
    pub const BLOB_COMMIT: u8 = 0x12;
    pub const BLOB_STATUS: u8 = 0x13;
    pub const ENTER_ISP: u8 = 0x20;
    pub const REBOOT: u8 = 0x21;
}

/// First byte of every response body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    /// Unknown kind or malformed body.
    BadRequest = 1,
    /// Another operation holds the resource (storage, flash).
    Busy = 2,
    /// Settings could not be persisted.
    StorageFailed = 3,
    /// Blob command out of order (data before begin, wrong offset, …).
    BlobState = 4,
    /// SHA-256 of the written blob does not match `BlobBegin`.
    BlobHash = 5,
    /// Not available on this board.
    Unsupported = 6,
    /// Flash erase/program/read error.
    FlashError = 7,
    /// Blob larger than the reserved area.
    TooLarge = 8,
    /// Settings JSON rejected (value does not fit).
    Invalid = 9,
}

/// Wi-Fi module firmware store state ([`Request::BlobStatus`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BlobState {
    /// Nothing valid stored.
    Empty = 0,
    /// Upload in progress.
    Receiving = 1,
    /// Upload complete and hash verified.
    Valid = 2,
}

/// Decoded request (body borrowed from the frame buffer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<'a> {
    Hello,
    GetSettings,
    PutSettings(&'a [u8]),
    RegenerateApPsk,
    SetDisplay {
        rotate_180: bool,
    },
    BlobBegin {
        len: u32,
        sha256: [u8; 32],
        chip: u8,
    },
    BlobData {
        offset: u32,
        data: &'a [u8],
    },
    BlobCommit,
    BlobStatus,
    EnterIsp,
    Reboot,
}

impl<'a> Request<'a> {
    /// Parse a request body.
    ///
    /// # Errors
    /// [`Status::BadRequest`] for an unknown kind or a malformed body.
    pub fn parse(kind: u8, body: &'a [u8]) -> Result<Self, Status> {
        let empty = |r: Self| {
            if body.is_empty() {
                Ok(r)
            } else {
                Err(Status::BadRequest)
            }
        };
        match kind {
            kind::HELLO => empty(Self::Hello),
            kind::GET_SETTINGS => empty(Self::GetSettings),
            kind::PUT_SETTINGS => Ok(Self::PutSettings(body)),
            kind::REGENERATE_AP_PSK => empty(Self::RegenerateApPsk),
            kind::SET_DISPLAY => match body {
                [r] if *r <= 1 => Ok(Self::SetDisplay {
                    rotate_180: *r == 1,
                }),
                _ => Err(Status::BadRequest),
            },
            kind::BLOB_BEGIN => {
                if body.len() != 4 + 32 + 1 {
                    return Err(Status::BadRequest);
                }
                let mut sha256 = [0u8; 32];
                sha256.copy_from_slice(&body[4..36]);
                Ok(Self::BlobBegin {
                    len: le_u32(body)?,
                    sha256,
                    chip: body[36],
                })
            }
            kind::BLOB_DATA => {
                let data = body.get(4..).ok_or(Status::BadRequest)?;
                if data.is_empty() || data.len() > MAX_BLOB_CHUNK {
                    return Err(Status::BadRequest);
                }
                Ok(Self::BlobData {
                    offset: le_u32(body)?,
                    data,
                })
            }
            kind::BLOB_COMMIT => empty(Self::BlobCommit),
            kind::BLOB_STATUS => empty(Self::BlobStatus),
            kind::ENTER_ISP => empty(Self::EnterIsp),
            kind::REBOOT => empty(Self::Reboot),
            _ => Err(Status::BadRequest),
        }
    }
}

fn le_u32(b: &[u8]) -> Result<u32, Status> {
    let a: [u8; 4] = b
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .ok_or(Status::BadRequest)?;
    Ok(u32::from_le_bytes(a))
}

/// `Hello` response payload.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Info<'a> {
    pub protocol: u8,
    pub variant: &'a str,
    pub firmware: &'a str,
    /// Firmware image (`longfred-v1b`, `-rtl`, `-ax`; plan v1b D33).
    pub image: &'a str,
    /// Wi-Fi drivers in the image, comma-separated.
    pub drivers: &'a str,
    pub device_id: u16,
    /// `"empty"`, `"receiving"` or `"valid"`.
    pub blob: &'a str,
    pub blob_len: u32,
    pub rotate_180: bool,
    /// Driver overlay of the image (D36): `"none"` (the image has none),
    /// `"missing"` (upload `<image>.ovl` with `BlobBegin` chip `0x40`) or
    /// `"valid"`.
    pub overlay: &'a str,
}

impl BlobState {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Receiving => "receiving",
            Self::Valid => "valid",
        }
    }
}

/// Serialize [`Info`] into `buf`.
///
/// # Errors
/// `buf` too small.
pub fn serialize_info(
    buf: &mut [u8],
    info: &Info<'_>,
) -> Result<usize, serde_json_core::ser::Error> {
    serde_json_core::to_slice(info, buf)
}

/// CRC-16/CCITT-FALSE.
#[must_use]
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// COBS-encode `src` into `dst` (no delimiter). Returns the encoded length.
#[must_use]
pub fn cobs_encode(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    let mut code_at = 0usize;
    let mut out = 1usize;
    let mut code: u8 = 1;
    *dst.get_mut(code_at)? = 0;
    for &b in src {
        if b == 0 {
            *dst.get_mut(code_at)? = code;
            code_at = out;
            *dst.get_mut(code_at)? = 0;
            out += 1;
            code = 1;
        } else {
            *dst.get_mut(out)? = b;
            out += 1;
            code += 1;
            if code == 0xFF {
                *dst.get_mut(code_at)? = code;
                code_at = out;
                *dst.get_mut(code_at)? = 0;
                out += 1;
                code = 1;
            }
        }
    }
    *dst.get_mut(code_at)? = code;
    Some(out)
}

/// COBS-decode `src` (no delimiter) into `dst`. Returns the decoded length.
#[must_use]
pub fn cobs_decode(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    let mut i = 0usize;
    let mut out = 0usize;
    while i < src.len() {
        let code = src[i];
        if code == 0 {
            return None;
        }
        i += 1;
        for _ in 1..code {
            let b = *src.get(i)?;
            if b == 0 {
                return None;
            }
            *dst.get_mut(out)? = b;
            out += 1;
            i += 1;
        }
        if code != 0xFF && i < src.len() {
            *dst.get_mut(out)? = 0;
            out += 1;
        }
    }
    Some(out)
}

/// Encode one frame (with the trailing `0x00`) into `out`.
#[must_use]
pub fn encode_frame(kind: u8, seq: u16, parts: &[&[u8]], out: &mut [u8]) -> Option<usize> {
    let mut raw = [0u8; MAX_RAW];
    raw[0] = kind;
    raw[1..3].copy_from_slice(&seq.to_le_bytes());
    let mut n = 3;
    for p in parts {
        raw.get_mut(n..n + p.len())?.copy_from_slice(p);
        n += p.len();
    }
    let crc = crc16(&raw[..n]);
    raw.get_mut(n..n + 2)?.copy_from_slice(&crc.to_le_bytes());
    n += 2;
    let len = cobs_encode(&raw[..n], out)?;
    *out.get_mut(len)? = 0;
    Some(len + 1)
}

/// Encode a response: `kind | 0x80`, `status`, `payload`.
#[must_use]
pub fn encode_response(
    request_kind: u8,
    seq: u16,
    status: Status,
    payload: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    encode_frame(
        request_kind | RESPONSE,
        seq,
        &[&[status as u8], payload],
        out,
    )
}

/// A decoded frame borrowed from [`FrameDecoder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub kind: u8,
    pub seq: u16,
    pub body: &'a [u8],
}

/// Byte stream → frames. Oversized, undecodable or CRC-failing frames are
/// dropped silently (the host retries on timeout).
pub struct FrameDecoder {
    acc: [u8; MAX_ENCODED],
    len: usize,
    overflow: bool,
    raw: [u8; MAX_RAW],
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            acc: [0; MAX_ENCODED],
            len: 0,
            overflow: false,
            raw: [0; MAX_RAW],
        }
    }

    /// Drop any partial frame (new host session).
    pub fn reset(&mut self) {
        self.len = 0;
        self.overflow = false;
    }

    /// Feed one byte. On a delimiter that completes a valid frame, returns it.
    pub fn push(&mut self, b: u8) -> Option<Frame<'_>> {
        if b != 0 {
            if self.len < self.acc.len() {
                self.acc[self.len] = b;
                self.len += 1;
            } else {
                self.overflow = true;
            }
            return None;
        }
        let n = core::mem::take(&mut self.len);
        if core::mem::take(&mut self.overflow) || n == 0 {
            return None;
        }
        let m = cobs_decode(&self.acc[..n], &mut self.raw)?;
        if m < OVERHEAD {
            return None;
        }
        let (data, crc) = self.raw[..m].split_at(m - 2);
        if crc16(data) != u16::from_le_bytes([crc[0], crc[1]]) {
            return None;
        }
        Some(Frame {
            kind: data[0],
            seq: u16::from_le_bytes([data[1], data[2]]),
            body: &data[3..],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_ccitt_false_check_value() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    #[test]
    fn cobs_vectors() {
        let cases: [(&[u8], &[u8]); 5] = [
            (&[0x00], &[0x01, 0x01]),
            (&[0x00, 0x00], &[0x01, 0x01, 0x01]),
            (&[0x11, 0x22, 0x00, 0x33], &[0x03, 0x11, 0x22, 0x02, 0x33]),
            (&[0x11, 0x22, 0x33, 0x44], &[0x05, 0x11, 0x22, 0x33, 0x44]),
            (&[0x11, 0x00, 0x00, 0x00], &[0x02, 0x11, 0x01, 0x01, 0x01]),
        ];
        for (raw, enc) in cases {
            let mut out = [0u8; 16];
            let n = cobs_encode(raw, &mut out).unwrap_or(0);
            assert_eq!(&out[..n], enc);
            let mut back = [0u8; 16];
            let m = cobs_decode(enc, &mut back).unwrap_or(0);
            assert_eq!(&back[..m], raw);
        }
    }

    #[test]
    fn cobs_long_run_without_zeros() {
        let raw: [u8; 300] = core::array::from_fn(|i| u8::try_from(i % 255).unwrap_or(0) + 1);
        let mut enc = [0u8; 310];
        let n = cobs_encode(&raw, &mut enc).unwrap_or(0);
        assert!(!enc[..n].contains(&0));
        let mut back = [0u8; 300];
        assert_eq!(cobs_decode(&enc[..n], &mut back), Some(300));
        assert_eq!(back, raw);
    }

    #[test]
    fn frame_roundtrip_and_resync() {
        let mut out = [0u8; 64];
        let n = encode_frame(kind::SET_DISPLAY, 0x1234, &[&[1]], &mut out).unwrap_or(0);
        assert_eq!(out[n - 1], 0);
        let mut d = FrameDecoder::new();
        // Garbage then a stray delimiter: nothing decoded.
        for b in [0x55, 0x66, 0x00] {
            assert!(d.push(b).is_none());
        }
        let mut got = 0;
        for &b in &out[..n] {
            if let Some(f) = d.push(b) {
                assert_eq!((f.kind, f.seq), (kind::SET_DISPLAY, 0x1234));
                assert_eq!(
                    Request::parse(f.kind, f.body),
                    Ok(Request::SetDisplay { rotate_180: true })
                );
                got += 1;
            }
        }
        assert_eq!(got, 1);
    }

    #[test]
    fn corrupted_frame_is_dropped() {
        let mut out = [0u8; 64];
        let n = encode_frame(kind::HELLO, 1, &[], &mut out).unwrap_or(0);
        out[2] ^= 0x01;
        let mut d = FrameDecoder::new();
        assert!(out[..n].iter().all(|&b| d.push(b).is_none()));
    }

    #[test]
    fn blob_requests_parse() {
        let mut body = [0u8; 37];
        body[..4].copy_from_slice(&1000u32.to_le_bytes());
        body[4..36].fill(0xAB);
        body[36] = 2;
        assert_eq!(
            Request::parse(kind::BLOB_BEGIN, &body),
            Ok(Request::BlobBegin {
                len: 1000,
                sha256: [0xAB; 32],
                chip: 2
            })
        );
        assert_eq!(
            Request::parse(kind::BLOB_DATA, &[0, 2, 0, 0, 9, 8]),
            Ok(Request::BlobData {
                offset: 512,
                data: &[9, 8]
            })
        );
        assert_eq!(
            Request::parse(kind::BLOB_DATA, &[0, 0, 0, 0]),
            Err(Status::BadRequest)
        );
        assert_eq!(Request::parse(kind::HELLO, &[1]), Err(Status::BadRequest));
        assert_eq!(Request::parse(0x7E, &[]), Err(Status::BadRequest));
    }

    #[test]
    fn max_frame_fits_buffers() {
        let body = [0x00u8; MAX_BODY - 1];
        let mut out = [0u8; MAX_ENCODED];
        let n = encode_response(kind::GET_SETTINGS, 7, Status::Ok, &body, &mut out);
        assert!(n.is_some());
        let mut d = FrameDecoder::new();
        let mut ok = false;
        for &b in &out[..n.unwrap_or(0)] {
            if let Some(f) = d.push(b) {
                ok = f.kind == kind::GET_SETTINGS | RESPONSE && f.body.len() == MAX_BODY;
            }
        }
        assert!(ok);
    }
}
