//! WX2 whole start against one simulated 8852B: power state machine and
//! crystal SI, WCPU boot (H2C / FWDL path, ready status), DLE / scheduler /
//! CAM ready bits, HCI page counters, RF behind SWSI, NCTL and DACK done
//! bits, register messages — then probe → start → channel 6 → RFK.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

mod axsim;
mod common;

use axsim::{Files, Io, Out};
use common::Sim;
use embassy_futures::block_on;
use longfred_rtl8852b::channel::Chan;
use longfred_rtl8852b::chip;
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::role;

#[test]
fn probe_start_channel_6_and_rfk() {
    let (chip_rc, mut files, info) = axsim::boot();
    let mut radio = block_on(chip::start(
        &mut Io(&chip_rc),
        &mut Out(&chip_rc),
        &mut files,
        info,
        3,
    ))
    .unwrap();
    assert!(radio.rfk.dack.done);
    // Offload configuration and the RF register pages reached the firmware.
    assert!(chip_rc.borrow().h2c.len() >= 3);
    block_on(chip::set_channel::<_, Out, _>(
        &mut Io(&chip_rc),
        &mut files,
        &mut radio,
        Chan::ht20(6),
    ))
    .unwrap();
    assert_eq!(radio.tssi.mode, [true, true]);
    block_on(chip::rfk_channel::<_, Out, _>(
        &mut Io(&chip_rc),
        &mut files,
        &mut radio,
    ))
    .unwrap();
    assert_eq!(radio.iqk.times, 2);
    assert!(radio.tssi.alignment_done[0]);
    // station role, association (AID 1, all 2.4 GHz rates), link down
    block_on(chip::add_station::<_, _, Files>(
        &mut Io(&chip_rc),
        &mut Out(&chip_rc),
        &mut radio,
    ))
    .unwrap();
    block_on(chip::associated::<_, _, Files>(
        &mut Io(&chip_rc),
        &mut Out(&chip_rc),
        &mut radio,
        1,
        &role::RaPeer {
            rates: 0xFFF,
            ht: None,
        },
        100,
        1,
    ))
    .unwrap();
    {
        let c = chip_rc.borrow();
        assert_eq!(
            Sim::f(c.sim.r32(R_AX_PORT_CFG_P0), B_AX_NET_TYPE_MASK),
            2,
            "INFRA"
        );
        assert_eq!(
            Sim::f(c.sim.r32(R_AX_BCN_SPACE_CFG_P0), B_AX_BCN_SPACE_MASK),
            100
        );
    }
    block_on(chip::leave::<_, _, Files>(
        &mut Io(&chip_rc),
        &mut Out(&chip_rc),
        &mut radio,
    ))
    .unwrap();
    assert_eq!(radio.vif.net_type, 0);
    let c = chip_rc.borrow();
    assert_eq!(Sim::f(c.sim.r32(R_AX_RXAGG_0), B_AX_RXAGG_0_BUF_SZ_4K), 3);
    assert_eq!(Sim::f(c.sim.bb(R_MAC_PIN_SEL), B_CH_IDX_SEG0), 6);
}
