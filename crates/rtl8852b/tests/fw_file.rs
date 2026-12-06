//! The header parser on the real `rtw8852b_fw-2.bin` (linux-firmware), when
//! `LONGFRED_RTW8852B_FW` names it (the file is not in the repository).
#![allow(clippy::unwrap_used)]

use embassy_futures::block_on;
use longfred_rtl8852b::fwhdr;
use longfred_rtl8852b::mfw::{Mfw, fw_type};

#[test]
fn ce_images_of_the_linux_firmware_file_parse() {
    let Ok(path) = std::env::var("LONGFRED_RTW8852B_FW") else {
        eprintln!("LONGFRED_RTW8852B_FW not set: skipped");
        return;
    };
    let file = std::fs::read(path).unwrap();
    let mfw = Mfw::parse(&file, file.len()).unwrap();
    for cv in [1u8, 2] {
        let img = mfw.select(fw_type::NORMAL_CE, cv).unwrap();
        let data = &file[img.shift as usize..(img.shift + img.size) as usize];
        let info = block_on(fwhdr::parse(&mut &data[..], false)).unwrap();
        eprintln!("cv{cv}: {info:?}");
        assert_eq!(info.version, [0, 29, 29, 19], "v0.29.29.19");
        assert!(!info.sections.is_empty());
        let mut out = [0u8; 512];
        let n = block_on(fwhdr::download_header(&mut &data[..], &info, &mut out)).unwrap();
        assert_eq!(n, info.hdr_len - info.dynamic_hdr_len);
    }
}
