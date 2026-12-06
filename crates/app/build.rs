//! Build assets of `longfred-app`.
//!
//! `src/net/provisioning/index.html` is stored gzip-compressed (`index.html.gz`
//! in `OUT_DIR`; the HTTP server sends it with `Content-Encoding: gzip`):
//! ~5 KiB → ~2 KiB of flash in every image.
//!
//! Host tool, not firmware runtime: a missing file or `OUT_DIR` must fail the
//! build loudly (workspace `expect_used` targets on-device code).

#![allow(clippy::expect_used)]

use std::path::PathBuf;

const INDEX_HTML: &str = "src/net/provisioning/index.html";

fn main() {
    println!("cargo:rerun-if-changed={INDEX_HTML}");
    let html = std::fs::read(INDEX_HTML).expect("read index.html");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out.join("index.html.gz"), gzip(&html)).expect("write index.html.gz");
}

/// RFC 1952 member: fixed header (no name, mtime 0: reproducible), raw
/// deflate, CRC-32 and size.
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut g = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 0xff];
    g.extend(miniz_oxide::deflate::compress_to_vec(data, 10));
    g.extend(crc32(data).to_le_bytes());
    g.extend(
        u32::try_from(data.len())
            .expect("index.html size")
            .to_le_bytes(),
    );
    g
}

/// CRC-32 (IEEE, reflected), bitwise (build time only).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
