//! QR codes for the programming-mode wizard (Soft-AP join, plan v1b D23).
//!
//! Encoding uses `qrcodegen-no-heap` with caller-owned buffers; the result is a
//! packed bitmap small enough to travel inside [`crate::view::UiView`].

use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

/// Largest symbol version produced (33×33 modules). `WIFI:` payloads of the
/// `LongFred` Soft-AP (≈ 46 bytes) need version 3 at ECC Low.
pub const MAX_VERSION: u8 = 4;
/// Modules per side at [`MAX_VERSION`].
pub const MAX_MODULES: usize = 17 + 4 * MAX_VERSION as usize;
/// Packed bitmap bytes (row-major, MSB first, rows not padded).
pub const BITS_LEN: usize = (MAX_MODULES * MAX_MODULES).div_ceil(8);
/// Text lines shown next to the code.
pub const QR_LINES: usize = 4;
/// Characters per text line (right of a 2× scaled code on a 128 px panel).
pub const QR_LINE_LEN: usize = 11;
/// `WIFI:` payload capacity.
pub const PAYLOAD_LEN: usize = 128;

const BUF_LEN: usize = Version::new(MAX_VERSION).buffer_len();

/// Paint-ready QR code with short captions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrView {
    /// Modules per side (`0` = encoding failed; draw the captions only).
    pub modules: u8,
    /// Dark modules, row-major, MSB first.
    pub bits: [u8; BITS_LEN],
    /// Captions drawn to the right of the code.
    pub lines: [heapless::String<QR_LINE_LEN>; QR_LINES],
}

impl QrView {
    /// Encode `text` (byte mode, ECC Low, version 1..=[`MAX_VERSION`]).
    /// Captions are truncated to [`QR_LINE_LEN`] characters.
    #[must_use]
    pub fn new(text: &str, captions: &[&str]) -> Self {
        let mut view = Self {
            modules: 0,
            bits: [0; BITS_LEN],
            lines: core::array::from_fn(|_| heapless::String::new()),
        };
        for (line, caption) in view.lines.iter_mut().zip(captions) {
            for c in caption.chars() {
                if line.push(c).is_err() {
                    break;
                }
            }
        }
        let mut temp = [0u8; BUF_LEN];
        let mut out = [0u8; BUF_LEN];
        let Ok(qr) = QrCode::encode_text(
            text,
            &mut temp,
            &mut out,
            QrCodeEcc::Low,
            Version::MIN,
            Version::new(MAX_VERSION),
            None,
            true,
        ) else {
            return view;
        };
        let size = qr.size();
        let Ok(modules) = u8::try_from(size) else {
            return view;
        };
        view.modules = modules;
        let n = usize::from(modules);
        for (y, row) in (0..size).enumerate() {
            for (x, col) in (0..size).enumerate() {
                if qr.get_module(col, row) {
                    let i = y * n + x;
                    view.bits[i / 8] |= 0x80 >> (i % 8);
                }
            }
        }
        view
    }

    /// Module at (`x`, `y`) is dark. Out-of-range coordinates are light.
    #[must_use]
    pub fn dark(&self, x: usize, y: usize) -> bool {
        let n = usize::from(self.modules);
        if x >= n || y >= n {
            return false;
        }
        let i = y * n + x;
        self.bits[i / 8] & (0x80 >> (i % 8)) != 0
    }
}

/// `WIFI:T:WPA;S:<ssid>;P:<psk>;;` with `\`, `;`, `,`, `:` and `"` escaped
/// (the de-facto `ZXing` format phones understand). `None` if it does not fit.
#[must_use]
pub fn wifi_join_payload(ssid: &str, psk: &str) -> Option<heapless::String<PAYLOAD_LEN>> {
    let mut s = heapless::String::new();
    s.push_str("WIFI:T:WPA;S:").ok()?;
    push_escaped(&mut s, ssid)?;
    s.push_str(";P:").ok()?;
    push_escaped(&mut s, psk)?;
    s.push_str(";;").ok()?;
    Some(s)
}

fn push_escaped(out: &mut heapless::String<PAYLOAD_LEN>, text: &str) -> Option<()> {
    for c in text.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\').ok()?;
        }
        out.push(c).ok()?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_format_and_escaping() {
        let p = wifi_join_payload("longfred_prog_a1b2c3", "k3x9q0ab").unwrap_or_default();
        assert_eq!(p.as_str(), "WIFI:T:WPA;S:longfred_prog_a1b2c3;P:k3x9q0ab;;");
        let e = wifi_join_payload("a;b", "x:y\\z").unwrap_or_default();
        assert_eq!(e.as_str(), r"WIFI:T:WPA;S:a\;b;P:x\:y\\z;;");
    }

    #[test]
    fn soft_ap_payload_fits_version_3() {
        let p = wifi_join_payload("longfred_prog_a1b2c3", "k3x9q0ab").unwrap_or_default();
        let qr = QrView::new(p.as_str(), &["SSID", "longfred_prog_a1b2c3"]);
        assert_eq!(qr.modules, 29, "version 3");
        // Finder patterns: dark corners of the three position squares.
        assert!(qr.dark(0, 0));
        assert!(qr.dark(28, 0));
        assert!(qr.dark(0, 28));
        // Separator next to the top-left finder is light.
        assert!(!qr.dark(7, 0));
        assert!(!qr.dark(29, 0), "outside is light");
        assert_eq!(qr.lines[1].as_str(), "longfred_pr", "captions truncate");
    }

    #[test]
    fn too_long_payload_degrades_to_captions_only() {
        let bytes = [b'x'; 200];
        let long = core::str::from_utf8(&bytes).unwrap_or("");
        let qr = QrView::new(long, &["only text"]);
        assert_eq!(qr.modules, 0);
        assert!(!qr.dark(0, 0));
        assert_eq!(qr.lines[0].as_str(), "only text");
    }
}
