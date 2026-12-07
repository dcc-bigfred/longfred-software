//! WX2 dynamic mechanism set-up (`rtw89_phy_dm_init` on the 8852B)
//! against the common simulator: thermal average, environment monitor
//! thresholds, PHY status bitmaps, DIG reset, CFO crystal cap, EDCCA.
#![allow(clippy::unwrap_used)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_rtl8852b::dm::{self, Dig, EwmaThermal};
use longfred_rtl8852b::ops::{Op, run};
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;

#[test]
fn dm_init_writes_the_set_up() {
    let mut sim = Sim::default();
    for p in 0..2 {
        sim.rf.insert((p, RR_TM), 0x20 << 1);
    }
    // CCK and HE packet bitmaps with the path IEs set
    let page = |i: u32| R_PHY_STS_BITMAP_ADDR_START + ((i - 1) << 2);
    sim.w32(CR_BASE + page(11), 0xFF);
    sim.w32(CR_BASE + page(15), 0xFF);
    let mut d = block_on(dm::stat_init(&mut sim)).unwrap();
    assert_eq!((d.thermal[0].read(), d.last_thermal_max), (0x20, 0x20));
    assert_eq!(Sim::f(sim.rf[&(1, RR_TM)], RR_TM_TRI), 1);
    block_on(dm::init(&mut sim, &mut d, 0xBA, 1)).unwrap();

    // IFS-CLM: 64 µs ×4 in 32 µs units
    assert_eq!((d.ifs_th_l, d.ifs_th_h), ([0, 3, 9, 33], [2, 8, 32, 128]));
    assert_eq!(Sim::f(sim.bb(R_IFS_T4), B_IFS_T4_TH_HIGH_MSK), 128);
    assert_eq!(Sim::f(sim.bb(R_IFS_T2), B_IFS_T2_TH_LOW_MSK), 3);
    assert_eq!(Sim::f(sim.bb(R_IFS_T3), B_IFS_T3_EN_MSK), 1);
    assert_eq!(
        sim.bb(R_CCX) & 0x77,
        B_CCX_EN_MSK | B_CCX_TRIG_OPT_MSK | B_MEASUREMENT_TRIG_MSK
    );
    // PHY status: no reports on fail / break; CCK: path IEs off, IE01 on;
    // HE: IE20 on (bitmap pages after RSVD_9 move down by one)
    let plcp = sim.bb(R_PLCP_HISTOGRAM);
    assert_eq!(plcp & 0xC, B_STS_DIS_TRIG_BY_FAIL | B_STS_DIS_TRIG_BY_BRK);
    assert_eq!(sim.bb(page(11)), 0x0F);
    assert_eq!(sim.bb(page(15)), 0x0F | 1 << 20);
    assert_eq!(
        sim.bb(R_PHY_STS_BITMAP_ADDR_START + (6 << 2)),
        1 << 13,
        "HE MU"
    );
    assert_eq!(
        sim.bb(R_PHY_STS_BITMAP_ADDR_START + (9 << 2)),
        1 << 13 | 1 << 1,
        "trigger base"
    );
    // DIG reset: OFDM PD 0, CCK lower bound −18 − 110 = −128 (cut B)
    assert_eq!(
        Sim::f(sim.bb(R_BMODE_PDTH_V1), B_BMODE_PDTH_LOWER_BOUND_MSK_V1),
        0x80
    );
    assert_eq!(Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_LOWER_BOUND_MSK), 0);
    assert_eq!(d.dig.fa_th, [196, 352, 440, 528]);
    // CFO: eFuse cap 0x3A on XO / XI, bounds ±64
    assert_eq!((sim.xtal[&5], sim.xtal[&4]), (0x3A, 0x3A));
    assert_eq!(
        (d.cfo.crystal_cap, d.cfo.x_cap_ub, d.cfo.x_cap_lb),
        (0x3A, 0x7A, 1)
    );
    assert_eq!(Sim::f(sim.bb(R_DCFO_WEIGHT), B_DCFO_WEIGHT_MSK), 8);
    assert_eq!(Sim::f(sim.bb(R_DCFO_OPT), B_DCFO_OPT_EN), 1);
    assert_eq!(sim.r32(R_AX_PWR_UL_CTRL2) & B_AX_PWR_UL_CFO_MASK, 6);
    assert_eq!(
        Sim::f(sim.bb(R_TX_COLLISION_T2R_ST), B_TX_COLLISION_T2R_ST_M),
        0x29
    );
}

#[test]
fn dig_pd_thresholds() {
    let mut dig = Dig {
        igi_rssi: 60,
        ..Dig::default()
    };
    let mut sim = Sim::default();
    // rssi 50, 20 MHz: under region 23; OFDM (50 − 23 − 8) / 2 = 9; CCK
    // 50 − 23 − 110 = −83
    let ops = dig.dyn_pd_th(50, true, false, true);
    block_on(run(&mut sim, &ops)).unwrap();
    assert_eq!(Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_LOWER_BOUND_MSK), 9);
    assert_eq!(
        Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1),
        1
    );
    assert_eq!(
        Sim::f(sim.bb(R_BMODE_PDTH_V1), B_BMODE_PDTH_LOWER_BOUND_MSK_V1),
        0xAD
    );
    assert_eq!((dig.bak_dig, dig.dyn_pd_th_max), (9, 60));
    // 40 MHz: under region 26 → 8; no CCK PD on cut A
    let ops = dig.dyn_pd_th(50, true, true, false);
    assert_eq!(ops[2], Op::Delay(0));
    block_on(run(&mut sim, &ops)).unwrap();
    assert_eq!(Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_LOWER_BOUND_MSK), 8);
}

#[test]
fn thermal_average() {
    let mut e = EwmaThermal::default();
    e.add(32);
    assert_eq!(e.read(), 32);
    e.add(36); // (32·16·3 + 36·16) / 4 = 33·16
    assert_eq!(e.read(), 33);
}

fn started() -> (Sim, longfred_rtl8852b::dm::Dm) {
    let mut sim = Sim::default();
    for p in 0..2 {
        sim.rf.insert((p, RR_TM), 0x20 << 1);
    }
    let mut d = block_on(dm::stat_init(&mut sim)).unwrap();
    block_on(dm::init(&mut sim, &mut d, 0x3A, 1)).unwrap();
    (sim, d)
}

#[test]
fn track_env_dig_edcca() {
    let (mut sim, mut d) = started();
    // counters done, OFDM false alarms 5938 in the 1900 ms period
    sim.set_bits.push((R_IFSCNT, B_IFSCNT_DONE_MSK));
    sim.fixed
        .push((R_IFS_CLM_FA, 5938 << B_IFS_CLM_OFDM_FA_MSK.trailing_zeros()));
    let dpk = longfred_rtl8852b::dpk::Dpk::default();
    let inp = dm::TrackInput {
        linked: true,
        rssi_min: 120,
        bw40: false,
        tssi: [false; 2],
    };
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    // period: 1900 ms → 32 µs unit, 475000 >> 3
    assert_eq!((d.ccx_period, d.ccx_unit), (59375, 3));
    assert_eq!(Sim::f(sim.bb(R_IFS_COUNTER), B_IFS_CLM_PERIOD_MSK), 59375);
    assert_eq!(Sim::f(sim.bb(R_IFS_COUNTER), B_IFS_COUNTER_CLR_MSK), 1);
    // first link: fa_th 2G, no FA yet (period was 0): igi 60
    assert_eq!((d.dig.igi_rssi, d.dig.igi_fa_rssi), (60, 60));
    assert_eq!(d.dig.fa_th, [22, 44, 66, 88]);
    // EDCCA: 60 − 110 + 128 − 3 = 75
    assert_eq!(Sim::f(sim.bb(R_SEG0R_EDCCA_LVL_V1), B_EDCCA_LVL_MSK0), 75);
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    // 100 ‰ false alarms → level 4, offset 8: igi 68 in [50, 75]
    assert_eq!(d.ofdm_fa_permil, 100);
    assert_eq!(
        (d.dig.noisy_lv, d.dig.fa_rssi_ofst, d.dig.igi_fa_rssi),
        (4, 8, 68)
    );
    // PD from min(68, 60): (60 − 23 − 8) / 2; SDAGC since 68 > 60
    assert_eq!(
        Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_LOWER_BOUND_MSK),
        14
    );
    assert_eq!(
        Sim::f(
            sim.bb(R_PATH1_S20_FOLLOW_BY_PAGCUGC_V2),
            B_PATH1_S20_FOLLOW_BY_PAGCUGC_EN_MSK
        ),
        1
    );
    let off = dm::TrackInput {
        linked: false,
        rssi_min: u8::MAX,
        ..inp
    };
    block_on(dm::track(&mut sim, &mut d, &dpk, &off)).unwrap();
    assert_eq!(Sim::f(sim.bb(R_SEG0R_EDCCA_LVL_V1), B_EDCCA_LVL_MSK3), 249);
    assert_eq!(d.dig.fa_th, [196, 352, 440, 528]);
}

#[test]
fn track_cfo_moves_the_crystal_and_back() {
    let (mut sim, mut d) = started();
    let dpk = longfred_rtl8852b::dpk::Dpk::default();
    let inp = dm::TrackInput {
        linked: true,
        rssi_min: 120,
        bw40: false,
        tssi: [false; 2],
    };
    for _ in 0..10 {
        d.cfo_parse(40);
    }
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    // average 40 (> 12): one step up; DCFO (40·1024 − 8·1024) / 625
    assert_eq!((d.cfo.crystal_cap, d.cfo.x_cap_ofst), (0x3B, 1));
    assert_eq!(sim.xtal[&4], 0x3B);
    assert_eq!(Sim::f(sim.bb(R_DCFO_COMP_S0), B_DCFO_COMP_S0_MSK), 52);
    assert_eq!(d.cfo.packet_count, 0);
    let off = dm::TrackInput {
        linked: false,
        ..inp
    };
    block_on(dm::track(&mut sim, &mut d, &dpk, &off)).unwrap();
    assert_eq!((d.cfo.crystal_cap, sim.xtal[&5]), (0x3A, 0x3A));
}

#[test]
fn track_dpk_follows_the_temperature() {
    let (mut sim, mut d) = started();
    let mut dpk = longfred_rtl8852b::dpk::Dpk::default();
    dpk.bp[0][0].ch = 6;
    dpk.bp[0][0].ther_dpk = 0x24;
    dpk.bp[0][0].pwsf = 0x78;
    sim.w32(CR_BASE + R_TXAGC_BB, 0x10);
    let inp = dm::TrackInput {
        linked: true,
        rssi_min: 120,
        bw40: false,
        tssi: [false; 2],
    };
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    // 4 steps cooler than at calibration: ×3/2 = 6
    assert_eq!(Sim::f(sim.bb(R_DPD_BND), B_DPD_BND_0), 0x7E);
    assert_eq!(Sim::f(sim.bb(R_DPD_BND), B_DPD_BND_1), 0x7E);
    // path B: no TX AGC → untouched
    assert_eq!(sim.bb(R_DPD_BND + 0x100), 0);
}

#[test]
fn scan_edcca_tssi_and_dig_bypass() {
    let (mut sim, mut d) = started();
    let lvl = |sim: &Sim, m| Sim::f(sim.bb(R_SEG0R_EDCCA_LVL_V1), m);
    let dpk = longfred_rtl8852b::dpk::Dpk::default();
    let inp = dm::TrackInput {
        linked: true,
        rssi_min: 120,
        bw40: false,
        tssi: [false; 2],
    };
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    assert_eq!(lvl(&sim, B_EDCCA_LVL_MSK1), 75);
    // scan: levels saved and at maximum, then back
    block_on(dm::config_edcca(&mut sim, &mut d, true)).unwrap();
    assert_eq!(lvl(&sim, B_EDCCA_LVL_MSK0), 249);
    assert_eq!(lvl(&sim, B_EDCCA_LVL_MSK3), 249);
    block_on(dm::config_edcca(&mut sim, &mut d, false)).unwrap();
    assert_eq!(lvl(&sim, B_EDCCA_LVL_MSK0), 75);
    assert_eq!(lvl(&sim, B_EDCCA_LVL_MSK3), 75);
    // TSSI after the scan: offsets 0xC0, alignment of path B written back
    let mut st = longfred_rtl8852b::tssi::Tssi::default();
    st.alignment_done[1] = true;
    st.alignment_value[1] = [1, 2, 3, 4];
    block_on(longfred_rtl8852b::tssi::scan_end(&mut sim, &st)).unwrap();
    assert_eq!(Sim::f(sim.bb(R_P0_TSSI_TRK), B_P0_TSSI_OFT), 0xC0);
    assert_eq!(Sim::f(sim.bb(R_P1_TSSI_TRK), B_P1_TSSI_OFT_EN), 1);
    assert_eq!(sim.bb(R_P0_TSSI_ALIM1 + 0x2000), 1);
    assert_eq!(sim.bb(R_P0_TSSI_ALIM3 + 0x2000), 2);
    assert_eq!(sim.bb(R_P0_TSSI_ALIM4 + 0x2000), 4);
    assert_eq!(sim.bb(R_P0_TSSI_ALIM1), 0, "path A not aligned");
    // the first DIG run after a scan is skipped
    d.dig.bypass_dig = true;
    d.dig.igi_fa_rssi = 1;
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    assert_eq!((d.dig.bypass_dig, d.dig.igi_fa_rssi), (false, 1));
}

#[test]
fn dig_paused_while_joining() {
    let (mut sim, mut d) = started();
    let dpk = longfred_rtl8852b::dpk::Dpk::default();
    let inp = dm::TrackInput {
        linked: true,
        rssi_min: 120,
        bw40: false,
        tssi: [false; 2],
    };
    block_on(dm::dig_ctrl(&mut sim, &mut d, true, false, false)).unwrap();
    assert_eq!(
        Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1),
        0
    );
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    assert_eq!(d.dig.igi_fa_rssi, 0, "DIG skipped while paused");
    block_on(dm::dig_ctrl(&mut sim, &mut d, false, false, true)).unwrap();
    assert_eq!(
        Sim::f(sim.bb(R_SEG0R_PD_V1), B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1),
        1
    );
    block_on(dm::track(&mut sim, &mut d, &dpk, &inp)).unwrap();
    assert_eq!(d.dig.igi_fa_rssi, 60);
}
