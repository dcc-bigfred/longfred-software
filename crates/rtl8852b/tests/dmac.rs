//! WX1 DMAC pre-init for the firmware download against a register file.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::dmac::{self, DmacError};
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::regs::*;

#[derive(Default)]
struct Regs(HashMap<u32, u8>);

impl Regs {
    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.0.get(&(a + i)).unwrap_or(&0)))
    }
    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.0.insert(a + i as u32, b);
        }
    }
}

impl RegIo for Regs {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.0.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.0.insert(addr + i as u32, *b);
        }
        Ok(())
    }
    async fn delay_us(&mut self, _us: u32) {}
}

#[test]
fn firmware_download_quotas_and_flow_control() {
    let mut r = Regs::default();
    r.w32(R_AX_WDE_INI_STATUS, 3);
    r.w32(R_AX_PLE_INI_STATUS, 3);
    r.w32(R_AX_USB_WLAN0_1, B_AX_USBRX_RST | B_AX_USBTX_RST);
    block_on(dmac::pre_init_for_fwdl(&mut r)).unwrap();
    assert_eq!(
        r.r32(R_AX_DMAC_FUNC_EN),
        0x64C4_0000,
        "MAC, DMAC, dispatcher, buffer, WDE, PLE"
    );
    assert_eq!(
        r.r32(R_AX_DMAC_CLK_EN),
        0x0484_0000,
        "dispatcher, WDE, PLE clocks"
    );
    assert_eq!(
        r.r32(R_AX_WDE_PKTBUF_CFG),
        0,
        "64-byte pages, bound 0, no linked pages"
    );
    assert_eq!(
        r.r32(R_AX_PLE_PKTBUF_CFG),
        0x0040_0801,
        "128-byte pages, bound 8, 64 pages"
    );
    assert_eq!(
        [
            R_AX_WDE_QTA0_CFG,
            R_AX_WDE_QTA1_CFG,
            R_AX_WDE_QTA3_CFG,
            R_AX_WDE_QTA4_CFG
        ]
        .map(|a| r.r32(a)),
        [0, 2, 0, 0]
    );
    assert_eq!(r.r32(R_AX_PLE_QTA2_CFG), 0x0010_0010, "C2H 16");
    assert_eq!(r.r32(R_AX_PLE_QTA3_CFG), 0x0030_0030, "H2C 48");
    assert_eq!(r.r32(R_AX_PLE_QTA6_CFG), 0);
    assert_eq!(r.r32(R_AX_CH_PAGE_CTRL), 0x0020_0000, "H2C pre-cost 32");
    assert_eq!(
        r.r32(R_AX_HCI_FC_CTRL),
        0x408,
        "H2C full cond 1, CH12 flow control only"
    );
    assert_eq!(r.r32(R_AX_HCI_FUNC_EN), 3, "HCI TX/RX DMA");
    assert_eq!(r.r32(R_AX_USB_HOST_REQUEST_2), B_AX_R_USBIO_MODE);
    assert_eq!(r.r32(R_AX_USB_WLAN0_1), 0, "USB TX/RX out of reset");
}

#[test]
fn dle_not_ready_is_reported() {
    let mut r = Regs::default();
    r.w32(R_AX_PLE_INI_STATUS, 3);
    assert_eq!(
        block_on(dmac::pre_init_for_fwdl(&mut r)),
        Err(DmacError::DleNotReady("WDE"))
    );
}
