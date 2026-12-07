//! WX2 start calibrations against a register file: RF behind SWSI, the
//! DRCK / ADDCK / DACK done bits up, the firmware answering register
//! messages; the `reg5` lists come from the committed tables file.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::h2creg::RegMsg;
use longfred_rtl8852b::hci::{RegIo, shift_of};
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::{rfk, tables};

const BIN: &[u8] = include_bytes!("../tables/rtw8852b_tables.bin");

struct Files;
impl FirmwareFiles for Files {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok((name == tables::FILE).then_some(BIN.len() as u32))
    }
    async fn read(&mut self, _: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        buf.copy_from_slice(&BIN[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
}

#[derive(Default)]
struct Sim {
    regs: HashMap<u32, u8>,
    rf: HashMap<(u32, u32), u32>,
    writes: Vec<(u32, u32)>,
}

impl Sim {
    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }
    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }
    fn f(v: u32, m: u32) -> u32 {
        (v & m) >> shift_of(m)
    }
}

/// Status bits that read as set.
fn done_bits() -> Vec<(u32, u32)> {
    vec![
        (R_DRCK_RS, B_DRCK_RS_DONE),
        (R_ADDCKR0, 1),
        (R_ADDCKR1, 1),
        (R_DACK_S0P0, B_DACK_S0P0_OK),
        (R_DACK_S0P1, B_DACK_S0P1_OK),
        (R_DACK_S0P2, B_DACK_S0P2_OK),
        (R_DACK_S0P3, B_DACK_S0P3_OK),
        (R_DACK_S1P0, B_DACK_S1P0_OK),
        (R_DACK10S, B_DACK_S1P2_OK),
    ]
}

impl RegIo for Sim {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let mut v = self.r32(addr & !3);
        for (r, b) in done_bits() {
            if addr & !3 == r + CR_BASE {
                v |= b;
            }
        }
        buf.copy_from_slice(&v.to_le_bytes()[..buf.len()]);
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
            let d = *self
                .rf
                .get(&(
                    Self::f(v, B_SWSI_READ_ADDR_PATH_V1),
                    Self::f(v, B_SWSI_READ_ADDR_ADDR_V1),
                ))
                .unwrap_or(&0);
            self.w32(CR_BASE + R_SWSI_V1, d | B_SWSI_R_DATA_DONE_V1);
        } else if base == R_AX_H2CREG_CTRL && v & 1 != 0 {
            self.w32(R_AX_H2CREG_CTRL, 0);
            self.w32(R_AX_C2HREG_DATA0, RTW89_FWCMD_C2HREG_FUNC_TX_PAUSE_RPT);
            self.w32(R_AX_C2HREG_CTRL, 1);
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

#[test]
fn rfk_init_runs_the_lists_and_restores_rf_mode() {
    let mut sim = Sim::default();
    for p in 0..2 {
        sim.rf.insert((p, RR_MOD), 0x3_0000 | p);
        sim.rf.insert((p, RR_RSV1), 0x1);
    }
    let st = block_on(rfk::init(&mut sim, &mut Files, &mut RegMsg::new())).unwrap();
    assert!(st.dack.done);
    assert_eq!(st.dack.addck_timeout, [false, false]);
    assert_eq!(st.dack.msbk_timeout, [false, false]);
    assert_eq!(st.dack.dadck_timeout, [false, false]);
    assert_eq!(st.dpk_gs, 0x5B, "backoff below 44");
    // rtw8852b_afe_init_defs, first line.
    assert!(sim.writes.contains(&(CR_BASE + 0xC0D4, 0x4486_888C)));
    // The DACK lists ran (S1 part 3 ends the sequence before the backup).
    assert!(
        sim.writes
            .iter()
            .filter(|(a, _)| *a >= CR_BASE + 0xC000)
            .count()
            > 50
    );
    // RF mode and RSV1 back to before.
    for p in 0..2 {
        assert_eq!(sim.rf[&(p, RR_MOD)], 0x3_0000 | p);
        assert_eq!(sim.rf[&(p, RR_RSV1)], 0x1);
    }
}
