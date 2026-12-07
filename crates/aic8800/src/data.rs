//! Data path of the USB dongle (`aic8800_fdrv`: `aicwf_usb_send_pkt`,
//! `rwnx_start_xmit`, `rwnx_rxdataind_aicwf`).
//!
//! **TX** (first bulk-OUT endpoint): `[len & 0xFF, len >> 8 & 0x0F, 0x01, 0]`
//! (`len` includes this header) + `txdesc_api` (28 B: payload length,
//! status cookie, DA, SA, ethertype as on the wire, hardware queue, TID, VIF,
//! station, flags) + the payload after the Ethernet header. EAPOL/WAPI frames
//! ask for a TX confirmation (`status_desc_addr = 1 << 31 | index`) and are
//! padded to 4 bytes.
//!
//! **RX** (first bulk-IN endpoint, packets split by
//! [`crate::frame::RxSplit`]): the packet *is* a `hw_rxhdr` (56 B; its first
//! 16 bits are the frame length), the 802.11 frame starts at byte 60.
//! Data frames arrive as 802.11 MPDUs (decrypted, security header still in
//! place) and are converted to Ethernet here like the driver + mac80211 do.

/// Bytes before the payload of a TX data packet.
pub const TX_HEADER: usize = 4 + TXDESC_LEN;
/// `sizeof(struct txdesc_api)`.
pub const TXDESC_LEN: usize = 28;
/// Frame offset in an RX data packet (`RX_HWHRD_LEN`).
pub const RX_HEADER: usize = 60;
pub use longfred_80211::data::{Amsdu, DataMpdu, MTU_FRAME, Subframe, snap_to_ethernet};
/// `TX_ALIGNMENT` for confirmed frames.
const TX_ALIGN: usize = 4;

/// 802.1D TID → hardware queue (`rwnx_tid2hwq`: BK 0, BE 1, VI 2, VO 3).
pub const TID_TO_HWQ: [u8; 8] = [1, 0, 0, 1, 2, 2, 3, 3];

/// Where a TX frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxMeta {
    pub vif_idx: u8,
    /// AP station index from `SM_CONNECT_IND.ap_idx`.
    pub sta_idx: u8,
    pub tid: u8,
    /// Confirmation slot for EAPOL/WAPI frames (`txdesc_free_idx`).
    pub cfm_index: u8,
}

/// `true` for frames the driver sends with a TX confirmation.
#[must_use]
pub fn needs_cfm(ethertype: [u8; 2]) -> bool {
    ethertype == [0x88, 0x8E] || ethertype == [0x88, 0xB4]
}

/// Encode an Ethernet frame (`DA | SA | type | payload`) for the dongle.
#[must_use]
pub fn encode_tx(eth: &[u8], meta: &TxMeta, out: &mut [u8]) -> Option<usize> {
    let (hdr, payload) = (eth.get(..14)?, eth.get(14..)?);
    let ethertype = [hdr[12], hdr[13]];
    let cfm = needs_cfm(ethertype);
    let mut total = TX_HEADER + payload.len();
    if cfm {
        total = total.div_ceil(TX_ALIGN) * TX_ALIGN;
    }
    if total > 0x0FFF {
        return None;
    }
    let o = out.get_mut(..total)?;
    o.fill(0);
    let len = u16::try_from(total).ok()?;
    o[0] = len.to_le_bytes()[0];
    o[1] = len.to_le_bytes()[1] & 0x0F;
    o[2] = 0x01;
    let d = &mut o[4..4 + TXDESC_LEN];
    d[0..2].copy_from_slice(&u16::try_from(payload.len()).ok()?.to_le_bytes());
    let status = if cfm {
        (1u32 << 31) | u32::from(meta.cfm_index)
    } else {
        0
    };
    d[4..8].copy_from_slice(&status.to_le_bytes());
    d[8..14].copy_from_slice(&hdr[0..6]);
    d[14..20].copy_from_slice(&hdr[6..12]);
    d[20..22].copy_from_slice(&ethertype);
    d[22] = *TID_TO_HWQ.get(usize::from(meta.tid & 7))?;
    d[23] = meta.tid;
    d[24] = meta.vif_idx;
    d[25] = meta.sta_idx;
    o[TX_HEADER..TX_HEADER + payload.len()].copy_from_slice(payload);
    Some(total)
}

/// `TXU_CNTRL_MGMT`: the payload is a whole 802.11 management frame.
pub const TXU_CNTRL_MGMT: u16 = 1 << 3;
/// Hardware queue of management frames (`RWNX_HWQ_VO`, `TID_MGT` queue).
pub const HWQ_VO: u8 = 3;

/// Encode an 802.11 management frame as `rwnx_start_mgmt_xmit` does: no
/// Ethernet addresses, TID 0xFF, VO queue, `TXU_CNTRL_MGMT`; `sta_idx` 0xFF
/// for an unknown station. `cfm` (index) for frames the driver confirms
/// (association responses, action frames).
#[must_use]
pub fn encode_mgmt_tx(
    frame: &[u8],
    vif_idx: u8,
    sta_idx: u8,
    cfm: Option<u8>,
    out: &mut [u8],
) -> Option<usize> {
    let mut total = TX_HEADER + frame.len();
    if cfm.is_some() {
        total = total.div_ceil(TX_ALIGN) * TX_ALIGN;
    }
    if total > 0x0FFF {
        return None;
    }
    let o = out.get_mut(..total)?;
    o.fill(0);
    let len = u16::try_from(total).ok()?;
    o[0] = len.to_le_bytes()[0];
    o[1] = len.to_le_bytes()[1] & 0x0F;
    o[2] = 0x01;
    let d = &mut o[4..4 + TXDESC_LEN];
    d[0..2].copy_from_slice(&u16::try_from(frame.len()).ok()?.to_le_bytes());
    let status = cfm.map_or(0, |i| (1u32 << 31) | u32::from(i));
    d[4..8].copy_from_slice(&status.to_le_bytes());
    d[22] = HWQ_VO;
    d[23] = 0xFF;
    d[24] = vif_idx;
    d[25] = sta_idx;
    d[26..28].copy_from_slice(&TXU_CNTRL_MGMT.to_le_bytes());
    o[TX_HEADER..TX_HEADER + frame.len()].copy_from_slice(frame);
    Some(total)
}

/// Fields of `hw_rxhdr` the host uses (bit positions from the C compiler).
// Mirrors the `flags_*` bits of the C struct.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxInfo {
    /// 802.11 frame length.
    pub len: usize,
    /// `RWNX_RX_HD_DECR_*`.
    pub decr_status: u8,
    pub rssi: i8,
    pub prim20_freq: u16,
    pub is_amsdu: bool,
    pub is_80211_mpdu: bool,
    pub need_reord: bool,
    /// `flags_upload`: forward to the host stack.
    pub upload: bool,
    pub monitor: bool,
    pub vif_idx: u8,
    pub sta_idx: u8,
    pub dst_idx: u8,
}

/// Split an RX data packet into its header fields and the 802.11 frame.
#[must_use]
pub fn parse_rx(pkt: &[u8]) -> Option<(RxInfo, &[u8])> {
    let len = usize::from(u16::from_le_bytes(pkt.get(0..2)?.try_into().ok()?));
    let flags = *pkt.get(48)?;
    let info = RxInfo {
        len,
        decr_status: (pkt.get(36)? >> 2) & 0x07,
        rssi: i8::from_le_bytes([*pkt.get(14)?]),
        prim20_freq: u16::from_le_bytes(pkt.get(42..44)?.try_into().ok()?),
        is_amsdu: flags & 0x01 != 0,
        is_80211_mpdu: flags & 0x02 != 0,
        need_reord: flags & 0x20 != 0,
        upload: flags & 0x40 != 0,
        monitor: flags & 0x80 != 0,
        vif_idx: *pkt.get(49)?,
        sta_idx: *pkt.get(50)?,
        dst_idx: *pkt.get(51)?,
    };
    Some((info, pkt.get(RX_HEADER..RX_HEADER + len)?))
}

/// Security header length left in front of the decrypted body.
const fn sec_header(decr_status: u8) -> usize {
    match decr_status {
        1 => 4,     // WEP
        2..=6 => 8, // TKIP, CCMP-128/256, GCMP-128/256
        7 => 18,    // WAPI
        _ => 0,
    }
}

/// Data MPDU with the security header length of `decr_status`.
#[must_use]
pub fn parse_data(frame: &[u8], decr_status: u8) -> Option<DataMpdu<'_>> {
    longfred_80211::data::parse_data(frame, sec_header(decr_status))
}

/// TX confirmation (`USB_TYPE_CFG_DATA_CFM`, packet type `0x12`): the
/// driver frees descriptor `data[1]` (`aicwf_usb_host_tx_cfm_handler`).
#[must_use]
pub fn parse_tx_cfm(body: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(body.get(4..8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use longfred_80211::data::RFC1042;

    const AP: [u8; 6] = [0x02, 0, 0, 0, 0, 0xAA];
    const ME: [u8; 6] = [0x88, 0, 0xDD, 1, 2, 3];
    const HOST: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

    #[test]
    fn tx_ip_frame() {
        let mut eth = [0u8; 14 + 20];
        eth[0..6].copy_from_slice(&AP);
        eth[6..12].copy_from_slice(&ME);
        eth[12..14].copy_from_slice(&[0x08, 0x00]);
        eth[14] = 0x45;
        let mut out = [0u8; 128];
        let meta = TxMeta {
            vif_idx: 0,
            sta_idx: 1,
            tid: 0,
            cfm_index: 0,
        };
        let n = encode_tx(&eth, &meta, &mut out);
        assert_eq!(n, Some(4 + 28 + 20));
        assert_eq!(&out[0..4], &[52, 0, 0x01, 0]);
        assert_eq!(&out[4..6], &[20, 0]);
        assert_eq!(&out[8..12], &[0; 4], "no confirmation");
        assert_eq!(&out[12..18], &AP);
        assert_eq!(&out[24..26], &[0x08, 0x00]);
        assert_eq!(&out[26..30], &[1, 0, 0, 1], "BE queue, tid 0, vif 0, sta 1");
        assert_eq!(out[32], 0x45);
    }

    #[test]
    fn tx_eapol_is_confirmed_and_aligned() {
        let mut eth = [0u8; 14 + 99];
        eth[12..14].copy_from_slice(&[0x88, 0x8E]);
        let mut out = [0xEEu8; 256];
        let meta = TxMeta {
            vif_idx: 0,
            sta_idx: 1,
            tid: 7,
            cfm_index: 5,
        };
        let n = encode_tx(&eth, &meta, &mut out).unwrap_or(0);
        assert_eq!(n, 132, "32 + 99 rounded up to 4");
        assert_eq!(&out[8..12], &(0x8000_0005u32).to_le_bytes());
        assert_eq!(out[26], 3, "VO queue for TID 7");
        assert_eq!(out[131], 0, "padding");
    }

    fn rx_packet(frame: &[u8], decr: u8, flags: u8) -> [u8; 256] {
        let mut p = [0u8; 256];
        p[0..2].copy_from_slice(&u16::try_from(frame.len()).unwrap_or(0).to_le_bytes());
        p[14] = 0xC4; // -60 dBm
        p[36] = decr << 2;
        p[42..44].copy_from_slice(&2437u16.to_le_bytes());
        p[48] = flags;
        p[49] = 0;
        p[50] = 1;
        p[51] = 0xFF;
        p[60..60 + frame.len()].copy_from_slice(frame);
        p
    }

    fn data_from_ap(qos: bool, payload_type: [u8; 2], payload: &[u8]) -> ([u8; 128], usize) {
        let mut f = [0u8; 128];
        f[0] = if qos { 0x88 } else { 0x08 };
        f[1] = 0x02 | 0x40; // FromDS, protected
        f[4..10].copy_from_slice(&ME);
        f[10..16].copy_from_slice(&AP);
        f[16..22].copy_from_slice(&HOST);
        let mut at = 24;
        if qos {
            f[24] = 0x05;
            at += 2;
        }
        at += 8; // CCMP header
        f[at..at + 6].copy_from_slice(&RFC1042);
        f[at + 6..at + 8].copy_from_slice(&payload_type);
        f[at + 8..at + 8 + payload.len()].copy_from_slice(payload);
        (f, at + 8 + payload.len())
    }

    #[test]
    fn rx_ccmp_qos_data_to_ethernet() {
        let (f, n) = data_from_ap(true, [0x08, 0x06], &[1, 2, 3, 4]);
        let pkt = rx_packet(&f[..n], 3, 0x40);
        let (info, frame) = parse_rx(&pkt).unwrap_or_else(|| unreachable!());
        assert_eq!(
            (info.len, info.decr_status, info.rssi, info.prim20_freq),
            (n, 3, -60, 2437)
        );
        assert!(info.upload && !info.is_80211_mpdu);
        assert_eq!((info.sta_idx, info.dst_idx), (1, 0xFF));
        let mpdu = parse_data(frame, info.decr_status).unwrap_or_else(|| unreachable!());
        assert_eq!(
            (mpdu.da, mpdu.sa, mpdu.tid, mpdu.amsdu),
            (ME, HOST, 5, false)
        );
        let mut eth = [0u8; 64];
        let m = snap_to_ethernet(&mpdu.da, &mpdu.sa, mpdu.body, &mut eth);
        assert_eq!(m, Some(18));
        assert_eq!(&eth[12..18], &[0x08, 0x06, 1, 2, 3, 4]);
    }

    #[test]
    fn amsdu_subframes() {
        let mut body = [0u8; 64];
        // Subframe 1: 10-byte LLC body → 24 bytes, padded to 24.
        body[0..6].copy_from_slice(&ME);
        body[6..12].copy_from_slice(&HOST);
        body[12..14].copy_from_slice(&10u16.to_be_bytes());
        body[14..20].copy_from_slice(&RFC1042);
        body[20..22].copy_from_slice(&[0x08, 0x00]);
        // Subframe 2 at 24: 9-byte body, last (no padding needed).
        body[24..30].copy_from_slice(&ME);
        body[30..36].copy_from_slice(&HOST);
        body[36..38].copy_from_slice(&9u16.to_be_bytes());
        let subs: [Option<Subframe<'_>>; 3] = {
            let mut it = Amsdu::new(&body[..47]);
            [it.next(), it.next(), it.next()]
        };
        assert_eq!(subs[0].map(|s| s.llc.len()), Some(10));
        assert_eq!(subs[1].map(|s| s.llc.len()), Some(9));
        assert!(subs[2].is_none());
    }

    #[test]
    fn non_data_and_4addr_refused() {
        let mut f = [0u8; 40];
        f[0] = 0x80; // beacon
        assert!(parse_data(&f, 0).is_none());
        f[0] = 0x08;
        f[1] = 0x03;
        assert!(parse_data(&f, 0).is_none());
    }
}
