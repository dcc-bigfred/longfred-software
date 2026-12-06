//! TX path of the 8852B over USB (rtw89 `core.c` `rtw89_core_fill_txdesc`,
//! `rtw89_core_tx_update_{mgmt,data}_info`, `usb.c`
//! `rtw89_usb_ops_tx_write`): the AX WD body (24 bytes) and WD info (24
//! bytes) in front of the 802.11 frame, the queue (`qsel`) → DMA channel →
//! bulk-OUT endpoint mapping of the RTL8852BU. Data transfers end with a
//! zero-length packet when they fill the last USB packet (`URB_ZERO_PACKET`);
//! firmware commands are padded instead ([`crate::fwdl`]).
//!
//! Not here yet (WX4 / WX7): hardware encryption fields (`sec_*`, IV),
//! A-MPDU (`agg_en`, density, count), the HE `QoS` HT control field.

/// `RTW89_TXWD_BODY` / `INFO` sizes (`txwd_body_size`, `txwd_info_size`).
pub const BODY_LEN: usize = 24;
pub const INFO_LEN: usize = 24;
/// Descriptor length in front of every non-command frame (WD info always
/// on for management and data in rtw89).
pub const DESC_LEN: usize = BODY_LEN + INFO_LEN;

/// `enum rtw89_tx_qsel` (band 0).
pub mod qsel {
    pub const BE_0: u8 = 0x00;
    pub const BK_0: u8 = 0x01;
    pub const VI_0: u8 = 0x02;
    pub const VO_0: u8 = 0x03;
    pub const B0_HI: u8 = 0x11;
    pub const B0_MGMT: u8 = 0x12;
}

/// `enum rtw89_dma_ch` used by band 0.
pub mod dma {
    pub const ACH0: u8 = 0;
    pub const ACH1: u8 = 1;
    pub const ACH2: u8 = 2;
    pub const ACH3: u8 = 3;
    pub const B0MG: u8 = 8;
    pub const B0HI: u8 = 9;
    pub const H2C: u8 = 12;
}

/// `RTW89_HW_RATE_CCK1`, `RTW89_HW_RATE_OFDM6`.
pub const RATE_CCK1: u16 = 0x0;
pub const RATE_OFDM6: u16 = 0x4;
/// `RTW89_MGMT_HW_SSN_SEL`, `RTW89_MGMT_HW_SEQ_MODE`.
pub(crate) const MGMT_HW_SSN_SEL: u8 = 1;
pub(crate) const MGMT_HW_SEQ_MODE: u8 = 1;

/// `rtw89_core_get_qsel` (TID → AC queue of band 0).
#[must_use]
pub const fn qsel_of_tid(tid: u8) -> u8 {
    match tid {
        1 | 2 => qsel::BK_0,
        4 | 5 => qsel::VI_0,
        6 | 7 => qsel::VO_0,
        _ => qsel::BE_0,
    }
}

/// `rtw89_core_get_tid_indicate`.
#[must_use]
pub const fn tid_indicate(tid: u8) -> bool {
    matches!(tid, 2 | 3 | 5 | 7)
}

/// `rtw89_core_get_ch_dma` (the 8852B variant).
#[must_use]
pub const fn ch_dma(q: u8) -> u8 {
    match q {
        0x01 | 0x05 | 0x09 | 0x0D => dma::ACH1,
        0x02 | 0x06 | 0x0A | 0x0E => dma::ACH2,
        0x03 | 0x07 | 0x0B | 0x0F => dma::ACH3,
        qsel::B0_MGMT => dma::B0MG,
        qsel::B0_HI => dma::B0HI,
        // RTW89_TX_QSEL_B1_*: not used (single band)
        0x1A => 10,
        0x19 => 11,
        _ => dma::ACH0,
    }
}

/// `rtw8852b_usb_info.bulkout_id`: index of the bulk-OUT endpoint (in
/// interface order) for a DMA channel; `None` for channels the 8852BU does
/// not map.
#[must_use]
pub const fn bulkout_index(ch: u8) -> Option<usize> {
    match ch {
        dma::ACH0 => Some(3),
        dma::ACH1 => Some(4),
        dma::ACH2 => Some(5),
        dma::ACH3 => Some(6),
        dma::B0MG => Some(0),
        dma::B0HI => Some(1),
        dma::H2C => Some(2),
        _ => None,
    }
}

/// `struct rtw89_tx_desc_info` (the fields the AX descriptor carries).
#[allow(
    clippy::struct_excessive_bools,
    reason = "the flags of rtw89_tx_desc_info"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TxDesc {
    pub pkt_size: u16,
    pub qsel: u8,
    pub ch_dma: u8,
    pub mac_id: u8,
    pub port: u8,
    /// 802.11 header (+ LLC) length in 2-byte units.
    pub hdr_llc_len: u8,
    pub wd_page: bool,
    pub en_wd_info: bool,
    pub hw_ssn_sel: u8,
    pub hw_seq_mode: u8,
    pub seq: u16,
    pub tid_indicate: bool,
    pub bk: bool,
    pub is_bmc: bool,
    pub use_rate: bool,
    pub dis_data_fb: bool,
    pub data_rate: u16,
    pub data_retry_lowest_rate: u16,
    /// Hardware encryption (`sec_en`) with `sec_type` and the key's
    /// security CAM entry; the CCMP header is the host's (`hw_sec_hdr`
    /// false on the 8852B).
    pub sec_en: bool,
    pub sec_type: u8,
    pub sec_cam_idx: u8,
}

fn put(b: &mut [u8], dw: usize, v: u32) {
    b[dw * 4..dw * 4 + 4].copy_from_slice(&v.to_le_bytes());
}

impl TxDesc {
    /// `rtw89_core_tx_update_mgmt_info` (band 0, not HIQ, no hardware
    /// encryption on the 8852B): fixed rate `rate` (`rtw89_core_get_mgmt_rate`:
    /// CCK 1M on 2.4 GHz before association, else the lowest basic rate).
    #[must_use]
    pub fn mgmt(frame: &[u8], mac_id: u8, rate: u16) -> Self {
        let q = qsel::B0_MGMT;
        Self {
            qsel: q,
            ch_dma: ch_dma(q),
            mac_id,
            hw_ssn_sel: MGMT_HW_SSN_SEL,
            hw_seq_mode: MGMT_HW_SEQ_MODE,
            en_wd_info: true,
            use_rate: true,
            dis_data_fb: true,
            data_rate: rate,
            ..Self::common(frame)
        }
    }

    /// `rtw89_core_tx_update_data_info` (+ LLC length): TID `tid`, rate
    /// adaptation by the firmware from `lowest_rate` (lowest supported rate
    /// of the AP); EAPOL frames break aggregation (`bk`,
    /// `rtw89_core_tx_update_ampdu_info`).
    #[must_use]
    pub fn data(frame: &[u8], tid: u8, mac_id: u8, lowest_rate: u16, eapol: bool) -> Self {
        let q = qsel_of_tid(tid);
        let hdr = header_len(frame);
        #[allow(clippy::cast_possible_truncation, reason = "≤ 36 / 2")]
        let hdr_llc_len = (hdr / 2) as u8;
        Self {
            qsel: q,
            ch_dma: ch_dma(q),
            tid_indicate: tid_indicate(tid),
            mac_id,
            en_wd_info: true,
            data_retry_lowest_rate: lowest_rate,
            bk: eapol,
            hdr_llc_len,
            ..Self::common(frame)
        }
    }

    /// `rtw89_core_tx_update_desc_info` before the type-specific part.
    fn common(frame: &[u8]) -> Self {
        let seq = frame
            .get(22..24)
            .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]) >> 4);
        #[allow(clippy::cast_possible_truncation, reason = "14-bit field")]
        Self {
            pkt_size: frame.len() as u16,
            seq,
            is_bmc: frame.get(4).is_some_and(|b| b & 1 != 0),
            wd_page: true,
            ..Self::default()
        }
    }

    /// `rtw89_core_tx_update_sec_key` for a CCMP-128 key in security CAM
    /// entry `cam_idx`.
    #[must_use]
    pub const fn encrypted(self, cam_idx: u8) -> Self {
        Self {
            sec_en: true,
            sec_type: crate::role::SEC_KEY_TYPE_CCMP128,
            sec_cam_idx: cam_idx,
            ..self
        }
    }

    /// `rtw89_core_fill_txdesc` + the USB `STF_MODE` bit: [`DESC_LEN`] bytes
    /// (or [`BODY_LEN`] without WD info) into `out`; returns the length.
    pub fn fill(&self, out: &mut [u8]) -> usize {
        let len = if self.en_wd_info { DESC_LEN } else { BODY_LEN };
        let out = &mut out[..len];
        out.fill(0);
        let w0 = u32::from(self.en_wd_info) << 22
            | u32::from(self.ch_dma & 0xF) << 16
            | u32::from(self.hdr_llc_len & 0x1F) << 11
            | 1 << 10 // RTW89_TXWD_BODY0_STF_MODE (USB)
            | u32::from(self.wd_page) << 7
            | u32::from(self.hw_ssn_sel & 3) << 2
            | u32::from(self.hw_seq_mode & 3);
        let w2 = u32::from(self.mac_id & 0x7F) << 24
            | u32::from(self.tid_indicate) << 23
            | u32::from(self.qsel & 0x3F) << 17
            | u32::from(self.pkt_size & 0x3FFF);
        let w3 = u32::from(self.bk) << 13 | u32::from(self.seq & 0xFFF);
        put(out, 0, w0);
        put(out, 2, w2);
        put(out, 3, w3);
        if self.en_wd_info {
            let info = &mut out[BODY_LEN..];
            let i0 = u32::from(self.use_rate) << 30
                | u32::from(self.data_rate & 0x1FF) << 16
                | u32::from(self.dis_data_fb) << 10
                | u32::from(self.port & 7) << 4;
            let i1 = u32::from(self.data_retry_lowest_rate & 0x1FF) << 16;
            // RTW89_TXWD_INFO2_SEC_TYPE / _SEC_HW_ENC / _SEC_CAM_IDX
            let i2 = u32::from(self.sec_type & 0xF) << 9
                | u32::from(self.sec_en) << 8
                | u32::from(self.sec_cam_idx);
            // RTS for unicast, hardware RTS on
            let i4 = u32::from(!self.is_bmc) << 27 | 1 << 31;
            put(info, 0, i0);
            put(info, 1, i1);
            put(info, 2, i2);
            put(info, 4, i4);
        }
        len
    }
}

/// `ieee80211_hdrlen` for data frames (`QoS` +2, 4 addresses +6, HT control +4).
#[must_use]
pub fn header_len(frame: &[u8]) -> usize {
    let (Some(&fc0), Some(&fc1)) = (frame.first(), frame.get(1)) else {
        return 0;
    };
    let mut n = 24;
    if fc1 & 3 == 3 {
        n += 6;
    }
    if fc0 & 0x0C == 0x08 && fc0 & 0x80 != 0 {
        n += 2;
        if fc1 & 0x80 != 0 {
            n += 4;
        }
    }
    n
}

/// Descriptor and frame into `out` for one bulk-OUT transfer; returns the
/// length, `None` if `out` is too short.
#[must_use]
pub fn frame(desc: &TxDesc, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let d = if desc.en_wd_info { DESC_LEN } else { BODY_LEN };
    let end = d + payload.len();
    if out.len() < end {
        return None;
    }
    desc.fill(out);
    out[d..end].copy_from_slice(payload);
    Some(end)
}
