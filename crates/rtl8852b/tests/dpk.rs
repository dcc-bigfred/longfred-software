//! WX2 DPK on channel 6: the KIP report register answers per selected
//! report (done flag, sync correlation / DC, digital gain, gain-loss
//! index); checks the gain loop result, DPD on, and the backups restored.
#![allow(clippy::unwrap_used)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::channel::Chan;
use longfred_rtl8852b::chip_tables::RTW8852B_BACKUP_RF_REGS;
use longfred_rtl8852b::dpk::{self, Dpk};
use longfred_rtl8852b::h2creg::RegMsg;
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::tables;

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

/// The report register by `KIP_RPT1`.
struct Kip(Sim);

impl RegIo for Kip {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        if addr & !3 == CR_BASE + R_RPT_COM {
            let k = self.0.bb(R_KIP_RPT1);
            let v: u32 = if k == 0x0003_0000 {
                0x8000 // one-shot done
            } else {
                match Sim::f(k, B_KIP_RPT1_SEL) {
                    0x9 => (10 << 16) | 12,                // DC I / Q
                    0x0 => (0x600 << 16) | (200 << 8) | 5, // dgain / corr
                    0x6 => 3 << 4,                         // gain-loss index 3
                    _ => 0,
                }
            };
            let sh = (addr & 3) * 8;
            buf.copy_from_slice(&(v >> sh).to_le_bytes()[..buf.len()]);
            return Ok(());
        }
        self.0.read(addr, buf).await
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        self.0.write(addr, data).await
    }
    async fn delay_us(&mut self, us: u32) {
        self.0.delay_us(us).await;
    }
}

#[test]
fn dpk_channel_6_both_paths() {
    let mut sim = Sim::default();
    sim.fixed.push((0xBFF8, 0x55));
    for p in 0..2u32 {
        sim.rf.insert((p, RR_TXAGC), 0x38);
        for (i, &r) in RTW8852B_BACKUP_RF_REGS.iter().enumerate() {
            sim.rf.insert((p, r), 0x200 + i as u32 + p);
        }
    }
    let mut kip = Kip(sim);
    let mut st = Dpk {
        gs: 0x5B,
        ..Dpk::default()
    };
    block_on(dpk::dpk(
        &mut kip,
        &mut Files,
        &mut RegMsg::new(),
        &Chan::ht20(6),
        [true, true],
        1,
        &mut st,
    ))
    .unwrap();
    let sim = kip.0;
    for p in 0..2usize {
        let b = st.bp[p][0];
        assert!(b.path_ok, "path {p}");
        // gain-loss 3: TX AGC 0x38 − 3
        assert_eq!(b.txagc, 0x35);
        assert_eq!(b.pwsf, 0x78);
        // DPD on: byte 3 = order << 1 | 1 (order 3 >> 0 = 3)
        let ch0a = sim.bb(R_DPD_CH0A + ((p as u32) << 8));
        assert_eq!(ch0a >> 24 & 1, 1);
        for (i, &r) in RTW8852B_BACKUP_RF_REGS.iter().enumerate() {
            assert_eq!(sim.rf[&(p as u32, r)], 0x200 + i as u32 + p as u32);
        }
        assert_eq!(
            Sim::f(sim.bb(R_P0_TSSI_TRK + ((p as u32) << 13)), B_P0_TSSI_TRK_EN),
            0
        );
    }
}
