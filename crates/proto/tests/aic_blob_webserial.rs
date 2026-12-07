//! The container built by `tools/webserial/index.html` (`buildContainer`)
//! parses with `aic_blob`. Fixture generated with Node from the page's own
//! function: two files, chip D80.

#![allow(clippy::expect_used)]

use longfred_proto::aic_blob::{Chip, parse_all};

#[test]
fn page_built_container_parses() {
    let blob = include_bytes!("fixtures/lfab_webserial.bin");
    let (h, e) = parse_all(blob).expect("container from the page is valid");
    assert_eq!(h.chip, Chip::D80);
    assert_eq!(e.len(), 2);
    assert_eq!(e[0].name(), "fmacfw_8800d80_u02.bin");
    assert_eq!(e[0].len, 37);
    assert_eq!(e[1].name(), "fw_adid_8800d80_u02.bin");
    assert_eq!(e[1].len, 5);
}
