//! One simulated 8852B for the integration tests: power state machine and
//! crystal SI, WCPU boot (H2C / FWDL path, ready status), DLE / scheduler /
//! CAM ready bits, HCI page counters, RF behind SWSI, NCTL and DACK done
//! bits, register messages; [`boot`] prepares it and runs the probe.
#![allow(dead_code, clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::cell::RefCell;
use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::efuse::PHY_SIZE;
use longfred_rtl8852b::fwdl::H2cOut;
use longfred_rtl8852b::hci::{RegIo, shift_of};
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::probe::{self, ChipInfo};
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::tables;

use super::common::Sim;

const BIN: &[u8] = include_bytes!("../../tables/rtw8852b_tables.bin");

pub struct Chip {
    pub sim: Sim,
    pub xtal: HashMap<u8, u8>,
    pub fuse: Vec<u8>,
    pub fw_bytes: usize,
    pub h2c: Vec<Vec<u8>>,
}

pub struct Io<'a>(pub &'a RefCell<Chip>);
pub struct Out<'a>(pub &'a RefCell<Chip>);

impl RegIo for Io<'_> {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        // DPK / IQK report register: one-shot done
        if addr & !3 == CR_BASE + R_RPT_COM {
            buf.copy_from_slice(&0x8000u32.to_le_bytes()[..buf.len()]);
            return Ok(());
        }
        c.sim.read(addr, buf).await
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        c.sim.write(addr, data).await?;
        let a = addr & !3;
        let v = c.sim.r32(a);
        match a {
            R_AX_SYS_PW_CTRL => {
                if v & B_AX_APFN_ONMAC != 0 {
                    c.sim.w32(a, v & !B_AX_APFN_ONMAC);
                    c.sim.w32(R_AX_IC_PWR_STATE, MAC_AX_MAC_ON << 8);
                }
                if v & B_AX_APFM_OFFMAC != 0 {
                    c.sim.w32(a, v & !B_AX_APFM_OFFMAC);
                    c.sim.w32(R_AX_IC_PWR_STATE, 0);
                }
            }
            R_AX_WLAN_XTAL_SI_CTRL if v & B_AX_WL_XTAL_SI_CMD_POLL != 0 => {
                let (off, val, mask, mode) =
                    (v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) & 3);
                if mode == XTAL_SI_NORMAL_WRITE {
                    let old = *c.xtal.get(&off).unwrap_or(&0);
                    c.xtal.insert(off, (old & !mask) | (val & mask));
                    c.sim.w32(a, v & !B_AX_WL_XTAL_SI_CMD_POLL);
                } else {
                    let d = u32::from(*c.xtal.get(&off).unwrap_or(&0));
                    c.sim
                        .w32(a, (v & !(B_AX_WL_XTAL_SI_CMD_POLL | 0xFF00)) | d << 8);
                }
            }
            R_AX_PLATFORM_ENABLE if v & B_AX_WCPU_EN != 0 => {
                let f = c.sim.r32(R_AX_WCPU_FW_CTRL) | B_AX_H2C_PATH_RDY;
                c.sim.w32(R_AX_WCPU_FW_CTRL, f);
            }
            R_AX_EFUSE_CTRL => {
                let ad = ((v & B_AX_EF_ADDR_MASK) >> 16) as usize;
                let byte = u32::from(*c.fuse.get(ad).unwrap_or(&0xFF));
                c.sim.w32(a, (v & !0xFF) | byte | B_AX_EF_RDY);
            }
            R_AX_SS_CTRL if v & B_AX_SS_EN != 0 => c.sim.w32(a, v | B_AX_SS_INIT_DONE_1),
            R_AX_ADDR_CAM_CTRL => c.sim.w32(a, v & !B_AX_ADDR_CAM_CLR),
            R_AX_RESPBA_CAM_CTRL => c.sim.w32(a, v & !B_AX_BACAM_RST_MASK),
            _ => {}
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
        if w0 & (1 << 20) != 0 {
            c.fw_bytes += size;
            if c.fw_bytes >= 3100 {
                let v = c.sim.r32(R_AX_WCPU_FW_CTRL) & !0xE0 | 7 << 5;
                c.sim.w32(R_AX_WCPU_FW_CTRL, v);
            }
        } else if c.sim.r32(R_AX_WCPU_FW_CTRL) & B_AX_FWDL_PATH_RDY == 0 {
            let v = c.sim.r32(R_AX_WCPU_FW_CTRL) | B_AX_FWDL_PATH_RDY;
            c.sim.w32(R_AX_WCPU_FW_CTRL, v);
        } else {
            c.h2c.push(frame.to_vec());
        }
        Ok(())
    }
}

pub struct Files(pub HashMap<&'static str, Vec<u8>>);
impl FirmwareFiles for Files {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok(self.0.get(name).map(|f| f.len() as u32))
    }
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        let f = self.0.get(name).ok_or(())?;
        buf.copy_from_slice(&f[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
}

pub fn image() -> Vec<u8> {
    let mut h = Vec::new();
    for w in [0u32, 0x131D_1D00, 0, 0, 0, 0, 2 << 8, 0] {
        h.extend(w.to_le_bytes());
    }
    for (a, b) in [(0x1896_0000u32, 3000u32), (0x0010_0000, 100)] {
        for w in [a, b, 0, 0] {
            h.extend(w.to_le_bytes());
        }
    }
    h.extend((0..3100).map(|i| i as u8));
    h
}

/// The chip prepared and probed (eFuse: MAC, RFE 1), firmware path reset
/// for the start.
pub fn boot() -> (RefCell<Chip>, Files, ChipInfo) {
    let mut sim = Sim::default();
    sim.w32(R_AX_SYS_PW_CTRL, B_AX_RDY_SYSPWR);
    sim.w32(R_AX_SYS_CFG1, 1 << 12);
    sim.w32(R_AX_WDE_INI_STATUS, 3);
    sim.w32(R_AX_PLE_INI_STATUS, 3);
    sim.w32(R_AX_SYS_WL_EFUSE_CTRL & !3, B_AX_AUTOLOAD_SUS << 16);
    sim.w32(R_AX_PUB_PAGE_INFO2, 210 << shift_of(B_AX_PUB_AVAL_PG_MASK));
    for (r, b) in [
        (R_DRCK_RS, B_DRCK_RS_DONE),
        (R_ADDCKR0, 1),
        (R_ADDCKR1, 1),
        (R_DACK_S0P0, B_DACK_S0P0_OK),
        (R_DACK_S0P1, B_DACK_S0P1_OK),
        (R_DACK_S0P2, B_DACK_S0P2_OK),
        (R_DACK_S0P3, B_DACK_S0P3_OK),
        (R_DACK_S1P0, B_DACK_S1P0_OK),
        (R_DACK10S, B_DACK_S1P2_OK),
    ] {
        sim.set_bits.push((r, b));
    }
    sim.fixed.push((0xBFF8, 0x55));
    for p in 0..2 {
        sim.fixed.push((
            longfred_rtl8852b::chip_tables::TSSI_CW_RPT_ADDR[p],
            B_TSSI_CWRPT_RDY | 0x40,
        ));
    }
    let mut fuse = vec![0xFF; 0x600];
    fuse[4..12].copy_from_slice(&[0x39, 0x18, 0x35, 0xBC, 0, 1, 8, 0x42]);
    // Logical 0x2C8 (block 0x59), word 1: RFE type 1.
    fuse[12..16].copy_from_slice(&[0x35, 0x9D, 1, 0xFF]);
    let chip_rc = RefCell::new(Chip {
        sim,
        xtal: HashMap::from([(XTAL_SI_CV as u8, 0x23)]),
        fuse,
        fw_bytes: 0,
        h2c: Vec::new(),
    });
    let mut files = Files(HashMap::from([
        ("rtw8852b_fw_ce_cv1.bin", image()),
        (tables::FILE, BIN.to_vec()),
    ]));
    let mut phy = [0u8; PHY_SIZE];
    let info = block_on(probe::probe(
        &mut Io(&chip_rc),
        &mut Out(&chip_rc),
        &mut files,
        &mut phy,
    ))
    .unwrap();
    chip_rc.borrow_mut().fw_bytes = 0;
    {
        let mut c = chip_rc.borrow_mut();
        let v = c.sim.r32(R_AX_WCPU_FW_CTRL) & !(B_AX_FWDL_PATH_RDY | 0xE0);
        c.sim.w32(R_AX_WCPU_FW_CTRL, v);
    }
    (chip_rc, files, info)
}
