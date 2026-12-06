//! The gzip copy of `index.html` served by the provisioning HTTP server
//! (`build.rs`) is exactly the source page.

use longfred_app::net::provisioning::http::INDEX_HTML_GZ;

#[test]
fn index_html_gz_is_the_page() {
    let gz = INDEX_HTML_GZ;
    assert_eq!(
        &gz[..4],
        &[0x1f, 0x8b, 8, 0],
        "gzip header, deflate, no flags"
    );
    let n = gz.len();
    let html = miniz_oxide::inflate::decompress_to_vec(&gz[10..n - 8]).expect("deflate stream");
    assert_eq!(html, include_bytes!("../src/net/provisioning/index.html"));
    let crc = u32::from_le_bytes(gz[n - 8..n - 4].try_into().expect("4 bytes"));
    assert_eq!(crc, crc32(&html), "gzip CRC-32");
    let size = u32::from_le_bytes(gz[n - 4..].try_into().expect("4 bytes"));
    assert_eq!(usize::try_from(size).expect("u32 fits"), html.len());
    assert!(n < html.len() / 2, "compressed {n} B of {} B", html.len());
}

/// CRC-32 (IEEE), independent of `build.rs`: check value of RFC 1952.
fn crc32(data: &[u8]) -> u32 {
    let table: Vec<u32> = (0..256u32)
        .map(|i| {
            (0..8).fold(i, |c, _| {
                if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                }
            })
        })
        .collect();
    !data.iter().fold(!0u32, |c, &b| {
        table[usize::from(u8::try_from((c ^ u32::from(b)) & 0xFF).expect("byte"))] ^ (c >> 8)
    })
}

#[test]
fn crc32_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}
