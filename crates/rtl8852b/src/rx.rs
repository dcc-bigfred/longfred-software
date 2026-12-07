//! RX path of the 8852B over USB: a bulk-IN transfer (up to
//! [`RECV_BUF_SIZE`]) carries one or more packets, each an AX RX descriptor
//! (16 bytes short, 32 bytes long), optional driver info, then the payload;
//! the next packet starts at the 8-byte aligned end (`rtw89_usb_rx_handler`,
//! `rtw89_core_query_rxdesc`). Packets of type [`PKT_C2H`] are firmware
//! messages (`rtw89_fw_c2h_parse_attr`): an 8-byte header with category /
//! class / function and the length (header included).

use crate::hci::shift_of;
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `RTW89_USB_RECVBUF_SZ`.
pub const RECV_BUF_SIZE: usize = 20480;
/// `rtw8852bu_info.rx_agg_alignment`.
pub const RX_AGG_ALIGN: usize = 8;
const RXD_SHORT: usize = 16;
const RXD_LONG: usize = 32;

/// `RTW89_CORE_RX_TYPE_WIFI`.
pub const PKT_WIFI: u8 = 0;
/// `RTW89_CORE_RX_TYPE_PPDU_STAT`.
pub const PKT_PPDU_STAT: u8 = 1;
/// `RTW89_CORE_RX_TYPE_C2H`.
pub const PKT_C2H: u8 = 10;

fn get(v: u32, mask: u32) -> u32 {
    (v & mask) >> shift_of(mask)
}

#[allow(clippy::cast_possible_truncation, reason = "masked fields")]
fn get8(v: u32, mask: u32) -> u8 {
    get(v, mask) as u8
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    let w = b.get(at..at + 4)?;
    Some(u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

/// One received packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxPacket<'a> {
    /// `RTW89_CORE_RX_TYPE_*`.
    pub pkt_type: u8,
    pub mac_info_valid: bool,
    /// The descriptor (short or long), for later fields.
    pub desc: &'a [u8],
    pub payload: &'a [u8],
}

/// Packets of one bulk-IN transfer. Stops at the first descriptor that does
/// not fit (as rtw89 drops the rest of the transfer).
pub struct RxIter<'a> {
    buf: &'a [u8],
}

impl<'a> RxIter<'a> {
    #[must_use]
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }
}

impl<'a> Iterator for RxIter<'a> {
    type Item = RxPacket<'a>;

    fn next(&mut self) -> Option<RxPacket<'a>> {
        let d0 = le32(self.buf, 0)?;
        let pkt_size = get(d0, AX_RXD_RPKT_LEN_MASK) as usize;
        let drv_info = (get(d0, AX_RXD_DRV_INFO_SIZE_MASK) as usize) << 3;
        let rxd_len = if d0 & AX_RXD_LONG_RXD != 0 {
            RXD_LONG
        } else {
            RXD_SHORT
        };
        // desc_info.shift is never set for AX: offset = drv_info only.
        let start = rxd_len + drv_info;
        let end = start + pkt_size;
        if end > self.buf.len() {
            self.buf = &[];
            return None;
        }
        let pkt = RxPacket {
            pkt_type: get8(d0, AX_RXD_RPKT_TYPE_MASK),
            mac_info_valid: d0 & AX_RXD_MAC_INFO_VLD != 0,
            desc: &self.buf[..rxd_len],
            payload: &self.buf[start..end],
        };
        let next = end.next_multiple_of(RX_AGG_ALIGN).min(self.buf.len());
        self.buf = &self.buf[next..];
        Some(pkt)
    }
}

/// `RTW89_C2H_CAT_*`.
pub const C2H_CAT_TEST: u8 = 0;
pub const C2H_CAT_MAC: u8 = 1;
pub const C2H_CAT_OUTSRC: u8 = 2;
/// `RTW89_MAC_C2H_CLASS_INFO` and its functions.
pub const C2H_CLASS_INFO: u8 = 0;
pub const C2H_FUNC_REC_ACK: u8 = 0;
pub const C2H_FUNC_DONE_ACK: u8 = 1;
pub const C2H_FUNC_C2H_LOG: u8 = 2;

/// A firmware message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct C2h<'a> {
    pub category: u8,
    pub class: u8,
    pub func: u8,
    /// Whole message, header included (`attr->len` bytes).
    pub data: &'a [u8],
}

/// The H2C an ACK refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct H2cRef {
    pub cat: u8,
    pub class: u8,
    pub func: u8,
    pub seq: u8,
}

/// Decoded MAC info messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum C2hInfo<'a> {
    /// `rtw89_c2h_rev_ack`: the firmware received the H2C.
    RecAck(H2cRef),
    /// `rtw89_c2h_done_ack`: the H2C was executed; `ret` 0 = success.
    DoneAck(H2cRef, u8),
    /// `rtw89_fw_log_dump`: plain text (formatted logs need the format
    /// table of the firmware file and are passed raw).
    Log { formatted: bool, text: &'a [u8] },
}

impl<'a> C2h<'a> {
    /// `rtw89_fw_c2h_parse_attr` of a [`PKT_C2H`] payload.
    #[must_use]
    pub fn parse(payload: &'a [u8]) -> Option<Self> {
        let (w0, w1) = (le32(payload, 0)?, le32(payload, 4)?);
        let len = get(w1, RTW89_C2H_HDR_W1_LEN) as usize;
        if len < RTW89_C2H_HEADER_LEN as usize {
            return None;
        }
        Some(Self {
            category: get8(w0, RTW89_C2H_HDR_W0_CATEGORY),
            class: get8(w0, RTW89_C2H_HDR_W0_CLASS),
            func: get8(w0, RTW89_C2H_HDR_W0_FUNC),
            data: payload.get(..len)?,
        })
    }

    /// Content after the header.
    #[must_use]
    pub fn body(&self) -> &'a [u8] {
        &self.data[RTW89_C2H_HEADER_LEN as usize..]
    }

    /// MAC / INFO messages (`rtw89_mac_c2h_handle`, class 0).
    #[must_use]
    pub fn info(&self) -> Option<C2hInfo<'a>> {
        if self.category != C2H_CAT_MAC || self.class != C2H_CLASS_INFO {
            return None;
        }
        let w2 = || le32(self.data, 8);
        let h2c = |w2: u32, seq_mask| H2cRef {
            cat: get8(w2, RTW89_C2H_DONE_ACK_W2_CAT),
            class: get8(w2, RTW89_C2H_DONE_ACK_W2_CLASS),
            func: get8(w2, RTW89_C2H_DONE_ACK_W2_FUNC),
            seq: get8(w2, seq_mask),
        };
        match self.func {
            C2H_FUNC_REC_ACK => Some(C2hInfo::RecAck(h2c(w2()?, RTW89_C2H_REV_ACK_W2_H2C_SEQ))),
            C2H_FUNC_DONE_ACK => {
                let w = w2()?;
                Some(C2hInfo::DoneAck(
                    h2c(w, RTW89_C2H_DONE_ACK_W2_H2C_SEQ),
                    get8(w, RTW89_C2H_DONE_ACK_W2_H2C_RETURN),
                ))
            }
            C2H_FUNC_C2H_LOG => {
                let body = self.body();
                let formatted = body.len() >= RTW89_C2H_FW_FORMATTED_LOG_MIN_LEN as usize
                    && u32::from(u16::from_le_bytes([body[0], body[1]]))
                        == RTW89_C2H_FW_LOG_SIGNATURE;
                let text = if formatted {
                    body
                } else {
                    // Plain log: up to the first NUL.
                    body.split(|b| *b == 0).next().unwrap_or(body)
                };
                Some(C2hInfo::Log { formatted, text })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn desc(pkt_type: u32, len: usize, long: bool, drv_info: u32) -> Vec<u8> {
        #[allow(clippy::cast_possible_truncation)]
        let d0 = len as u32 | pkt_type << 24 | drv_info << 28 | u32::from(long) << 31;
        let mut d = d0.to_le_bytes().to_vec();
        d.resize(if long { RXD_LONG } else { RXD_SHORT }, 0);
        d
    }

    #[test]
    fn aggregated_transfer_and_c2h() {
        let mut buf = Vec::new();
        // C2H: DONE_ACK for MAC/class 9/func 3, ret 0, seq 7.
        let c2h = [
            0x01 | 0 << 2,
            C2H_FUNC_DONE_ACK,
            0,
            0,
            12,
            0,
            0,
            0,
            0x01 | 9 << 2,
            3,
            0,
            7,
        ];
        buf.extend(desc(10, c2h.len(), false, 0));
        buf.extend(c2h);
        buf.resize(buf.len().next_multiple_of(8), 0xEE);
        // Wi-Fi frame, long descriptor, 8 bytes driver info.
        buf.extend(desc(0, 5, true, 1));
        buf.extend([0xD0; 8]);
        buf.extend([1, 2, 3, 4, 5]);
        let pkts: Vec<_> = RxIter::new(&buf).collect();
        assert_eq!(pkts.len(), 2);
        assert_eq!(pkts[0].pkt_type, PKT_C2H);
        assert_eq!(pkts[1].payload, [1, 2, 3, 4, 5]);
        let m = C2h::parse(pkts[0].payload).unwrap();
        assert_eq!(
            m.info(),
            Some(C2hInfo::DoneAck(
                H2cRef {
                    cat: 1,
                    class: 9,
                    func: 3,
                    seq: 7
                },
                0
            ))
        );
    }

    #[test]
    fn truncated_packet_ends_the_transfer() {
        let mut buf = desc(0, 100, false, 0);
        buf.extend([0; 10]);
        assert_eq!(RxIter::new(&buf).count(), 0);
    }

    #[test]
    fn plain_log() {
        let mut p = std::vec![0x01, C2H_FUNC_C2H_LOG, 0, 0, 0, 0, 0, 0];
        p.extend(b"FW boot ok\0junk");
        #[allow(clippy::cast_possible_truncation)]
        let n = p.len() as u8;
        p[4] = n;
        let m = C2h::parse(&p).unwrap();
        assert_eq!(
            m.info(),
            Some(C2hInfo::Log {
                formatted: false,
                text: b"FW boot ok"
            })
        );
    }
}
