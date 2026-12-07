//! Host-to-firmware commands of the legacy 8051 firmware (rtw88 `fw.c`
//! `rtw_fw_send_h2c_command`, `fw.h` layouts) and the firmware reports
//! read from the RX path (C2H).
//!
//! Transport: 8-byte command through one of four mailboxes
//! (`REG_HMEBOX0..3`, extension `REG_HMEBOX0..3_EX`), round robin, after the
//! box's busy bit in `REG_HMETFR` cleared (100 µs polls, 3 ms). The 8821A
//! firmware takes no H2C packets (`general_info` / `phydm_info` are skipped
//! for 8051 firmware).
//!
//! Rate adaptation: `rtw_update_sta_info` with the RSSI floor masks, legacy
//! or HT / VHT (WR7).

use crate::hci::RegIo;

const REG_HMETFR: u16 = 0x01CC;
const REG_HMEBOX0: u16 = 0x01D0;
const REG_HMEBOX0_EX: u16 = 0x01F0;

const H2C_RSVD_PAGE: u8 = 0x00;
const H2C_MEDIA_STATUS_RPT: u8 = 0x01;
const H2C_SET_PWR_MODE: u8 = 0x20;
const H2C_RA_INFO: u8 = 0x40;
const H2C_RSSI_MONITOR: u8 = 0x42;
/// `C2H_RA_RPT`.
const C2H_RA_RPT: u8 = 0x0C;

/// `H2C` mailbox still busy after 3 ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum H2cError<E> {
    Io(E),
    Busy,
}

impl<E> From<E> for H2cError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// Mailbox state (`rtwdev->h2c.last_box_num`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mailbox {
    last: u8,
}

impl Mailbox {
    /// `rtw_fw_send_h2c_command`.
    ///
    /// # Errors
    /// I/O error or the mailbox stayed busy.
    pub async fn send<I: RegIo>(
        &mut self,
        io: &mut I,
        cmd: [u8; 8],
    ) -> Result<(), H2cError<I::Error>> {
        let b = self.last;
        let mut free = false;
        for _ in 0..=30 {
            if io.read8(REG_HMETFR).await? >> b & 1 == 0 {
                free = true;
                break;
            }
            io.delay_us(100).await;
        }
        if !free {
            return Err(H2cError::Busy);
        }
        let off = 4 * u16::from(b);
        let w = |i: usize| u32::from_le_bytes([cmd[i], cmd[i + 1], cmd[i + 2], cmd[i + 3]]);
        io.write32(REG_HMEBOX0_EX + off, w(4)).await?;
        io.write32(REG_HMEBOX0 + off, w(0)).await?;
        self.last = (b + 1) % 4;
        Ok(())
    }
}

fn pkt(w0: u32, w1: u32) -> [u8; 8] {
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&w0.to_le_bytes());
    p[4..].copy_from_slice(&w1.to_le_bytes());
    p
}

/// `rtw_fw_media_status_report`.
#[must_use]
pub fn media_status(mac_id: u8, connect: bool) -> [u8; 8] {
    pkt(
        u32::from(H2C_MEDIA_STATUS_RPT) | u32::from(connect) << 8 | u32::from(mac_id) << 16,
        0,
    )
}

/// `rtw_send_rsvd_page_h2c`: reserved page of the `PS-Poll`, `Null` and
/// `QoS Null` templates (no probe response: page 0).
#[must_use]
pub fn rsvd_page(ps_poll: u8, null: u8, qos_null: u8) -> [u8; 8] {
    pkt(
        u32::from(H2C_RSVD_PAGE) | u32::from(ps_poll) << 16 | u32::from(null) << 24,
        u32::from(qos_null),
    )
}

/// `rtw_fw_set_pwr_mode` as `rtw_enter_lps_core` (`RTW_MODE_LPS`, RLBM 1,
/// smart PS 2, `RTW_RF_OFF`) or `rtw_leave_lps_core` (active, `RTW_ALL_ON`);
/// awake interval 1, port 0.
#[must_use]
pub fn set_pwr_mode(lps: bool) -> [u8; 8] {
    let (mode, rlbm, smart, state) = if lps { (1, 1, 2, 0x0) } else { (0, 0, 0, 0xC) };
    pkt(
        u32::from(H2C_SET_PWR_MODE) | mode << 8 | rlbm << 16 | smart << 20 | 1 << 24,
        state << 8,
    )
}

/// `rtw_fw_send_rssi_info`.
#[must_use]
pub fn rssi_info(mac_id: u8, rssi: u8, stbc: bool) -> [u8; 8] {
    pkt(
        u32::from(H2C_RSSI_MONITOR) | u32::from(mac_id) << 8 | u32::from(rssi) << 24,
        u32::from(stbc) << 1,
    )
}

/// Station rate state (`rtw_sta_info` fields of `RA_INFO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RaInfo {
    pub mac_id: u8,
    pub rate_id: u8,
    /// 1 on the first report after association, then 0.
    pub init_ra_lv: u8,
    pub sgi: bool,
    /// `RTW_CHANNEL_WIDTH_*`.
    pub bw_mode: u8,
    pub ldpc: bool,
    pub vht: u8,
    pub ra_mask: u32,
}

/// `rtw_fw_send_ra_info` (`reset_ra_mask` = new association / mask).
#[must_use]
pub fn ra_info(ra: &RaInfo, reset_ra_mask: bool) -> [u8; 8] {
    let w0 = u32::from(H2C_RA_INFO)
        | u32::from(ra.mac_id) << 8
        | (u32::from(ra.rate_id) & 0x1F) << 16
        | (u32::from(ra.init_ra_lv) & 3) << 21
        | u32::from(ra.sgi) << 23
        | (u32::from(ra.bw_mode) & 3) << 24
        | u32::from(ra.ldpc) << 26
        | u32::from(!reset_ra_mask) << 27
        | (u32::from(ra.vht) & 3) << 28
        | 1 << 30; // disable_pt
    pkt(w0, ra.ra_mask)
}

/// `rtw_phy_get_rssi_level` (`RA_FLOOR_UP_GAP` 3 above the old level).
#[must_use]
pub fn rssi_level(old: u8, rssi: u8) -> u8 {
    const TABLE: [u8; 7] = [20, 34, 38, 42, 46, 50, 100];
    for (i, &t) in TABLE.iter().enumerate() {
        let t = if i >= usize::from(old) { t + 3 } else { t };
        if rssi < t {
            #[allow(clippy::cast_possible_truncation, reason = "< 7")]
            return i as u8;
        }
    }
    0
}

/// `RA_MASK_*` of `main.c`.
const CCK_RATES: u32 = 0x0000F;
const OFDM_RATES: u32 = 0x00FF0;
const CCK_IN_BG: u32 = 0x00005;

/// `rtw_rate_mask_rssi`.
const fn mask_rssi(level: u8, cck_only: bool) -> u32 {
    if cck_only {
        return u32::MAX;
    }
    match level {
        0 => u32::MAX,
        1 => 0xFFFF_FFF0,
        2 => 0xFFFF_EFE0,
        3 => 0xFFFF_CFC0,
        4 => 0xFFFF_8F80,
        _ => 0xFFFF_0F00,
    }
}

/// Rate state of a legacy (11a/b/g) AP (`rtw_update_sta_info` without
/// HT/VHT): `supp` = mac80211 rate bitmap of the band (2.4 GHz: 1, 2, 5.5,
/// 11, 6 … 54 Mb/s; 5 GHz: 6 … 54), `level` from [`rssi_level`].
#[must_use]
pub fn legacy_rates(mac_id: u8, g5: bool, supp: u16, level: u8, init: bool) -> RaInfo {
    let (mut mask, rate_id, cck_only) = if g5 {
        (u32::from(supp) << 4, crate::trx::rate_id::G, false)
    } else if supp <= 0xF {
        (u32::from(supp), crate::trx::rate_id::B_20M, true)
    } else {
        (
            u32::from(supp) & (OFDM_RATES | CCK_IN_BG),
            crate::trx::rate_id::BG,
            false,
        )
    };
    let bak = if g5 {
        u32::from(supp) << 4
    } else {
        u32::from(supp)
    };
    mask &= mask_rssi(level, cck_only);
    // rtw_rate_mask_recover
    if mask & !(CCK_RATES | OFDM_RATES) == 0 {
        mask |= bak & !(CCK_RATES | OFDM_RATES);
    }
    if mask == 0 {
        mask |= bak & (CCK_RATES | OFDM_RATES);
    }
    RaInfo {
        mac_id,
        rate_id,
        init_ra_lv: u8::from(init),
        sgi: false,
        bw_mode: 0,
        ldpc: false,
        vht: 0,
        ra_mask: mask,
    }
}

/// HT / VHT of an association (from the AP's elements and the width in use).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HtPhy {
    /// AP RX MCS bitmap byte 0.
    pub ht_mcs: u8,
    /// AP VHT RX MCS map (5 GHz, both VHT).
    pub vht_map: Option<u16>,
    /// `RTW_CHANNEL_WIDTH_*`.
    pub bw: u8,
    /// Short GI of the AP for `bw`.
    pub sgi: bool,
    /// AP receives LDPC (our TX may use it).
    pub ldpc: bool,
}

/// `get_vht_ra_mask` for one spatial stream.
const fn vht_mask(map: u16) -> u32 {
    match map & 3 {
        2 => 0x3FF << 12,
        1 => 0x1FF << 12,
        0 => 0x0FF << 12,
        _ => 0,
    }
}

/// `get_highest_vht_tx_rate` / `get_highest_ht_tx_rate` (1T).
#[must_use]
pub const fn highest_rate(ht: &HtPhy) -> u8 {
    use crate::trx::rate;
    match ht.vht_map {
        Some(m) => match m & 3 {
            2 => rate::VHT1SS_MCS9,
            1 => rate::VHT1SS_MCS8,
            _ => rate::VHT1SS_MCS7,
        },
        None => rate::MCS7,
    }
}

/// `rtw_update_sta_info` for an HT / VHT AP (1 spatial stream); legacy
/// APs as [`legacy_rates`].
#[must_use]
pub fn sta_rates(
    mac_id: u8,
    g5: bool,
    supp: u16,
    ht: Option<&HtPhy>,
    level: u8,
    init: bool,
) -> RaInfo {
    use crate::trx::rate_id as id;
    let Some(h) = ht else {
        return legacy_rates(mac_id, g5, supp, level, init);
    };
    let vht = h.vht_map.filter(|_| g5);
    // RA_MASK_VHT_RATES_1SS | RA_MASK_HT_RATES_1SS
    let mut mask = vht.map_or(u32::from(h.ht_mcs) << 12, vht_mask) & 0x3F_F000;
    let rate_id;
    if g5 {
        mask |= u32::from(supp) << 4;
        if vht.is_some() {
            mask &= 0x3F_F000 | 0x10; // VHT | OFDM_IN_VHT
            rate_id = id::ARFR1_AC_1SS;
        } else {
            mask &= 0x0F_F000 | 0x30; // HT | OFDM_IN_HT_5G
            rate_id = id::GN_N1SS;
        }
    } else {
        mask |= u32::from(supp);
        mask &= 0x0F_F000 | CCK_IN_BG | 0x10; // HT | CCK_IN_HT | OFDM_IN_HT_2G
        rate_id = if h.bw == 1 {
            id::BGN_40M_1SS
        } else {
            id::BGN_20M_1SS
        };
    }
    let bak = mask;
    mask &= mask_rssi(level, false);
    if mask & !(CCK_RATES | OFDM_RATES) == 0 {
        mask |= bak & !(CCK_RATES | OFDM_RATES);
    }
    if mask == 0 {
        mask |= bak & (CCK_RATES | OFDM_RATES);
    }
    RaInfo {
        mac_id,
        rate_id,
        init_ra_lv: u8::from(init),
        sgi: h.sgi,
        bw_mode: h.bw,
        ldpc: h.ldpc,
        vht: u8::from(vht.is_some()),
        ra_mask: mask,
    }
}

/// Rate of the firmware's rate report (`C2H_RA_RPT`, `rtw_fw_ra_report_handle`):
/// `(mac_id, DESC_RATE*)`; the C2H packet is `id, seq, payload…`.
#[must_use]
pub fn ra_report(c2h: &[u8]) -> Option<(u8, u8)> {
    if *c2h.first()? != C2H_RA_RPT || c2h.len() < 2 + 4 {
        return None;
    }
    Some((c2h[3], c2h[2] & 0x7F))
}

#[cfg(test)]
mod tests {
    #[test]
    fn power_save_commands() {
        // rtw_send_rsvd_page_h2c: bytes 1..=4 = probe resp, PS-Poll, Null, QoS Null.
        assert_eq!(rsvd_page(1, 3, 2), [0x00, 0, 1, 3, 2, 0, 0, 0]);
        // LPS: mode 1, RLBM 1, smart PS 2, awake 1; state RF_OFF.
        assert_eq!(set_pwr_mode(true), [0x20, 0x01, 0x21, 0x01, 0, 0x00, 0, 0]);
        // Active: mode 0, awake 1, state ALL_ON (0xC).
        assert_eq!(set_pwr_mode(false), [0x20, 0, 0, 0x01, 0, 0x0C, 0, 0]);
    }

    use super::*;

    #[test]
    fn layouts() {
        assert_eq!(media_status(0, true), [0x01, 0x01, 0x00, 0, 0, 0, 0, 0]);
        assert_eq!(rssi_info(0, 55, false), [0x42, 0, 0, 55, 0, 0, 0, 0]);
        let ra = legacy_rates(0, false, 0x0FFF, 0, true);
        // BG: CCK 1 and 5.5 + OFDM 6..54 (RA_MASK_CCK_IN_BG).
        assert_eq!(ra.ra_mask, 0x0FF5);
        assert_eq!(ra.rate_id, crate::trx::rate_id::BG);
        let p = ra_info(&ra, true);
        assert_eq!(p[0], 0x40);
        assert_eq!(
            u32::from_le_bytes([p[0], p[1], p[2], p[3]]) >> 16,
            6 | 1 << 5 | 1 << 14
        );
        assert_eq!(&p[4..], &0x0FF5u32.to_le_bytes());
    }

    #[test]
    fn rssi_floor_and_recover() {
        assert_eq!(rssi_level(0, 10), 0);
        assert_eq!(rssi_level(0, 40), 2); // thresholds +3: 23, 37, 41
        assert_eq!(rssi_level(3, 40), 3); // 20, 34, 38 kept, then 45
        // Weak signal drops high OFDM rates; CCK-only APs keep all.
        let ra = legacy_rates(0, false, 0x0FFF, 5, false);
        assert_eq!(ra.ra_mask, 0x0F00);
        assert_eq!(legacy_rates(0, false, 0x000F, 5, false).ra_mask, 0xF);
        // 5 GHz: OFDM shifted by 4, rate id G.
        let ra = legacy_rates(0, true, 0x00FF, 0, false);
        assert_eq!((ra.ra_mask, ra.rate_id), (0x0FF0, crate::trx::rate_id::G));
    }

    #[test]
    fn ht_and_vht_masks() {
        use crate::trx::rate_id;
        // 2.4 GHz HT20, AP rates 1..54, MCS 0-7: CCK 1/5.5, OFDM 6, MCS.
        let h = HtPhy {
            ht_mcs: 0xFF,
            vht_map: None,
            bw: 0,
            sgi: true,
            ldpc: false,
        };
        let r = sta_rates(0, false, 0x0FFF, Some(&h), 0, true);
        assert_eq!(
            (r.ra_mask, r.rate_id, r.vht, r.sgi),
            (0x000F_F015, rate_id::BGN_20M_1SS, 0, true)
        );
        // 5 GHz VHT80 MCS0-9: OFDM 6 + VHT 1SS.
        let v = HtPhy {
            vht_map: Some(0xFFFA),
            bw: 2,
            ..h
        };
        let r = sta_rates(0, true, 0x00FF, Some(&v), 0, false);
        assert_eq!(
            (r.ra_mask, r.rate_id, r.vht, r.bw_mode),
            (0x003F_F010, rate_id::ARFR1_AC_1SS, 1, 2)
        );
        assert_eq!(highest_rate(&v), crate::trx::rate::VHT1SS_MCS9);
        // Weak signal: low rates masked off, VHT kept.
        let r = sta_rates(0, true, 0x00FF, Some(&v), 5, false);
        assert_eq!(r.ra_mask & 0xFFF, 0);
    }

    #[test]
    fn ra_report_rate() {
        assert_eq!(ra_report(&[0x0C, 1, 0x8B, 0, 0, 0]), Some((0, 0x0B)));
        assert_eq!(ra_report(&[0x0D, 1, 0, 0, 0, 0]), None);
    }
}
