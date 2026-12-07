//! Firmware commands once the firmware runs (rtw89 `fw.c`
//! `rtw89_h2c_pkt_set_hdr`, `rtw89_h2c_tx`): the same transfer as the
//! download (TX descriptor on CH12 + `fwcmd_hdr`) with a running sequence
//! number; on AX chips every fourth command asks for a receive ACK. ACKs
//! come back as C2H ([`crate::rx::C2hInfo`]).

use crate::fwdl::{H2C_HEADER_LEN, H2cOut, TXWD_BODY_LEN, fwcmd_header, h2c_desc};

/// Longest command payload sent by this driver (an RF register page:
/// `RTW89_H2C_RF_PAGE_SIZE` × 4).
pub const PAYLOAD_MAX: usize = 2000;
const FRAME_LEN: usize = TXWD_BODY_LEN + H2C_HEADER_LEN + PAYLOAD_MAX + 4;

/// `H2C_CAT_*`.
pub const CAT_TEST: u32 = 0;
pub const CAT_MAC: u32 = 1;
pub const CAT_OUTSRC: u32 = 2;
/// `H2C_CL_MAC_FW_OFLD`.
pub const CL_MAC_FW_OFLD: u32 = 0x9;
/// `H2C_FUNC_OFLD_CFG`.
pub const FUNC_OFLD_CFG: u32 = 0x14;

/// Command too long for [`PAYLOAD_MAX`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum H2cError<O> {
    Out(O),
    TooLong,
}

/// Sender with the sequence number (`rtwdev->fw.h2c_seq`).
#[derive(Debug, Default)]
pub struct H2c {
    seq: u8,
}

impl H2c {
    #[must_use]
    pub const fn new() -> Self {
        Self { seq: 0 }
    }

    /// Sequence number of the next command.
    #[must_use]
    pub const fn seq(&self) -> u8 {
        self.seq
    }

    /// Send one command; returns its sequence number.
    ///
    /// # Errors
    /// [`H2cError`].
    #[allow(clippy::too_many_arguments, reason = "the fields of fwcmd_hdr")]
    pub async fn send<O: H2cOut>(
        &mut self,
        out: &mut O,
        cat: u32,
        class: u32,
        func: u32,
        rack: bool,
        dack: bool,
        payload: &[u8],
    ) -> Result<u8, H2cError<O::Error>> {
        if payload.len() > PAYLOAD_MAX {
            return Err(H2cError::TooLong);
        }
        let seq = self.seq;
        let rack = rack || seq.is_multiple_of(4);
        let hdr = fwcmd_header(cat, class, func, seq, payload.len(), rack, dack);
        let mut f = [0u8; FRAME_LEN];
        let at = TXWD_BODY_LEN;
        f[at..at + H2C_HEADER_LEN].copy_from_slice(&hdr);
        f[at + H2C_HEADER_LEN..at + H2C_HEADER_LEN + payload.len()].copy_from_slice(payload);
        let mut size = H2C_HEADER_LEN + payload.len();
        // RTW89_USB_MOD512_PADDING
        if (TXWD_BODY_LEN + size).is_multiple_of(512) {
            size += 4;
        }
        f[..TXWD_BODY_LEN].copy_from_slice(&h2c_desc(size, false));
        out.send(&f[..TXWD_BODY_LEN + size])
            .await
            .map_err(H2cError::Out)?;
        self.seq = self.seq.wrapping_add(1);
        Ok(seq)
    }

    /// `rtw89_fw_h2c_set_ofld_cfg`.
    ///
    /// # Errors
    /// [`H2cError`].
    pub async fn set_ofld_cfg<O: H2cOut>(&mut self, out: &mut O) -> Result<u8, H2cError<O::Error>> {
        const CFG: [u8; 8] = [0x09, 0x00, 0x00, 0x00, 0x5E, 0x00, 0x00, 0x00];
        self.send(
            out,
            CAT_MAC,
            CL_MAC_FW_OFLD,
            FUNC_OFLD_CFG,
            false,
            true,
            &CFG,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    struct Out(Vec<Vec<u8>>);
    impl H2cOut for Out {
        type Error = ();
        async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
            self.0.push(frame.into());
            Ok(())
        }
    }

    #[test]
    fn sequence_and_receive_ack_every_fourth() {
        embassy_futures::block_on(async {
            let mut out = Out(Vec::new());
            let mut h = H2c::new();
            for _ in 0..5 {
                h.set_ofld_cfg(&mut out).await.unwrap();
            }
            let hdr = |f: &Vec<u8>| {
                let h0 = u32::from_le_bytes(f[24..28].try_into().unwrap());
                let h1 = u32::from_le_bytes(f[28..32].try_into().unwrap());
                (h0, h1)
            };
            let (h0, h1) = hdr(&out.0[0]);
            assert_eq!(
                h0,
                1 | 9 << 2 | 0x14 << 8,
                "MAC / FW_OFLD / OFLD_CFG, seq 0"
            );
            assert_eq!(h1, 16 | 1 << 14 | 1 << 15, "len 8 + 8, rec + done ACK");
            assert_eq!(hdr(&out.0[1]).1, 16 | 1 << 15, "seq 1: done ACK only");
            assert_eq!(hdr(&out.0[4]).0 >> 24, 4);
            assert_eq!(hdr(&out.0[4]).1 & 1 << 14, 1 << 14, "seq 4: rec ACK");
            assert_eq!(&out.0[0][32..], &[9, 0, 0, 0, 0x5E, 0, 0, 0]);
        });
    }
}
