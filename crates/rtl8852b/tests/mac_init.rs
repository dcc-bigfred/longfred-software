//! WX2 MAC initialisation against a register file that answers the ready
//! bits (DLE, station scheduler, address CAM, BA CAM) and the HCI page
//! counters: normal quotas, flow control, filters, RX length, USB RX
//! aggregation and the offload H2C.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::dmac::DmacError;
use longfred_rtl8852b::fwdl::H2cOut;
use longfred_rtl8852b::h2c::H2c;
use longfred_rtl8852b::hci::{RegIo, shift_of};
use longfred_rtl8852b::mac_init::{self, MacError};
use longfred_rtl8852b::regs::*;

#[derive(Default)]
struct Sim {
    regs: HashMap<u32, u8>,
}

impl Sim {
    fn new() -> Self {
        let mut s = Self::default();
        s.w32(R_AX_WDE_INI_STATUS, 3);
        s.w32(R_AX_PLE_INI_STATUS, 3);
        s.w32(R_AX_CMAC_FUNC_EN, B_AX_CMAC_EN);
        // All public pages free.
        s.w32(R_AX_PUB_PAGE_INFO2, 210 << shift_of(B_AX_PUB_AVAL_PG_MASK));
        s
    }
    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }
    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }
    fn field(&self, a: u32, mask: u32) -> u32 {
        (self.r32(a) & mask) >> shift_of(mask)
    }
}

impl RegIo for Sim {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        let a = addr & !3;
        let v = self.r32(a);
        match a {
            R_AX_SS_CTRL if v & B_AX_SS_EN != 0 => self.w32(a, v | B_AX_SS_INIT_DONE_1),
            R_AX_ADDR_CAM_CTRL => self.w32(a, v & !B_AX_ADDR_CAM_CLR),
            R_AX_RESPBA_CAM_CTRL => self.w32(a, v & !B_AX_BACAM_RST_MASK),
            R_AX_WLAN_XTAL_SI_CTRL => self.w32(a, v & !B_AX_WL_XTAL_SI_CMD_POLL),
            _ => {}
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

struct Out<'a>(&'a mut Vec<Vec<u8>>);
impl H2cOut for Out<'_> {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        self.0.push(frame.to_vec());
        Ok(())
    }
}

#[test]
fn normal_quotas_flow_control_filters_and_usb() {
    let mut sim = Sim::new();
    let mut frames = Vec::new();
    let mut h2c = H2c::new();
    block_on(mac_init::init_after_fwdl(
        &mut sim,
        &mut Out(&mut frames),
        &mut h2c,
        3,
    ))
    .unwrap();
    // DLE, SCC: WDE 220 linked pages; PLE from 8 KiB unit 2, 1392 pages.
    assert_eq!(
        sim.field(R_AX_WDE_PKTBUF_CFG, B_AX_WDE_FREE_PAGE_NUM_MASK),
        220
    );
    assert_eq!(sim.field(R_AX_PLE_PKTBUF_CFG, B_AX_PLE_START_BOUND_MASK), 2);
    assert_eq!(
        sim.field(R_AX_PLE_PKTBUF_CFG, B_AX_PLE_FREE_PAGE_NUM_MASK),
        1392
    );
    assert_eq!(
        sim.field(R_AX_PLE_QTA6_CFG, B_AX_PLE_MIN_SIZE_MASK),
        178,
        "CMAC0 DMA"
    );
    assert_eq!(sim.field(R_AX_PLE_QTA6_CFG, B_AX_PLE_MAX_SIZE_MASK), 208);
    assert_eq!(
        sim.field(R_AX_WDE_QTA0_CFG, B_AX_WDE_MIN_SIZE_MASK),
        210,
        "HIF"
    );
    // Flow control: ACH0–3, B0MG, B0HI 18..210; the masked channels untouched.
    for ch in [0, 1, 2, 3, 8, 9] {
        let a = R_AX_ACH0_PAGE_CTRL + 4 * ch;
        assert_eq!(
            (
                sim.field(a, B_AX_MIN_PG_MASK),
                sim.field(a, B_AX_MAX_PG_MASK)
            ),
            (18, 210)
        );
    }
    assert_eq!(sim.r32(R_AX_ACH0_PAGE_CTRL + 4 * 4), 0);
    let fc = sim.r32(R_AX_HCI_FC_CTRL);
    assert_eq!(
        fc & (B_AX_HCI_FC_EN | B_AX_HCI_FC_CH12_EN),
        B_AX_HCI_FC_EN | B_AX_HCI_FC_CH12_EN
    );
    assert_eq!(sim.field(R_AX_HCI_FC_CTRL, B_AX_HCI_FC_MODE_MASK), 1, "STF");
    assert_eq!(sim.field(R_AX_CH_PAGE_CTRL, B_AX_PREC_PAGE_CH011_MASK), 9);
    // Functions, filters, RX length 127 pages × 128 B → 11966 / 512 = 23.
    assert_eq!(
        sim.r32(R_AX_DMAC_FUNC_EN) & B_AX_STA_SCH_EN,
        B_AX_STA_SCH_EN
    );
    assert_eq!(sim.r32(R_AX_MGNT_FLTR), RX_FLTR_FRAME_TO_HOST);
    assert_eq!(sim.field(R_AX_RX_FLTR_OPT, B_AX_RX_MPDU_MAX_LEN_MASK), 23);
    assert_eq!(
        sim.r32(R_AX_RX_FLTR_OPT) & !B_AX_RX_MPDU_MAX_LEN_MASK,
        DEFAULT_AX_RX_FLTR & !B_AX_RX_MPDU_MAX_LEN_MASK
    );
    assert_eq!(sim.r32(R_AX_PLCP_HDR_FLTR) & B_AX_VHT_SU_SIGB_CRC_CHK, 0);
    assert_eq!(
        sim.field(R_AX_TRXPTCL_RESP_0, B_AX_WMAC_SPEC_SIFS_OFDM_MASK),
        WMAC_SPEC_SIFS_OFDM_52B
    );
    assert_eq!(sim.r32(R_AX_SEC_ENG_CTRL) & B_AX_TX_PARTIAL_MODE, 0);
    // USB: 3 × 4 KiB aggregation, 32 µs.
    assert_eq!(sim.field(R_AX_RXAGG_0, B_AX_RXAGG_0_BUF_SZ_4K), 3);
    assert_eq!(sim.field(R_AX_RXAGG_0, B_AX_RXAGG_0_TIME_32US_TH), 32);
    assert_eq!(sim.r32(R_AX_RXAGG_0) & B_AX_RXAGG_0_EN, B_AX_RXAGG_0_EN);
    // BB/RF on, offload configuration sent.
    assert_eq!(sim.r32(R_AX_SYS_FUNC_EN) & 3, 3);
    assert_eq!(frames.len(), 1);
    assert_eq!(h2c.seq(), 1);
}

#[test]
fn page_counters_that_do_not_add_up_fail() {
    let mut sim = Sim::new();
    sim.w32(R_AX_PUB_PAGE_INFO2, 0);
    let mut frames = Vec::new();
    let r = block_on(mac_init::init_after_fwdl(
        &mut sim,
        &mut Out(&mut frames),
        &mut H2c::new(),
        3,
    ));
    assert_eq!(r, Err(MacError::Dmac(DmacError::Hfc)));
}
