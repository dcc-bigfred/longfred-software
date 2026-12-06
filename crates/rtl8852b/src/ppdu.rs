//! RX descriptor fields and the PPDU status of the 8852B (rtw89 `core.c`
//! `rtw89_core_query_rxdesc`, `rtw89_core_rx_process_ppdu_sts`,
//! `_process_mac_ppdu`, `_process_phy_ppdu`, `_parse_phy_sts`, the IE00 /
//! IE01 parsers, `rtw8852b_common.c` `convert_rpl_to_rssi` and
//! `query_ppdu`). A received frame and the PHY status of its PPDU come as
//! separate packets of the bulk-IN stream, matched by the PPDU counter: the
//! status gives the signal of the frame and, for frames from the AP (our
//! MAC ID, addressed to us), the average RSSI and the CFO samples of the
//! dynamic mechanisms ([`crate::dm`]).

use crate::hci::shift_of;
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `rtw89_phy_gen_ax.physt_ie_len` (printed by the C compiler from
/// `phy.c`; 255 = `VAR_LEN`: length in the IE header).
const PHYST_IE_LEN_AX: [u8; 32] = [
    16, 32, 24, 24, 8, 8, 8, 8, 255, 8, 255, 176, 255, 255, 255, 255, 255, 255, 16, 24, 255, 255,
    255, 0, 24, 24, 24, 24, 32, 32, 32, 32,
];
/// `PHY_STS_HDR_LEN`, `RTW89_CCK_PKT`, `RTW89_HW_RATE_OFDM6`,
/// `chip->ppdu_max_usr`.
const PHY_STS_HDR_LEN: usize = 8;
const CCK_PKT: u8 = 11;
const RATE_OFDM6: u16 = 4;
const PPDU_MAX_USR: usize = 4;

fn get(v: u32, mask: u32) -> u32 {
    (v & mask) >> shift_of(mask)
}

#[allow(clippy::cast_possible_truncation, reason = "masked fields")]
fn get8(v: u32, mask: u32) -> u8 {
    get(v, mask) as u8
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

/// `struct rtw89_rx_desc_info` (fields used by the station).
#[allow(
    clippy::struct_excessive_bools,
    reason = "the flags of rtw89_rx_desc_info"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RxDesc {
    pub pkt_type: u8,
    pub mac_info_valid: bool,
    pub long: bool,
    pub data_rate: u16,
    pub ppdu_cnt: u8,
    pub ppdu_type: u8,
    pub icv_err: bool,
    pub crc32_err: bool,
    pub hw_dec: bool,
    /// Decryption left to software (`AX_RXD_SW_DEC`).
    pub sw_dec: bool,
    pub addr1_match: bool,
    pub ampdu: bool,
    /// Long descriptor only: `RTW89_RX_TYPE_*` and the MAC ID.
    pub frame_type: u8,
    pub mac_id: u8,
}

impl RxDesc {
    /// `rtw89_core_query_rxdesc` (AX) of a 16 / 32-byte descriptor.
    #[must_use]
    pub fn parse(d: &[u8]) -> Self {
        let (d0, d1, d3) = (le32(d, 0), le32(d, 4), le32(d, 12));
        let long = d0 & AX_RXD_LONG_RXD != 0;
        #[allow(clippy::cast_possible_truncation, reason = "9-bit field")]
        let mut r = Self {
            pkt_type: get8(d0, AX_RXD_RPKT_TYPE_MASK),
            mac_info_valid: d0 & AX_RXD_MAC_INFO_VLD != 0,
            long,
            data_rate: get(d1, AX_RXD_RX_DATARATE_MASK) as u16,
            ppdu_cnt: get8(d1, AX_RXD_PPDU_CNT_MASK),
            ppdu_type: get8(d1, AX_RXD_PPDU_TYPE_MASK),
            icv_err: d3 & AX_RXD_ICV_ERR != 0,
            crc32_err: d3 & AX_RXD_CRC32_ERR != 0,
            hw_dec: d3 & AX_RXD_HW_DEC != 0,
            sw_dec: d3 & AX_RXD_SW_DEC != 0,
            addr1_match: d3 & AX_RXD_A1_MATCH != 0,
            ampdu: d3 & AX_RXD_AMPDU != 0,
            ..Self::default()
        };
        if long {
            r.frame_type = get8(le32(d, 16), AX_RXD_TYPE_MASK);
            r.mac_id = get8(le32(d, 20), AX_RXD_MAC_ID_MASK);
        }
        r
    }

    /// `PPDU_FILTER_BITMAP`: management and data frames (long descriptor)
    /// wait for the PHY status of their PPDU.
    #[must_use]
    pub fn wants_ppdu(&self) -> bool {
        self.long && (1u32 << self.frame_type) & (PHYSTS_MGNT | PHYSTS_DATA) != 0
    }
}

/// `struct rtw89_rx_phy_ppdu` (the parts used).
#[allow(
    clippy::struct_excessive_bools,
    reason = "the flags of rtw89_rx_phy_ppdu"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhyPpdu {
    pub ppdu_cnt: u8,
    pub to_self: bool,
    pub mac_id: u8,
    pub rate: u16,
    /// IE map of the header (`enum rtw89_phy_status_bitmap` page).
    pub ie: u8,
    /// RSSI in ½ dB + 110 (`rssi_avg`, `rssi[A/B]`), after the RPL
    /// conversion when the IEs parsed.
    pub rssi_avg: u8,
    pub rssi: [u8; 2],
    /// From the MAC info of the user: data / beacon.
    pub has_data: bool,
    pub has_bcn: bool,
    /// IEs parsed (`phy_ppdu->valid`).
    pub valid: bool,
    /// IE01 CFO sample (`rtw89_phy_cfo_parse`), OFDM frames to us.
    pub cfo: Option<i16>,
}

impl PhyPpdu {
    /// `query_ppdu`: signal of a matched frame in dBm
    /// (`RTW89_RSSI_RAW_TO_DBM(max(rssi[A], rssi[B]))`).
    #[must_use]
    pub fn signal_dbm(&self) -> i8 {
        #[allow(clippy::cast_possible_wrap, reason = "≤ 127 after the shift")]
        let r = (self.rssi[0].max(self.rssi[1]) >> 1) as i8;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "110"
        )]
        r.wrapping_sub(MAX_RSSI as i8)
    }

    /// Whether this status updates the statistics of the station with
    /// `mac_id` (`rtw89_core_rx_process_phy_ppdu_iter`).
    #[must_use]
    pub fn for_station(&self, mac_id: u8) -> bool {
        self.to_self && self.mac_id == mac_id
    }
}

/// `rtw89_core_rx_process_mac_ppdu` (AX): offset of the PHY status after
/// the MAC info, data / beacon flags of the first valid user; `None` if
/// invalid.
fn mac_ppdu(p: &[u8], ppdu: &mut PhyPpdu) -> Option<usize> {
    let (w0, w1) = (le32(p, 0), le32(p, 4));
    let rx_cnt_valid = w0 & RTW89_RXINFO_W0_RX_CNT_VLD != 0;
    let plcp = (get(w1, RTW89_RXINFO_W1_PLCP_LEN) as usize) << 3;
    let usr_num = get(w0, RTW89_RXINFO_W0_USR_NUM) as usize;
    if usr_num > PPDU_MAX_USR {
        return None;
    }
    let info = RTW89_PPDU_MAC_INFO_SIZE as usize;
    let usr = RTW89_PPDU_MAC_INFO_USR_SIZE as usize;
    for i in 0..usr_num {
        let u = le32(p, info + i * usr);
        if u & RTW89_RXINFO_USER_MAC_ID_VALID != 0 {
            ppdu.has_data = u & RTW89_RXINFO_USER_DATA != 0;
            ppdu.has_bcn = u & RTW89_RXINFO_USER_BCN != 0;
            break;
        }
    }
    // users padded to 8 bytes
    let mut at = info + usr_num.next_multiple_of(2) * usr;
    if rx_cnt_valid {
        at += RTW89_PPDU_MAC_RX_CNT_SIZE as usize;
    }
    at += plcp;
    (at <= p.len()).then_some(at)
}

/// `rtw89_core_parse_phy_status_ie00` / `ie01` into `rpl_avg` and the CFO.
fn phy_ie(ie: u8, b: &[u8], ppdu: &mut PhyPpdu, rpl_avg: &mut u8) {
    let w0 = le32(b, 0);
    if u32::from(ie) == RTW89_PHYSTS_IE00_CMN_CCK {
        #[allow(clippy::cast_possible_truncation, reason = "9-bit RPL >> 1")]
        {
            *rpl_avg = (get(w0, RTW89_PHY_STS_IE00_W0_RPL) >> 1) as u8;
        }
    } else if u32::from(ie) == RTW89_PHYSTS_IE01_CMN_OFDM {
        if ppdu.rate < RATE_OFDM6 || !ppdu.to_self {
            return;
        }
        *rpl_avg = get8(w0, RTW89_PHY_STS_IE01_W0_RSSI_AVG_FD);
        // cfo_src_fd: S(12,2)
        let t = get(le32(b, 4), RTW89_PHY_STS_IE01_W1_FD_CFO);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "sign_extend32(t, 11)"
        )]
        {
            ppdu.cfo = Some(((t << 4) as u16 as i16) >> 4);
        }
    }
}

/// `rtw89_core_rx_parse_phy_sts` + `convert_rpl_to_rssi`; `false` when the
/// status is not parsed (no conversion, as rtw89).
fn parse_ies(st: &[u8], hdr2: bool, ppdu: &mut PhyPpdu) -> bool {
    if ppdu.ie < CCK_PKT {
        return false;
    }
    let mut pos = PHY_STS_HDR_LEN + if hdr2 { PHY_STS_HDR_LEN } else { 0 };
    let mut rpl_avg = 0u8;
    while pos < st.len() {
        let w0 = le32(st, pos);
        let ie = get8(w0, RTW89_PHY_STS_IEHDR_TYPE);
        let len = match PHYST_IE_LEN_AX[usize::from(ie)] {
            255 => get(w0, RTW89_PHY_STS_IEHDR_LEN) as usize * VAR_LEN_UNIT as usize,
            l => usize::from(l),
        };
        let at = pos;
        pos += len;
        if pos > st.len() || len == 0 {
            return false;
        }
        // only A1-matched statuses, except IE01 (channel index for scans)
        if ppdu.to_self || u32::from(ie) == RTW89_PHYSTS_IE01_CMN_OFDM {
            phy_ie(ie, &st[at..pos], ppdu, &mut rpl_avg);
        }
    }
    let delta = rpl_avg.wrapping_sub(ppdu.rssi_avg);
    for r in &mut ppdu.rssi {
        *r = r.wrapping_add(delta);
    }
    ppdu.rssi_avg = rpl_avg;
    true
}

/// A PPDU status packet (`RTW89_CORE_RX_TYPE_PPDU_STAT`): `None` when the
/// MAC info or the PHY header is invalid (rtw89 then delivers the waiting
/// frames without signal). With an unparsable IE list the header RSSI is
/// still used for the station average (`valid` false).
#[must_use]
pub fn parse_ppdu_status(d: &RxDesc, payload: &[u8]) -> Option<PhyPpdu> {
    let mut ppdu = PhyPpdu {
        ppdu_cnt: d.ppdu_cnt,
        to_self: d.addr1_match,
        mac_id: d.mac_id,
        rate: d.data_rate,
        ..PhyPpdu::default()
    };
    let start = if d.mac_info_valid {
        mac_ppdu(payload, &mut ppdu)?
    } else {
        0
    };
    let st = &payload[start..];
    // rtw89_core_rx_process_phy_ppdu
    let (w0, w1) = (le32(st, 0), le32(st, 4));
    if w0 & RTW89_PHY_STS_HDR_W0_VALID == 0
        || (get(w0, RTW89_PHY_STS_HDR_W0_LEN) as usize) << 3 != st.len()
    {
        return None;
    }
    ppdu.ie = get8(w0, RTW89_PHY_STS_HDR_W0_IE_MAP);
    ppdu.rssi_avg = get8(w0, RTW89_PHY_STS_HDR_W0_RSSI_AVG);
    ppdu.rssi = [
        get8(w1, RTW89_PHY_STS_HDR_W1_RSSI_A),
        get8(w1, RTW89_PHY_STS_HDR_W1_RSSI_B),
    ];
    let hdr2 = w0 & RTW89_PHY_STS_HDR_W0_HDR_2_EN != 0;
    ppdu.valid = parse_ies(st, hdr2, &mut ppdu);
    Some(ppdu)
}

/// `DECLARE_EWMA(rssi, 10, 16)`: the station RSSI averages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EwmaRssi(u32);

impl EwmaRssi {
    /// `ewma_rssi_add`.
    pub fn add(&mut self, v: u8) {
        let v = u32::from(v) << 10;
        self.0 = if self.0 == 0 {
            v
        } else {
            ((self.0 << 4) - self.0 + v) >> 4
        };
    }

    /// `ewma_rssi_read` (½ dB + 110; `rssi_min` of the DIG / EDCCA input).
    #[must_use]
    pub fn read(&self) -> u8 {
        #[allow(clippy::cast_possible_truncation, reason = "byte samples")]
        {
            (self.0 >> 10) as u8
        }
    }
}

/// RX statistics of the AP station (`rtwsta_link->avg_rssi`, `rssi[]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaRx {
    pub avg_rssi: EwmaRssi,
    pub rssi: [EwmaRssi; 2],
}

impl StaRx {
    /// `rtw89_core_rx_process_phy_ppdu_iter` (no antenna diversity).
    pub fn update(&mut self, p: &PhyPpdu) {
        self.avg_rssi.add(p.rssi_avg);
        for (e, &r) in self.rssi.iter_mut().zip(&p.rssi) {
            e.add(r);
        }
    }
}
