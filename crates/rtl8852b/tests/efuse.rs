//! WX1 eFuse read against a simulated controller: the byte at the address
//! comes back with `B_AX_EF_RDY` only while the eFuse power cut is on;
//! afterwards the isolation / power-cut bits are back as before.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::efuse::{self, PHY_SIZE, PHYCAP_ADDR, PHYCAP_SIZE};
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::regs::*;

struct Sim {
    regs: HashMap<u32, u8>,
    fuse: Vec<u8>,
    reads: usize,
    /// Reads answered while the power cut was off (must stay 0).
    unpowered: usize,
}

impl Sim {
    fn new(fuse: Vec<u8>) -> Self {
        let mut s = Self {
            regs: HashMap::new(),
            fuse,
            reads: 0,
            unpowered: 0,
        };
        s.w32(R_AX_SYS_ISO_CTRL, B_AX_ISO_EB2CORE);
        s.w32(R_AX_SYS_WL_EFUSE_CTRL & !3, B_AX_AUTOLOAD_SUS << 16);
        s
    }

    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }

    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }

    fn powered(&self) -> bool {
        let iso = self.r32(R_AX_SYS_ISO_CTRL);
        iso & (B_AX_PWC_EV2EF_B14 | B_AX_PWC_EV2EF_B15) != 0 && iso & B_AX_ISO_EB2CORE == 0
    }
}

impl RegIo for Sim {
    type Error = ();

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        if addr == R_AX_EFUSE_CTRL {
            let v = self.r32(addr);
            let a = ((v & B_AX_EF_ADDR_MASK) >> 16) as usize;
            self.reads += 1;
            if !self.powered() {
                self.unpowered += 1;
            }
            let byte = u32::from(*self.fuse.get(a).unwrap_or(&0xFF));
            self.w32(addr, (v & !0xFF) | byte | B_AX_EF_RDY);
        }
        Ok(())
    }

    async fn delay_us(&mut self, _us: u32) {}
}

#[test]
fn physical_dump_with_power_cut_and_logical_fields() {
    let mut fuse = vec![0xFF; 0x600];
    // Block 0x91 (logical 0x488): MAC in words 0..2.
    fuse[4..12].copy_from_slice(&[0x39, 0x18, 1, 2, 3, 4, 5, 6]);
    // Block 0x59 (logical 0x2C8), word 1: RFE type 1, country "EU"[0].
    fuse[12..16].copy_from_slice(&[0x35, 0x9D, 1, b'E']);
    fuse[0x5E9] = 0xAA;
    let mut sim = Sim::new(fuse);
    let cap = block_on(efuse::read_phycap(&mut sim, 1)).unwrap();
    let mut phy = [0u8; PHY_SIZE];
    let e = block_on(efuse::read(&mut sim, 1, &cap, &mut phy)).unwrap();
    assert_eq!(sim.reads, PHY_SIZE + PHYCAP_SIZE);
    assert_eq!(sim.unpowered, 0);
    assert!(e.valid && e.power_k_valid && !e.secure.secure_boot);
    assert_eq!(e.mac, [1, 2, 3, 4, 5, 6]);
    assert_eq!((e.rfe_type, e.country[0]), (1, b'E'));
    assert_eq!(e.phycap_byte(PHYCAP_ADDR + 0x69), 0xAA);
    // Power cut off again, isolation back.
    assert_eq!(
        sim.r32(R_AX_SYS_ISO_CTRL) & (B_AX_PWC_EV2EF_B14 | B_AX_PWC_EV2EF_B15 | B_AX_ISO_EB2CORE),
        B_AX_ISO_EB2CORE
    );
    assert_eq!(
        sim.r32(R_AX_PMC_DBG_CTRL2) & B_AX_SYSON_DIS_PMCR_AX_WRMSK,
        0
    );
    // Burst mode only on cut A.
    assert_eq!(sim.r32(R_AX_EFUSE_CTRL_1_V1) & B_AX_EF_BURST, 0);
}

#[test]
fn secure_bytes_from_phycap() {
    let mut fuse = vec![0xFF; 0x600];
    fuse[0x5EC] = 0xFF;
    fuse[0x5ED] = 0x6E;
    let mut sim = Sim::new(fuse);
    let cap = block_on(efuse::read_phycap(&mut sim, 1)).unwrap();
    let mut phy = [0u8; PHY_SIZE];
    let e = block_on(efuse::read(&mut sim, 1, &cap, &mut phy)).unwrap();
    assert!(e.secure.secure_boot, "8852B NONLIN_INBOX_NON_COB");
}
