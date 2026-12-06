//! WX2 channel change against a simulated chip: RF registers behind SWSI
//! (paths A / B) and the direct copies, synthesizer locked, the firmware
//! answering register messages (scheduler TX off / on).
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::bb::{BbGain, EfuseGain};
use longfred_rtl8852b::channel::{self, Bw, Chan};
use longfred_rtl8852b::h2creg::RegMsg;
use longfred_rtl8852b::hci::{RegIo, shift_of};
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::txpwr::TxPower;

#[derive(Default)]
struct Sim {
    regs: HashMap<u32, u8>,
    /// RF registers: (path, addr) → 20-bit value.
    rf: HashMap<(u32, u32), u32>,
    sch_msgs: Vec<u32>,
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
    fn field(v: u32, mask: u32) -> u32 {
        (v & mask) >> shift_of(mask)
    }
}

impl RegIo for Sim {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let base = addr & !3;
        // Direct RF windows: 0x1E000 (A), 0x1F000 (B).
        if (CR_BASE + 0xE000..CR_BASE + 0x10000).contains(&base) {
            let path = (base - CR_BASE - 0xE000) >> 12;
            let a = ((base - CR_BASE) & 0xFFF) >> 2;
            let v = *self.rf.get(&(path, a | 0x10000)).unwrap_or(&0);
            buf.copy_from_slice(&v.to_le_bytes()[..buf.len()]);
            return Ok(());
        }
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        let base = addr & !3;
        if (CR_BASE + 0xE000..CR_BASE + 0x10000).contains(&base) {
            let path = (base - CR_BASE - 0xE000) >> 12;
            let a = ((base - CR_BASE) & 0xFFF) >> 2;
            let mut v = [0u8; 4];
            v[..data.len()].copy_from_slice(data);
            self.rf
                .insert((path, a | 0x10000), u32::from_le_bytes(v) & 0xF_FFFF);
            return Ok(());
        }
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        let v = self.r32(base);
        match base {
            a if a == CR_BASE + R_SWSI_DATA_V1 => {
                let path = Self::field(v, B_SWSI_DATA_PATH_V1);
                let ra = Self::field(v, B_SWSI_DATA_ADDR_V1);
                let mut d = Self::field(v, B_SWSI_DATA_VAL_V1);
                if v & B_SWSI_DATA_BIT_MASK_EN_V1 != 0 {
                    let m = self.r32(CR_BASE + R_SWSI_BIT_MASK_V1) & 0xF_FFFF;
                    let old = *self.rf.get(&(path, ra)).unwrap_or(&0);
                    d = (old & !m) | (d & m);
                }
                self.rf.insert((path, ra), d);
            }
            a if a == CR_BASE + R_SWSI_READ_ADDR_V1 => {
                let path = Self::field(v, B_SWSI_READ_ADDR_PATH_V1);
                let ra = Self::field(v, B_SWSI_READ_ADDR_ADDR_V1);
                let d = *self.rf.get(&(path, ra)).unwrap_or(&0);
                self.w32(CR_BASE + R_SWSI_V1, d | B_SWSI_R_DATA_DONE_V1);
            }
            R_AX_H2CREG_CTRL if v & 1 != 0 => {
                self.sch_msgs.push(self.r32(R_AX_H2CREG_DATA0) >> 16);
                self.w32(R_AX_H2CREG_CTRL, 0);
                self.w32(R_AX_C2HREG_DATA0, RTW89_FWCMD_C2HREG_FUNC_TX_PAUSE_RPT);
                self.w32(R_AX_C2HREG_CTRL, 1);
            }
            _ => {}
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

fn rf(sim: &Sim, path: u32, a: u32) -> u32 {
    *sim.rf.get(&(path, a)).unwrap_or(&0)
}

#[test]
fn channel_6_ht20_and_channel_11_ht40_below() {
    let mut sim = Sim::default();
    sim.w32(R_AX_CTN_TXEN, 0x1234);
    // Synthesizer locked; RF 0x18 with an old channel and 40 MHz.
    sim.rf.insert((0, RR_SYNFB), RR_SYNFB_LK);
    for p in 0..2 {
        sim.rf.insert((p, RR_CFGCH), 0x0_0401);
        sim.rf.insert((p, RR_CFGCH_V1), 0x0_0401);
    }
    let (g, eg) = (BbGain::default(), EfuseGain::default());
    let mut reg = RegMsg::new();
    block_on(channel::set_channel(
        &mut sim,
        &mut reg,
        &Chan::ht20(6),
        &g,
        &eg,
        &TxPower::default(),
    ))
    .unwrap();
    for p in 0..2 {
        for a in [RR_CFGCH, RR_CFGCH_V1] {
            let v = rf(&sim, p, a);
            assert_eq!(Sim::field(v, RR_CFGCH_CH), 6, "path {p} {a:#x}");
            assert_eq!(Sim::field(v, RR_CFGCH_BW), CFGCH_BW_20M);
            assert_eq!(v & RR_CFGCH_BW2, RR_CFGCH_BW2);
        }
        assert_eq!(Sim::field(rf(&sim, p, RR_LUTWD0), RR_LUTWD0_LB), 0x1B);
        assert_eq!(Sim::field(rf(&sim, p, RR_LCKST), RR_LCKST_BIN), 1);
    }
    let bb = |sim: &Sim, r: u32, m: u32| Sim::field(sim.r32(CR_BASE + r), m);
    assert_eq!(
        bb(&sim, R_RXSCOBC, B_RXSCOBC_TH),
        0x1D4B9,
        "channel 6: element 5"
    );
    assert_eq!(bb(&sim, R_MAC_PIN_SEL, B_CH_IDX_SEG0), 6);
    assert_eq!(bb(&sim, R_FC0_BW_V1, B_FC0_BW_INV), 108);
    assert_eq!(bb(&sim, R_UPD_CLK_ADC, B_ENABLE_CCK), 1);
    // Scheduler TX: all off, then the old value back.
    assert_eq!(sim.sch_msgs, [0, 0x1234]);

    block_on(channel::set_channel(
        &mut sim,
        &mut reg,
        &Chan {
            primary: 11,
            central: 9,
            bw: Bw::B40,
        },
        &g,
        &eg,
        &TxPower::default(),
    ))
    .unwrap();
    assert_eq!(Sim::field(rf(&sim, 1, RR_CFGCH_V1), RR_CFGCH_CH), 9);
    assert_eq!(Sim::field(rf(&sim, 0, RR_CFGCH), RR_CFGCH_BW), CFGCH_BW_40M);
    assert_eq!(
        bb(&sim, R_CHBW_MOD_V1, B_CHBW_MOD_PRICH),
        1,
        "primary above"
    );
    assert_eq!(sim.r32(R_AX_TX_SUB_CARRIER_VALUE), 1);
    assert_eq!(bb(&sim, R_ASSIGN_SBD_OPT_V1, B_ASSIGN_SBD_OPT_EN_V1), 1);
}
