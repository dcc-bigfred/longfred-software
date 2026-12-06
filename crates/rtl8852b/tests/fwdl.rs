//! WX1 firmware download against a simulated WCPU: path-ready bits, the
//! header and section frames on the H2C pipe, the final status.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::cell::RefCell;
use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::fwdl::{self, FwdlError, H2cOut};
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::regs::*;

#[derive(Default)]
struct Chip {
    regs: HashMap<u32, u8>,
    frames: Vec<Vec<u8>>,
    /// Section bytes expected before the firmware reports ready.
    expect: usize,
    got: usize,
    /// Status reported at the end (7 = ready).
    end_status: u32,
}

impl Chip {
    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }
    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }
}

struct Io<'a>(&'a RefCell<Chip>);
struct Out<'a>(&'a RefCell<Chip>);

impl RegIo for Io<'_> {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let c = self.0.borrow();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *c.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        for (i, b) in data.iter().enumerate() {
            c.regs.insert(addr + i as u32, *b);
        }
        // The WCPU boot ROM opens the H2C path once it runs.
        if addr == R_AX_PLATFORM_ENABLE && c.r32(addr) & B_AX_WCPU_EN != 0 {
            let v = c.r32(R_AX_WCPU_FW_CTRL) | B_AX_H2C_PATH_RDY;
            c.w32(R_AX_WCPU_FW_CTRL, v);
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

impl H2cOut for Out<'_> {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        let w0 = u32::from_le_bytes(frame[..4].try_into().unwrap());
        let size = u16::from_le_bytes([frame[8], frame[9]]) as usize;
        assert_eq!(frame.len(), 24 + size);
        assert_eq!((w0 >> 16) & 0xF, 12, "H2C DMA channel");
        if w0 & (1 << 20) == 0 {
            // Header: FWDL path ready.
            let v = c.r32(R_AX_WCPU_FW_CTRL) | B_AX_FWDL_PATH_RDY;
            c.w32(R_AX_WCPU_FW_CTRL, v);
        } else {
            c.got += size;
            if c.got >= c.expect {
                let v = c.r32(R_AX_WCPU_FW_CTRL) & !0xE0 | c.end_status << 5;
                c.w32(R_AX_WCPU_FW_CTRL, v);
            }
        }
        c.frames.push(frame.to_vec());
        Ok(())
    }
}

/// Image: header (3 sections, one of 2500 bytes to split), security section
/// with 2 signatures (not sent).
fn image() -> Vec<u8> {
    let mut h = Vec::new();
    for w in [0u32, 0x0413_1D00, 0, 0, 0, 0, 3 << 8, 0x7F0] {
        h.extend(w.to_le_bytes());
    }
    for (a, b, c) in [
        (0x2000_0000u32, 2500u32, 0u32),
        (0x0010_0000, 64 | 1 << 28, 0),
        (0, 32 | 9 << 24, 2),
    ] {
        for w in [a, b, c, 0] {
            h.extend(w.to_le_bytes());
        }
    }
    h.extend((0..2500).map(|i| i as u8));
    h.extend([0xB2; 72]);
    h.extend([0xC3; 32 + 2 * 512]);
    h
}

#[test]
fn header_then_sections_in_parts_then_ready() {
    let chip = RefCell::new(Chip {
        expect: 2500 + 72 + 32,
        end_status: 7,
        ..Chip::default()
    });
    let fw = image();
    block_on(fwdl::download(
        &mut Io(&chip),
        &mut Out(&chip),
        &mut &fw[..],
        false,
    ))
    .unwrap();
    let c = chip.borrow();
    let sizes: Vec<_> = c.frames.iter().map(|f| f.len() - 24).collect();
    // Header (H2C header 8 + 80), 2500 → 2020 + 480, 72, 32.
    assert_eq!(sizes, [88, 2020, 480, 72, 32]);
    assert_eq!(&c.frames[0][24..32], &[0x0D, 0, 0, 0, 88, 0, 0, 0]);
    // Part size patched to 2020 in the header word 7.
    assert_eq!(
        u32::from_le_bytes(c.frames[0][32 + 28..32 + 32].try_into().unwrap()) & 0xFFFF,
        2020
    );
    assert_eq!(&c.frames[1][24..28], &[0, 1, 2, 3]);
    assert_eq!(c.r32(R_AX_PLATFORM_ENABLE) & B_AX_WCPU_EN, B_AX_WCPU_EN);
    assert_eq!(c.r32(R_AX_WCPU_FW_CTRL) & B_AX_WCPU_FWDL_EN, 1);
    assert_eq!((c.r32(R_AX_SEC_CTRL) >> 16) & 3, 2, "IDMEM size config");
}

#[test]
fn checksum_failure_after_five_attempts() {
    let chip = RefCell::new(Chip {
        expect: 2500 + 72 + 32,
        end_status: 2,
        ..Chip::default()
    });
    let r = block_on(fwdl::download(
        &mut Io(&chip),
        &mut Out(&chip),
        &mut &image()[..],
        false,
    ));
    assert_eq!(r, Err(FwdlError::Status(2)));
    assert_eq!(chip.borrow().frames.len(), 5 * 5, "five attempts");
}
