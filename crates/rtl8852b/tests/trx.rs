//! WX3 TX descriptors: management and data frames, queue / DMA channel /
//! endpoint mapping of the RTL8852BU.
#![allow(clippy::unwrap_used)]

use longfred_rtl8852b::trx::{self, DESC_LEN, TxDesc, bulkout_index, ch_dma, dma, qsel};

fn dw(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

#[test]
fn probe_request_descriptor() {
    // probe request, broadcast, sequence 0x123
    let mut f = [0u8; 40];
    f[0] = 0x40;
    f[4..10].fill(0xFF);
    f[22..24].copy_from_slice(&(0x123u16 << 4).to_le_bytes());
    let d = TxDesc::mgmt(&f, 0, trx::RATE_CCK1);
    let mut out = [0u8; 128];
    let n = trx::frame(&d, &f, &mut out).unwrap();
    assert_eq!(n, DESC_LEN + 40);
    let w0 = dw(&out, 0);
    assert_eq!((w0 >> 16) & 0xF, u32::from(dma::B0MG));
    assert_eq!(w0 & (1 << 22), 1 << 22, "WD info");
    assert_eq!(w0 & (1 << 10), 1 << 10, "STF mode (USB)");
    assert_eq!(w0 & (1 << 7), 1 << 7, "WD page");
    assert_eq!(w0 & 0xF, 1 << 2 | 1, "HW SSN sel / mode 1");
    let w2 = dw(&out, 2);
    assert_eq!((w2 >> 17) & 0x3F, u32::from(qsel::B0_MGMT));
    assert_eq!(w2 & 0x3FFF, 40);
    assert_eq!(dw(&out, 3) & 0xFFF, 0x123);
    let i0 = dw(&out, 6);
    assert_eq!(
        i0 & (1 << 30 | 1 << 10),
        1 << 30 | 1 << 10,
        "fixed rate, no fallback"
    );
    assert_eq!((i0 >> 16) & 0x1FF, 0, "CCK 1M");
    assert_eq!(dw(&out, 10), 1 << 31, "broadcast: hardware RTS only");
    assert_eq!(&out[DESC_LEN..n], &f);
    assert_eq!(bulkout_index(d.ch_dma), Some(0));
}

#[test]
fn qos_data_descriptor() {
    // QoS data To-DS, TID 6
    let mut f = [0u8; 60];
    f[0] = 0x88;
    f[1] = 0x01;
    f[24] = 6;
    let d = TxDesc::data(&f, 6, 0, trx::RATE_OFDM6, false);
    assert_eq!((d.qsel, d.ch_dma), (qsel::VO_0, dma::ACH3));
    assert_eq!(bulkout_index(d.ch_dma), Some(6));
    let mut out = [0u8; DESC_LEN];
    d.fill(&mut out);
    let w0 = dw(&out, 0);
    assert_eq!((w0 >> 11) & 0x1F, 13, "26-byte QoS header in 2-byte units");
    assert_eq!(w0 & 0xF, 0, "sequence by mac80211 (here the SME)");
    let w2 = dw(&out, 2);
    assert_eq!(w2 & (1 << 23), 0, "TID 6: no TID indicate");
    assert_eq!((dw(&out, 7) >> 16) & 0x1FF, 4, "lowest retry rate OFDM 6M");
    assert_eq!(dw(&out, 10), 1 << 31 | 1 << 27, "unicast: RTS");
    // EAPOL breaks aggregation; TID 3 → BE with TID indicate
    let e = TxDesc::data(&f, 3, 0, trx::RATE_CCK1, true);
    e.fill(&mut out);
    assert_eq!(dw(&out, 3) & (1 << 13), 1 << 13);
    assert_eq!(dw(&out, 2) & (1 << 23), 1 << 23);
    assert_eq!(e.ch_dma, dma::ACH0);
}

#[test]
fn queue_mapping() {
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 6, 7].map(trx::qsel_of_tid),
        [0, 1, 1, 0, 2, 2, 3, 3]
    );
    assert_eq!(ch_dma(qsel::B0_HI), dma::B0HI);
    assert_eq!(bulkout_index(dma::H2C), Some(2));
    assert_eq!(bulkout_index(5), None);
    assert_eq!(trx::header_len(&[0x08, 0x03]), 30, "4 addresses");
}
