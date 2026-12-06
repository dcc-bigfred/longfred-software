//! WX2 IQK on channel 6 against the common simulator: NCTL answers 0x55
//! with no failure flag, LO leakage results in range; checks the results
//! written back, the backups restored and the fail flags.
#![allow(clippy::unwrap_used)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_rtl8852b::channel::Chan;
use longfred_rtl8852b::chip_tables::RTW8852B_BACKUP_RF_REGS;
use longfred_rtl8852b::h2creg::RegMsg;
use longfred_rtl8852b::iqk::{self, Iqk};
use longfred_rtl8852b::regs::*;

#[test]
fn iqk_both_paths_pass_and_restore() {
    let mut sim = Sim::default();
    sim.fixed.push((0xBFF8, 0x55));
    for p in 0..2u32 {
        // LOK in range: core 0x10 / 0x10, vbuf 0x20 / 0x20.
        sim.rf.insert((p, RR_TXMO), (0x10 << 15) | (0x10 << 10));
        sim.rf.insert((p, RR_LOKVB), (0x20 << 14) | (0x20 << 4));
        for (i, &r) in RTW8852B_BACKUP_RF_REGS.iter().enumerate() {
            sim.rf.insert((p, r), 0x100 + i as u32 + p);
        }
    }
    let mut st = Iqk::default();
    block_on(iqk::iqk(
        &mut sim,
        &mut RegMsg::new(),
        &Chan::ht20(6),
        &mut st,
    ))
    .unwrap();
    assert_eq!(st.times, 2);
    assert_eq!(st.tx_fail, [false, false]);
    assert_eq!(st.rx_fail, [false, false]);
    assert_eq!(st.nb_txcfir, [0x4000_0000; 2]);
    assert_eq!(st.nb_rxcfir, [0x4000_0000; 2]);
    for p in 0..2u32 {
        assert_eq!(Sim::f(sim.bb(R_IQK_RES + (p << 8)), B_IQK_RES_TXCFIR), 0x5);
        assert_eq!(sim.bb(R_TXIQC + (p << 8)), 0x4000_0000);
        for (i, &r) in RTW8852B_BACKUP_RF_REGS.iter().enumerate() {
            assert_eq!(sim.rf[&(p, r)], 0x100 + i as u32 + p, "RF {r:#x} restored");
        }
    }
    assert_eq!(Sim::f(sim.bb(R_IQKCH), B_IQKCH_CH), 6);
}
