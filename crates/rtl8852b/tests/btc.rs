//! WX2 BT coexistence for a Wi-Fi-only dongle against the common simulator
//! with an LTE indirect port: PTA set-up, antenna grant to WL, the firmware
//! tables and policy (format of firmware 0.29.29.x), scoreboard.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

mod common;

use std::collections::HashMap;

use common::Sim;
use embassy_futures::block_on;
use longfred_rtl8852b::btc;
use longfred_rtl8852b::fwdl::{H2cOut, TXWD_BODY_LEN};
use longfred_rtl8852b::h2c::H2c;
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::phy_init::CR_BASE;
use longfred_rtl8852b::regs::*;

/// The common simulator plus the LTE registers behind `R_AX_LTE_CTRL`.
struct Lte {
    sim: Sim,
    lte: HashMap<u32, u32>,
}

impl RegIo for Lte {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        self.sim.read(addr, buf).await
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        self.sim.write(addr, data).await?;
        if addr == R_AX_LTE_CTRL {
            let v = self.sim.r32(addr);
            let off = v & 0xFFFF;
            if v >> 24 == 0xC0 {
                let w = self.sim.r32(R_AX_LTE_WDATA);
                self.lte.insert(off, w);
            } else {
                let r = *self.lte.get(&off).unwrap_or(&0);
                self.sim.w32(R_AX_LTE_RDATA, r);
            }
            // port ready again (R_AX_LTE_CTRL + 3, bit 5)
            self.sim.w32(addr, v | 1 << 29);
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

/// (func, dack, payload) of each H2C.
#[derive(Default)]
struct Cmds(Vec<(u8, bool, Vec<u8>)>);

impl H2cOut for Cmds {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        let h = &frame[TXWD_BODY_LEN..];
        let h0 = u32::from_le_bytes(h[..4].try_into().unwrap());
        let h1 = u32::from_le_bytes(h[4..8].try_into().unwrap());
        assert_eq!((h0 & 3, (h0 >> 2) & 0x3F), (2, 0x10), "OUTSRC / BTFC_SET");
        let len = (h1 & 0x3FFF) as usize - 8;
        self.0
            .push(((h0 >> 8) as u8, h1 & (1 << 15) != 0, h[8..8 + len].to_vec()));
        Ok(())
    }
}

#[test]
fn wifi_only_coexistence() {
    let mut io = Lte {
        sim: Sim::default(),
        lte: HashMap::from([(R_AX_LTE_SW_CFG_2, 0xFFFF)]),
    };
    io.sim.w32(R_AX_LTE_CTRL, 1 << 29);
    io.sim.w32(R_AX_SCOREBOARD, 0x7E00_0000);
    io.sim.w32(R_AX_GPIO_MUXCFG, 0x04C0);
    let mut out = Cmds::default();
    let mut h2c = H2c::new();
    block_on(btc::init(&mut io, &mut out, &mut h2c, 1, 1)).unwrap();
    let s = &io.sim;

    // PTA: RTK mode, inner direction, grant to WL, control path WL, PLT
    assert_eq!(io.lte[&R_AX_LTE_SW_CFG_2], 0x100, "only WL_RX_CTRL kept");
    assert_eq!(io.lte[&R_AX_LTE_SW_CFG_1], 0x7700_7700);
    let mux = s.r32(R_AX_GPIO_MUXCFG);
    assert_eq!(mux & 0xFF, B_AX_ENBT, "BT mode 0 / 3, ENBT");
    assert_eq!((mux >> 8) & 0x06, 0x02, "inner direction");
    assert_eq!(s.r32(R_AX_TDMA_MODE) & 1, 1);
    assert_eq!(s.r32(R_AX_BT_COEX_CFG_5) & 0x3F, 5);
    assert_eq!(s.r32(R_AX_SYS_SDIO_CTRL) & (1 << 26), 1 << 26);
    assert_eq!(s.r32(R_AX_BT_PLT) & 0xFFFF, 0x0111);
    assert_eq!(s.r32(R_BTC_BREAK_TABLE), 0xF0FF_FFFF);
    assert_eq!(s.r32(R_AX_CSR_MODE) & 0x1_000C, 0x1_000C);
    assert_eq!(s.r32(R_BTC_BT_COEX_MSK_TABLE) & 8, 8);
    // TRX mask of the shared antenna: path B TX group last
    assert_eq!(s.rf[&(1, RR_LUTWD0)], 0x55F);
    assert_eq!(s.rf[&(1, RR_LUTWE)], 0);
    // pre-AGC off (rtw8852bx_btc_preagc_dis_defs)
    assert_eq!(s.r32(CR_BASE + 0x4AD4), 0x60);
    // scoreboard: toggle, WL active / on / BT log, FW half TP_MAJOR (7 bits)
    assert_eq!(s.r32(R_AX_SCOREBOARD), 0xFF00_4003);

    // INIT, CTRL, slots, registers, policy, 14 reports, role
    let funcs: Vec<u8> = out.0.iter().map(|c| c.0).collect();
    let mut want = vec![5, 5, 1, 2, 3];
    want.extend([0; 14]);
    want.push(5);
    assert_eq!(funcs, want);
    assert_eq!(out.0[0].2, btc::drv_init(1, 1));
    assert_eq!(out.0[0].2, [0, 12, 0, 2, 10, 0, 1, 1, 2, 0, 6, 2, 0, 0]);
    assert!(
        !out.0[0].1 && out.0[2].1,
        "DRV_INFO without, tables with dack"
    );
    assert_eq!(out.0[1].2, [6, 4, 0, 0, 0, 0]);
    let slots = &out.0[2].2;
    assert_eq!((slots.len(), slots[0], slots[1]), (146, 1, 18));
    assert_eq!(&slots[2..10], &[100, 0, 0x55, 0x55, 0x55, 0x55, 0, 0]);
    assert_eq!(out.0[3].2.len(), 130);
    assert_eq!(
        &out.0[3].2[2 + 12 * 8..2 + 13 * 8],
        &[1, 0, 4, 0, 0x80, 9, 0, 0]
    );
    let pol = &out.0[4].2;
    assert_eq!(pol.len(), 230);
    assert_eq!(
        &pol[..26],
        &[
            0, 12, 3, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 10, 1, 0, 100, 0, 0x55, 0x55, 0x55, 0xE5,
            0, 0
        ]
    );
    let rpt: Vec<u8> = out.0[5..19].iter().map(|c| c.2[5]).collect();
    assert_eq!(rpt, [1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(out.0[5].2[..5], [5, 0, 0, 0, 0]);
    let role = &out.0[19].2;
    assert_eq!((role.len(), role[0], role[1]), (66, 1, 64));
    assert!(role[2..].iter().all(|&b| b == 0));
}

#[test]
fn antenna_layout_and_grant() {
    assert!(btc::shared_antenna(1) && btc::shared_antenna(3) && btc::shared_antenna(0));
    assert!(!btc::shared_antenna(2));
    assert_eq!(btc::gnt_wl_only(), 0x7700_7700);
    assert_eq!(btc::drv_init(2, 1)[2..4], [1, 3]);
    assert_eq!(btc::drv_init(2, 1)[8], 0);
}
