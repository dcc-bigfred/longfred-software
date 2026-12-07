//! TX / RX descriptors of the 8821A over USB (rtw88 `tx.c`, `rx.c`,
//! `usb.c`, `rtw88xxa.c` phy status). Pure functions, host-tested.
//!
//! - TX: 40-byte descriptor in front of the 802.11 frame, XOR checksum of
//!   its first 16 half-words, one frame per bulk transfer (no TX
//!   aggregation), endpoint from the queue select and the bulk-OUT count
//!   (`rqpn_table_8821a`);
//! - RX: a bulk-IN transfer carries several packets, each a 24-byte
//!   descriptor, optional phy status (`drv_info`), shift, the frame with FCS,
//!   padded to 8 bytes.

use crate::mac_init::rqpn;

pub const TX_DESC_LEN: usize = 40;
pub const RX_DESC_LEN: usize = 24;
/// `PHY_STATUS_SIZE` in 8-byte units (`drv_info_sz`).
const PHY_STATUS_UNITS: u32 = 4;
const FCS_LEN: usize = 4;
/// `IEEE80211_MAX_MPDU_LEN_VHT_11454`.
const MAX_MPDU: usize = 11_454;

/// `TX_DESC_QSEL_*`.
pub mod qsel {
    pub const TID0: u8 = 0;
    pub const BEACON: u8 = 16;
    pub const HIGH: u8 = 17;
    pub const MGMT: u8 = 18;
    pub const H2C: u8 = 19;
}

/// `RTW_RATEID_*` used by a 1T1R station.
pub mod rate_id {
    pub const BGN_40M_1SS: u8 = 1;
    pub const BGN_20M_1SS: u8 = 3;
    pub const GN_N1SS: u8 = 5;
    pub const BG: u8 = 6;
    pub const G: u8 = 7;
    pub const B_20M: u8 = 8;
    pub const ARFR1_AC_1SS: u8 = 10;
    pub const ARFR2_AC_2G_1SS: u8 = 11;
}

/// `DESC_RATE*` (rate codes of descriptors and `RA_INFO`).
pub mod rate {
    pub const R1M: u8 = 0x00;
    pub const R11M: u8 = 0x03;
    pub const R6M: u8 = 0x04;
    pub const R24M: u8 = 0x08;
    pub const R54M: u8 = 0x0B;
    pub const MCS7: u8 = 0x13;
    pub const VHT1SS_MCS7: u8 = 0x33;
    pub const VHT1SS_MCS8: u8 = 0x34;
    pub const VHT1SS_MCS9: u8 = 0x35;
    /// `DESC_RATE_MAX`.
    pub const MAX: u8 = 0x54;
}

/// `struct rtw_tx_pkt_info` (fields the station uses).
#[allow(
    clippy::struct_excessive_bools,
    reason = "descriptor flags as in the driver"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TxInfo {
    pub qsel: u8,
    pub mac_id: u8,
    pub rate_id: u8,
    pub rate: u8,
    pub use_rate: bool,
    pub dis_rate_fallback: bool,
    pub bmc: bool,
    pub dis_qselseq: bool,
    pub en_hwseq: bool,
    /// Sequence number of the frame (data; management uses the hardware).
    pub seq: u16,
    /// 0 none, 1 WEP/TKIP, 3 CCMP.
    pub sec_type: u8,
    pub rts: bool,
    /// `RTW_CHANNEL_WIDTH_*` of the data rate (0 = 20 MHz).
    pub bw: u8,
    pub ldpc: bool,
    /// NAV from the frame's duration field (PS-Poll template).
    pub nav_use_hdr: bool,
    /// BT null (`QoS Null` template).
    pub bt_null: bool,
}

impl TxInfo {
    /// Management frame (`rtw_tx_mgmt_pkt_info_update` with the lowest rate:
    /// 1 Mb/s on 2.4 GHz, 6 Mb/s on 5 GHz; hardware sequence numbers).
    #[must_use]
    pub const fn mgmt(mac_id: u8, g5: bool) -> Self {
        Self {
            qsel: qsel::MGMT,
            mac_id,
            rate_id: if g5 { rate_id::G } else { rate_id::B_20M },
            rate: if g5 { rate::R6M } else { rate::R1M },
            use_rate: true,
            dis_rate_fallback: true,
            bmc: false,
            dis_qselseq: true,
            en_hwseq: true,
            seq: 0,
            sec_type: 0,
            rts: false,
            bw: 0,
            ldpc: false,
            nav_use_hdr: false,
            bt_null: false,
        }
    }

    /// Unicast data to the AP (`rtw_tx_data_pkt_info_update`): rate
    /// adaptation in the firmware starts from `rate` with the station's
    /// `rate_id`; `qsel` = TID.
    #[must_use]
    pub const fn data(mac_id: u8, rate_id: u8, rate: u8, tid: u8, seq: u16) -> Self {
        Self {
            qsel: tid,
            mac_id,
            rate_id,
            rate,
            use_rate: false,
            dis_rate_fallback: false,
            bmc: false,
            dis_qselseq: false,
            en_hwseq: false,
            seq,
            sec_type: 0,
            rts: false,
            bw: 0,
            ldpc: false,
            nav_use_hdr: false,
            bt_null: false,
        }
    }
}

/// Fill the TX descriptor for a frame of `len` bytes (`rtw_tx_fill_tx_desc`
/// + `rtw8821a_fill_txdesc_checksum`; `old_datarate_fb_limit`).
pub fn fill_tx_desc(info: &TxInfo, len: u16, d: &mut [u8; TX_DESC_LEN]) {
    let b = |x: bool| u32::from(x);
    let u = u32::from;
    let mut w = [0u32; 10];
    w[0] = u32::from(len)
        | 40 << 16 // TX_DESC_LEN
        | b(info.bmc) << 24
        | 1 << 26
        | b(info.dis_qselseq) << 31;
    w[1] = u(info.mac_id) & 0xFF
        | (u(info.qsel) & 0x1F) << 8
        | (u(info.rate_id) & 0x1F) << 16
        | (u(info.sec_type) & 3) << 22
        | b(info.qsel == qsel::HIGH) << 29;
    w[2] = b(info.bt_null) << 23;
    w[3] = b(info.use_rate) << 8
        | b(info.dis_rate_fallback) << 10
        | b(info.rts) << 12
        | b(info.nav_use_hdr) << 15;
    w[4] = u(info.rate) & 0x7F | 0x1F << 8;
    w[5] = (u(info.bw) & 3) << 5 | b(info.ldpc) << 7;
    if info.rts {
        w[4] |= u(rate::R24M) << 24;
        w[5] |= 1 << 12;
    }
    w[8] = b(info.en_hwseq) << 15;
    w[9] = (u32::from(info.seq) & 0xFFF) << 12;
    for (c, v) in d.chunks_exact_mut(4).zip(w) {
        c.copy_from_slice(&v.to_le_bytes());
    }
    let sum = d[..32]
        .chunks_exact(2)
        .fold(0u16, |s, h| s ^ u16::from_le_bytes([h[0], h[1]]));
    d[28..30].copy_from_slice(&sum.to_le_bytes());
}

/// Index of the bulk-OUT endpoint (descriptor order) for a queue select
/// (`rtw_usb_parse`, `dma_mapping_to_ep`).
#[must_use]
pub fn endpoint(qsel: u8, bulkout: u8) -> Option<usize> {
    let [vo, vi, be, bk, mg, hi] = rqpn(bulkout)?;
    let map = match qsel {
        0 | 3 => be,
        1 | 2 => bk,
        4 | 5 => vi,
        6 | 7 => vo,
        qsel::BEACON | qsel::HIGH | qsel::H2C => hi,
        qsel::MGMT => mg,
        _ => return None,
    };
    // HIGH 3 → 0, NORMAL 2 → 1, LOW 1 → 2, EXTRA 0 → 3.
    Some(3 - usize::from(map))
}

/// One received packet of a bulk-IN transfer (`rtw_rx_query_rx_desc`).
#[allow(
    clippy::struct_excessive_bools,
    reason = "descriptor flags as in the driver"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxPacket<'a> {
    /// 802.11 frame without FCS (or the C2H payload).
    pub frame: &'a [u8],
    pub crc_err: bool,
    pub icv_err: bool,
    /// Decrypted by the hardware.
    pub decrypted: bool,
    pub is_c2h: bool,
    /// `DESC_RATE*` of the frame.
    pub rate: u8,
    /// RSSI 0–100 and power in dBm from the phy status.
    pub rssi: Option<(u8, i8)>,
}

/// Iterator over the packets of one bulk-IN transfer.
pub struct RxIter<'a> {
    buf: &'a [u8],
}

impl<'a> RxIter<'a> {
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }
}

/// Result of one descriptor: a packet, or a damaged one to skip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rx<'a> {
    Packet(RxPacket<'a>),
    /// Descriptor rejected by the driver's checks (skipped like rtw88).
    Bad,
}

impl<'a> Iterator for RxIter<'a> {
    type Item = Rx<'a>;

    fn next(&mut self) -> Option<Rx<'a>> {
        // `while (rx_desc + pkt_desc_sz < end)`
        if self.buf.len() <= RX_DESC_LEN {
            return None;
        }
        let w = |i: usize| -> u32 {
            u32::from_le_bytes([
                self.buf[4 * i],
                self.buf[4 * i + 1],
                self.buf[4 * i + 2],
                self.buf[4 * i + 3],
            ])
        };
        let (w0, w2, w3) = (w(0), w(2), w(3));
        let pkt_len = (w0 & 0x3FFF) as usize;
        let drv_info = (w0 >> 16) & 0xF;
        let shift = ((w0 >> 24) & 3) as usize;
        let phy_status = w0 & (1 << 26) != 0;
        let enc = (w0 >> 20) & 7;
        let swdec = w0 & (1 << 27) != 0;
        let is_c2h = w2 & (1 << 28) != 0;
        #[allow(clippy::cast_possible_truncation, reason = "7-bit field")]
        let rate = (w3 & 0x7F) as u8;
        let offset = RX_DESC_LEN + drv_info as usize * 8 + shift;
        let total = offset + pkt_len;
        let next = total.next_multiple_of(8);
        let rest = self.buf;
        self.buf = rest.get(next..).unwrap_or(&[]);
        let valid = rate < rate::MAX
            && (drv_info == 0 || drv_info == PHY_STATUS_UNITS)
            && !(phy_status && drv_info == 0)
            && pkt_len <= MAX_MPDU
            && (is_c2h || pkt_len > FCS_LEN);
        let Some(body) = rest.get(offset..total).filter(|_| valid) else {
            return Some(Rx::Bad);
        };
        if is_c2h {
            return Some(Rx::Packet(RxPacket {
                frame: body,
                crc_err: false,
                icv_err: false,
                decrypted: false,
                is_c2h,
                rate,
                rssi: None,
            }));
        }
        let rssi = if phy_status {
            let ps = &rest[RX_DESC_LEN + shift..RX_DESC_LEN + shift + 8];
            Some(phy_rssi(ps, rate))
        } else {
            None
        };
        Some(Rx::Packet(RxPacket {
            frame: &body[..pkt_len - FCS_LEN],
            crc_err: w0 & (1 << 14) != 0,
            icv_err: w0 & (1 << 15) != 0,
            decrypted: !swdec && enc != 0,
            is_c2h,
            rate,
            rssi,
        }))
    }
}

/// `rtw8821a_cck_rx_pwr`.
const fn cck_rx_pwr(lna: u8, vga: u8) -> i8 {
    const LNA_GAIN: [i8; 6] = [15, -1, -17, 0, -30, -38];
    #[allow(clippy::cast_possible_wrap, reason = "5-bit VGA index")]
    match lna {
        0 | 1 | 2 | 4 | 5 => LNA_GAIN[lna as usize].wrapping_sub(2 * vga as i8),
        _ => 0,
    }
}

/// RSSI (0–100) and power (dBm) from the Jaguar phy status of path A
/// (`rtw88xxa_query_phy_status`, `rtw_phy_rf_power_2_rssi` for one path).
#[must_use]
pub fn phy_rssi(ps: &[u8], rate: u8) -> (u8, i8) {
    let power = if rate <= rate::R11M {
        let w1 = u32::from_le_bytes([ps[4], ps[5], ps[6], ps[7]]);
        #[allow(clippy::cast_possible_truncation, reason = "bit fields")]
        cck_rx_pwr(((w1 >> 13) & 7) as u8, ((w1 >> 8) & 0x1F) as u8)
    } else {
        // gain (7 bits) − 110, in s8 as in C.
        #[allow(clippy::cast_possible_wrap, reason = "7-bit gain")]
        ((ps[0] & 0x7F) as i8).wrapping_sub(110)
    };
    #[allow(clippy::cast_sign_loss, reason = "s8 → table index")]
    (RSSI_1PATH[power as u8 as usize], power)
}

/// `rtw_phy_rf_power_2_rssi(&power, 1)` for every `s8` power (index =
/// power as `u8`), generated with the driver's C code (`db_invert_table`
/// rounding included: e.g. −30 dBm → 60).
pub const RSSI_1PATH: [u8; 256] = [
    96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, 96, //
    96, 96, 96, 96, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, //
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3, 3, //
    5, 5, 6, 7, 8, 9, 10, 12, 12, 13, 14, 15, 17, 17, 18, 19, //
    20, 22, 23, 24, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, //
    36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, //
    52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, //
    68, 69, 60, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, //
    84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 96, 96, 96, //
];

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn mgmt_descriptor_fields_and_checksum() {
        let mut d = [0u8; TX_DESC_LEN];
        fill_tx_desc(&TxInfo::mgmt(0, false), 60, &mut d);
        let w = |i: usize| u32::from_le_bytes(d[4 * i..4 * i + 4].try_into().unwrap());
        assert_eq!(w(0), 60 | 40 << 16 | 1 << 26 | 1 << 31);
        assert_eq!(
            w(1),
            u32::from(qsel::MGMT) << 8 | u32::from(rate_id::B_20M) << 16
        );
        assert_eq!(w(3), 1 << 8 | 1 << 10);
        assert_eq!(w(4), 0x1F << 8);
        assert_eq!(w(8), 1 << 15);
        // XOR of the first 16 half-words (checksum field included) is 0.
        let x = d[..32]
            .chunks(2)
            .fold(0u16, |s, h| s ^ u16::from_le_bytes([h[0], h[1]]));
        assert_eq!(x, 0);
    }

    #[test]
    fn endpoints_per_bulk_out_count() {
        // 3 endpoints: VO/VI/MG/HI → HIGH (0), BE/BK → LOW (2).
        assert_eq!(endpoint(qsel::MGMT, 3), Some(0));
        assert_eq!(endpoint(qsel::TID0, 3), Some(2));
        // 4: MG → EXTRA (3), BE → LOW (2), VO → NORMAL (1).
        assert_eq!(endpoint(qsel::MGMT, 4), Some(3));
        assert_eq!(endpoint(6, 4), Some(1));
        assert_eq!(endpoint(qsel::TID0, 1), None);
    }

    fn rx_desc(len: usize, phy: bool, c2h: bool, rate: u8) -> Vec<u8> {
        let mut v = vec![0u8; RX_DESC_LEN];
        let mut w0 = len as u32;
        if phy {
            w0 |= PHY_STATUS_UNITS << 16 | 1 << 26;
        }
        v[0..4].copy_from_slice(&w0.to_le_bytes());
        if c2h {
            v[8..12].copy_from_slice(&(1u32 << 28).to_le_bytes());
        }
        v[12] = rate;
        v
    }

    #[test]
    fn aggregated_transfer_with_phy_status() {
        let mut t = rx_desc(30, true, false, rate::R54M);
        let mut ps = [0u8; 32];
        ps[0] = 80; // gain → −30 dBm
        t.extend_from_slice(&ps);
        t.extend((0..30u8).map(|i| i + 1));
        while t.len() % 8 != 0 {
            t.push(0xEE);
        }
        t.extend(rx_desc(9, false, true, 0));
        t.extend([7u8; 9]);
        let v: Vec<_> = RxIter::new(&t).collect();
        assert_eq!(v.len(), 2);
        let Rx::Packet(p) = v[0] else { panic!() };
        assert_eq!(p.frame, &(1..=26).collect::<Vec<u8>>()[..], "FCS stripped");
        assert_eq!(p.rssi, Some((60, -30)));
        let Rx::Packet(c) = v[1] else { panic!() };
        assert!(c.is_c2h);
        assert_eq!(c.frame, &[7u8; 9]);
        // Bad descriptor (drv_info size 3) is skipped, not fatal.
        let mut bad = rx_desc(30, false, false, 0);
        bad[2] = 3;
        bad.extend([0u8; 32]);
        assert_eq!(RxIter::new(&bad).next(), Some(Rx::Bad));
    }

    #[test]
    fn cck_power() {
        // LNA 2 (−17), VGA 5: −27 dBm.
        let w1: u32 = 2 << 13 | 5 << 8;
        let mut ps = [0u8; 8];
        ps[4..8].copy_from_slice(&w1.to_le_bytes());
        assert_eq!(phy_rssi(&ps, rate::R1M).1, -27);
    }
}
