//! Register file with RF behind SWSI (and the direct windows), the firmware
//! answering register messages, and fixed bits that read as set.
#![allow(dead_code, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use longfred_rtl8852b::hci::{RegIo, shift_of};
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;

#[derive(Default)]
pub struct Sim {
    pub regs: HashMap<u32, u8>,
    pub rf: HashMap<(u32, u32), u32>,
    pub writes: Vec<(u32, u32)>,
    /// (BB register without CR base, bits) that read as set.
    pub set_bits: Vec<(u32, u32)>,
    /// (BB register, value) read instead of the file.
    pub fixed: Vec<(u32, u32)>,
    /// Crystal SI registers behind `R_AX_WLAN_XTAL_SI_CTRL`.
    pub xtal: HashMap<u8, u8>,
}

impl Sim {
    pub fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }
    pub fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }
    pub fn f(v: u32, m: u32) -> u32 {
        (v & m) >> shift_of(m)
    }
    pub fn bb(&self, r: u32) -> u32 {
        self.r32(CR_BASE + r)
    }
}

impl RegIo for Sim {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let base = addr & !3;
        let mut v = self.r32(base);
        for &(r, b) in &self.set_bits {
            if base == r + CR_BASE {
                v |= b;
            }
        }
        for &(r, f) in &self.fixed {
            if base == r + CR_BASE {
                v = f;
            }
        }
        let sh = (addr & 3) * 8;
        buf.copy_from_slice(&(v >> sh).to_le_bytes()[..buf.len()]);
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        let base = addr & !3;
        let v = self.r32(base);
        self.writes.push((base, v));
        if base == CR_BASE + R_SWSI_DATA_V1 {
            let (p, a) = (
                Self::f(v, B_SWSI_DATA_PATH_V1),
                Self::f(v, B_SWSI_DATA_ADDR_V1),
            );
            let mut d = Self::f(v, B_SWSI_DATA_VAL_V1);
            if v & B_SWSI_DATA_BIT_MASK_EN_V1 != 0 {
                let m = self.r32(CR_BASE + R_SWSI_BIT_MASK_V1) & 0xF_FFFF;
                d = (self.rf.get(&(p, a)).copied().unwrap_or(0) & !m) | (d & m);
            }
            self.rf.insert((p, a), d);
        } else if base == CR_BASE + R_SWSI_READ_ADDR_V1 {
            let key = (
                Self::f(v, B_SWSI_READ_ADDR_PATH_V1),
                Self::f(v, B_SWSI_READ_ADDR_ADDR_V1),
            );
            let d = *self.rf.get(&key).unwrap_or(&0);
            self.w32(CR_BASE + R_SWSI_V1, d | B_SWSI_R_DATA_DONE_V1);
        } else if base == R_AX_WLAN_XTAL_SI_CTRL && v & B_AX_WL_XTAL_SI_CMD_POLL != 0 {
            let (off, val, mask, mode) = (v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) & 3);
            if mode == XTAL_SI_NORMAL_WRITE {
                let old = *self.xtal.get(&off).unwrap_or(&0);
                self.xtal.insert(off, (old & !mask) | (val & mask));
                self.w32(base, v & !B_AX_WL_XTAL_SI_CMD_POLL);
            } else {
                let d = u32::from(*self.xtal.get(&off).unwrap_or(&0));
                self.w32(base, (v & !(B_AX_WL_XTAL_SI_CMD_POLL | 0xFF00)) | d << 8);
            }
        } else if base == R_AX_H2CREG_CTRL && v & 1 != 0 {
            self.w32(R_AX_H2CREG_CTRL, 0);
            if self.r32(R_AX_H2CREG_DATA0) & 0x7F == RTW89_FWCMD_H2CREG_FUNC_GET_FEATURE {
                // PHY_CAP of a 2T2R module: RX / TX NSS 2, 2 / 2 antennas
                self.w32(R_AX_C2HREG_DATA0, RTW89_FWCMD_C2HREG_FUNC_PHY_CAP | 2 << 16);
                self.w32(R_AX_C2HREG_DATA1, 2);
                self.w32(R_AX_C2HREG_DATA3, 2 << 8 | 2 << 16);
            } else {
                self.w32(R_AX_C2HREG_DATA0, RTW89_FWCMD_C2HREG_FUNC_TX_PAUSE_RPT);
            }
            self.w32(R_AX_C2HREG_CTRL, 1);
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}
