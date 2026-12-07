//! USB framing (see `docs/plans/v1b/aic8800.md` §2–§3).

/// Driver-side task id (source of every command).
pub const DRV_TASK_ID: u16 = 100;
/// Bytes before the message header in a command frame.
const CMD_PREFIX: usize = 8;
/// Message header: id, dest, src, `param_len`.
const MSG_HEADER: usize = 8;
/// Largest command frame (driver `CMD_BUF_MAX`).
pub const CMD_BUF_MAX: usize = 1536;
/// Hardware RX header in front of a data packet.
pub const RX_HW_HEADER: usize = 60;
/// Packet type bits (byte 2).
pub const TYPE_CFG: u8 = 0x10;
pub const TYPE_CFG_CMD_RSP: u8 = 0x11;

/// Firmware tasks (`id = task << 10 | index`).
pub mod task {
    pub const MM: u16 = 0;
    pub const DBG: u16 = 1;
    pub const SCAN: u16 = 2;
    pub const SCANU: u16 = 4;
    pub const ME: u16 = 5;
    pub const SM: u16 = 6;
    pub const APM: u16 = 7;
}

/// Message id from task and index.
#[must_use]
pub const fn msg_id(task: u16, index: u16) -> u16 {
    (task << 10) | index
}

/// Encode a command frame for message `id` to `dest` with `params`.
/// Returns the bulk-OUT length.
#[must_use]
pub fn encode_cmd(id: u16, dest: u16, params: &[u8], out: &mut [u8]) -> Option<usize> {
    let param_len = u16::try_from(params.len()).ok()?;
    let len = MSG_HEADER + params.len();
    let total = CMD_PREFIX + len;
    if total > CMD_BUF_MAX || len + 4 > 0x0FFF {
        return None;
    }
    let out = out.get_mut(..total)?;
    out.fill(0);
    let len_field = u16::try_from(len + 4).ok()? & 0x0FFF;
    out[0..2].copy_from_slice(&len_field.to_le_bytes());
    out[2] = TYPE_CFG_CMD_RSP;
    out[8..10].copy_from_slice(&id.to_le_bytes());
    out[10..12].copy_from_slice(&dest.to_le_bytes());
    out[12..14].copy_from_slice(&DRV_TASK_ID.to_le_bytes());
    out[14..16].copy_from_slice(&param_len.to_le_bytes());
    out[16..].copy_from_slice(params);
    Some(total)
}

/// A message from the firmware (`ipc_e2a_msg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct E2aMsg<'a> {
    pub id: u16,
    pub params: &'a [u8],
}

/// One packet of a bulk-IN transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPacket<'a> {
    /// Confirmation / indication from a firmware task.
    Msg(E2aMsg<'a>),
    /// Other configuration packet (type byte kept).
    Config { kind: u8, body: &'a [u8] },
    /// 802.3 data with its 60-byte hardware header.
    Data(&'a [u8]),
}

/// Iterator over the packets aggregated in one bulk-IN transfer. Stops at
/// the first malformed packet.
pub struct RxSplit<'a> {
    rest: &'a [u8],
}

impl<'a> RxSplit<'a> {
    #[must_use]
    pub const fn new(transfer: &'a [u8]) -> Self {
        Self { rest: transfer }
    }
}

const fn align4(n: usize) -> usize {
    (n + 3) & !3
}

impl<'a> Iterator for RxSplit<'a> {
    type Item = RxPacket<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.rest;
        if b.len() < 4 {
            return None;
        }
        let pkt_len = usize::from(u16::from_le_bytes([b[0], b[1]]));
        let kind = b[2];
        if pkt_len == 0 {
            self.rest = &[];
            return None;
        }
        let item;
        let consumed;
        if kind & TYPE_CFG == 0 {
            let len = pkt_len + RX_HW_HEADER;
            let data = b.get(..len)?;
            item = RxPacket::Data(data);
            consumed = align4(len);
        } else {
            let body = b.get(4..4 + pkt_len)?;
            item = if kind & 0x7F == TYPE_CFG_CMD_RSP && body.len() >= 12 {
                let id = u16::from_le_bytes([body[0], body[1]]);
                let param_len = usize::from(u16::from_le_bytes([body[6], body[7]]));
                // 8-byte header + 4-byte pattern, then the parameters.
                let params = body.get(12..12 + param_len).unwrap_or(&body[12..]);
                RxPacket::Msg(E2aMsg { id, params })
            } else {
                RxPacket::Config { kind, body }
            };
            consumed = align4(pkt_len) + 4;
        }
        self.rest = b.get(consumed..).unwrap_or(&[]);
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_frame_layout() {
        let mut out = [0u8; 64];
        // DBG_MEM_READ_REQ (0x400) to TASK_DBG with addr 0x40500000.
        let n = encode_cmd(0x0400, task::DBG, &0x4050_0000u32.to_le_bytes(), &mut out);
        assert_eq!(n, Some(20));
        assert_eq!(
            &out[..20],
            &[
                16, 0, 0x11, 0, 0, 0, 0, 0, // len+4 = 12+4, type, dummy
                0x00, 0x04, 0x01, 0x00, 100, 0, 4, 0, // id, dest, src, param_len
                0x00, 0x00, 0x50, 0x40,
            ]
        );
    }

    #[test]
    fn oversized_command_refused() {
        let mut out = [0u8; CMD_BUF_MAX + 16];
        assert!(encode_cmd(1, 0, &[0u8; CMD_BUF_MAX], &mut out).is_none());
    }

    #[test]
    fn split_aggregated_transfer() {
        let mut t = [0u8; 128];
        // 1) DBG_MEM_READ_CFM: pkt_len 20 = header 8 + pattern 4 + params 8.
        t[0] = 20;
        t[2] = 0x11;
        t[4..6].copy_from_slice(&0x0401u16.to_le_bytes());
        t[10..12].copy_from_slice(&8u16.to_le_bytes());
        t[16..20].copy_from_slice(&0x4050_0000u32.to_le_bytes());
        t[20..24].copy_from_slice(&0x0003_0000u32.to_le_bytes());
        // 2) data packet right after (offset 24), pkt_len 6 → 66 bytes.
        t[24] = 6;
        t[26] = 0x00;
        let pkts: [Option<RxPacket<'_>>; 3] = {
            let mut it = RxSplit::new(&t[..24 + 68]);
            [it.next(), it.next(), it.next()]
        };
        let Some(RxPacket::Msg(m)) = pkts[0] else {
            unreachable!("expected a message, got {:?}", pkts[0]);
        };
        assert_eq!(m.id, 0x0401);
        assert_eq!(m.params.len(), 8);
        assert_eq!(&m.params[4..8], &0x0003_0000u32.to_le_bytes());
        assert!(matches!(pkts[1], Some(RxPacket::Data(d)) if d.len() == 66));
        assert_eq!(pkts[2], None);
    }

    #[test]
    fn truncated_packet_stops() {
        let mut t = [0u8; 16];
        t[0] = 40;
        t[2] = 0x11;
        assert_eq!(RxSplit::new(&t).next(), None);
    }
}
