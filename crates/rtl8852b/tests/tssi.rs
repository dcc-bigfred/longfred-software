//! WX2 TSSI on channel 6 against the common simulator: lists from the
//! driver tables (no element file), code word reports ready, the measured
//! alignment written, TSSI on, DE from the eFuse; the second run on the
//! channel reloads the cached alignment.
#![allow(clippy::unwrap_used)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::bb::EfuseGain;
use longfred_rtl8852b::chip_tables::{TSSI_CW_RPT_ADDR, TSSI_DE_MCS_20M};
use longfred_rtl8852b::h2creg::RegMsg;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::tables;
use longfred_rtl8852b::tssi::{self, Tssi};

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

#[test]
fn tssi_channel_6_aligns_enables_and_caches() {
    let mut sim = Sim::default();
    for p in 0..2 {
        // Code word ready, value 0x40.
        sim.fixed
            .push((TSSI_CW_RPT_ADDR[p], B_TSSI_CWRPT_RDY | 0x40));
    }
    let mut st = Tssi {
        thermal: [0x20, 0x21],
        ..Tssi::default()
    };
    st.mcs[0][2] = 5; // channel 6 → OFDM group 2
    let g = EfuseGain::default();
    let mut reg = RegMsg::new();
    block_on(tssi::tssi(
        &mut sim, &mut Files, &mut reg, 0, 6, &g, &mut st,
    ))
    .unwrap();
    assert_eq!(st.mode, [true, true]);
    assert_eq!(st.alignment_done, [true, true]);
    assert!(st.backup_by_ch[0][5].is_some() && st.backup_by_ch[1][5].is_some());
    // offset1 = 0x40 − (48 − 20)·2 − 0x40 + d1; d1 = 30 is 0x5630[29:20]
    // of `rtw8852b_tssi_align_a_2g_all_defs` (0x01EF27AF): −26.
    let alim1 = Sim::f(sim.bb(R_P0_TSSI_ALIM1), B_P1_TSSI_ALIM11);
    assert_eq!(alim1, (-26i32 as u32) & 0x3FF);
    assert_eq!(Sim::f(sim.bb(TSSI_DE_MCS_20M[0]), 0x003F_F000), 5);
    assert_eq!(Sim::f(sim.bb(R_P0_TSSI_AVG), B_P0_TSSI_EN), 1);
    assert_eq!(Sim::f(sim.bb(R_P0_TMETER), B_P0_TMETER), 0x20);
    // Again: the cached alignment, no PMAC frames.
    let before = sim
        .writes
        .iter()
        .filter(|(a, _)| *a == 0x10000 + R_PMAC_TX_CTRL)
        .count();
    block_on(tssi::tssi(
        &mut sim, &mut Files, &mut reg, 0, 6, &g, &mut st,
    ))
    .unwrap();
    let after = sim
        .writes
        .iter()
        .filter(|(a, _)| *a == 0x10000 + R_PMAC_TX_CTRL)
        .count();
    assert_eq!(before, after);
}
