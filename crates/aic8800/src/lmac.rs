//! FullMAC bring-up messages (`TASK_MM` / `TASK_ME`) in the parameter layout
//! of the Linux `aic8800_fdrv` (`lmac_msg.h`, offsets and sizes taken from the
//! C compiler). Each builder fills a zeroed buffer of `sizeof(struct …)` like
//! `rwnx_msg_zalloc` and returns that length.

use crate::userconfig::{TxPwrLvlV2, TxPwrOfst, UserConfig};

/// `sizeof` of the request structs.
pub const SET_STACK_START_LEN: usize = 4;
pub const GET_FW_VERSION_LEN: usize = 1;
pub const TXPWR_LVL_LEN: usize = 95;
pub const TXPWR_OFST_LEN: usize = 86;
pub const RF_CONFIG_LEN: usize = 260;
pub const RF_CALIB_LEN: usize = 24;
pub const GET_MAC_ADDR_LEN: usize = 4;
pub const ME_CONFIG_LEN: usize = 112;
pub const ME_CHAN_CONFIG_LEN: usize = 254;

fn zeroed(out: &mut [u8], len: usize) -> Option<&mut [u8]> {
    let o = out.get_mut(..len)?;
    o.fill(0);
    Some(o)
}

#[allow(clippy::cast_sign_loss)]
const fn byte(v: i8) -> u8 {
    v as u8
}

/// `mm_set_stack_start_req {is_stack_start, efuse_valid, set_vendor_info,
/// fwtrace_redir}`. DC/DW with `USE_5G`: `(1, 0, 0, fwlog = 0)`.
#[must_use]
pub fn set_stack_start(
    on: u8,
    efuse_valid: u8,
    vendor_info: u8,
    fwtrace: u8,
    out: &mut [u8],
) -> Option<usize> {
    let o = zeroed(out, SET_STACK_START_LEN)?;
    o.copy_from_slice(&[on, efuse_valid, vendor_info, fwtrace]);
    Some(SET_STACK_START_LEN)
}

/// `MM_GET_FW_VERSION_REQ`: one zero byte.
#[must_use]
pub fn get_fw_version(out: &mut [u8]) -> Option<usize> {
    zeroed(out, GET_FW_VERSION_LEN)?;
    Some(GET_FW_VERSION_LEN)
}

/// `mm_set_txpwr_lvl_req` with `txpwr_lvl_v2` (sub id ≥ 1) at offset 0.
#[must_use]
pub fn txpwr_lvl_v2(l: &TxPwrLvlV2, out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, TXPWR_LVL_LEN)?;
    o[0] = l.enable;
    for (d, s) in o[1..13].iter_mut().zip(l.pwrlvl_11b_11ag_2g4) {
        *d = byte(s);
    }
    for (d, s) in o[13..23].iter_mut().zip(l.pwrlvl_11n_11ac_2g4) {
        *d = byte(s);
    }
    for (d, s) in o[23..35].iter_mut().zip(l.pwrlvl_11ax_2g4) {
        *d = byte(s);
    }
    Some(TXPWR_LVL_LEN)
}

/// `mm_set_txpwr_ofst_req` with `txpwr_ofst_conf_t` at offset 0.
#[must_use]
pub fn txpwr_ofst(c: &TxPwrOfst, out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, TXPWR_OFST_LEN)?;
    o[..8].copy_from_slice(&[
        c.enable,
        byte(c.chan_1_4),
        byte(c.chan_5_9),
        byte(c.chan_10_13),
        byte(c.chan_36_64),
        byte(c.chan_100_120),
        byte(c.chan_122_140),
        byte(c.chan_142_165),
    ]);
    Some(TXPWR_OFST_LEN)
}

/// `mm_set_rf_config_req {table_sel, table_ofst, table_num = 16, deft_page = 0,
/// data[256]}`; `table` is copied from the start of `data`.
#[must_use]
pub fn rf_config(ofst: u8, sel: u8, table: &[u32], out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, RF_CONFIG_LEN)?;
    o[..4].copy_from_slice(&[sel, ofst, 16, 0]);
    let data = o.get_mut(4..4 + table.len() * 4)?;
    for (d, w) in data.chunks_exact_mut(4).zip(table) {
        d.copy_from_slice(&w.to_le_bytes());
    }
    Some(RF_CONFIG_LEN)
}

/// `mm_set_rf_calib_req` for DC/DW.
#[must_use]
pub fn rf_calib_dcdw(cfg: &UserConfig, out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, RF_CALIB_LEN)?;
    o[0..4].copy_from_slice(&0x0f8f_u32.to_le_bytes());
    o[4..8].copy_from_slice(&0_u32.to_le_bytes());
    o[8..12].copy_from_slice(&0x0c34_c008_u32.to_le_bytes());
    o[12..16].copy_from_slice(&0_u32.to_le_bytes());
    o[16..20].copy_from_slice(&0x0026_4203_u32.to_le_bytes());
    if cfg.xtal_enable != 0 {
        o[20] = cfg.xtal_cap;
        o[21] = cfg.xtal_cap_fine;
    }
    Some(RF_CALIB_LEN)
}

/// `mm_get_mac_addr_req {get = 1}`.
#[must_use]
pub fn get_mac_addr(out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, GET_MAC_ADDR_LEN)?;
    o.copy_from_slice(&1_u32.to_le_bytes());
    Some(GET_MAC_ADDR_LEN)
}

/// HT/VHT/HE capabilities and PHY limits of `ME_CONFIG_REQ`.
///
/// [`MeConfig::dcdw_default`] reproduces what `rwnx_send_me_config_req` sends
/// for DC/DW on Linux ≥ 5.13 with the default module parameters (2.4 GHz band,
/// 1 spatial stream, 20/40 MHz, no 80 MHz). The bytes come from cfg80211 state
/// on the host, not from the dongle. [DO WERYFIKACJI z usbmon na TX1U.]
// Mirrors `struct me_config_req` field by field.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeConfig {
    pub ht_capa_info: u16,
    pub a_mpdu_param: u8,
    /// `ieee80211_mcs_info`: `rx_mask[10]`, `rx_highest` LE, `tx_params`, 3 reserved.
    pub ht_mcs: [u8; 16],
    pub vht_supp: bool,
    pub vht_capa_info: u32,
    pub vht_rx_mcs_map: u16,
    pub vht_rx_highest: u16,
    pub vht_tx_mcs_map: u16,
    pub vht_tx_highest: u16,
    pub he_supp: bool,
    pub he_mac_cap: [u8; 6],
    pub he_phy_cap: [u8; 11],
    /// rx/tx 80, rx/tx 160, rx/tx 80+80.
    pub he_mcs: [u16; 6],
    pub he_ppe_thres: [u8; 3],
    pub tx_lft: u16,
    pub phy_bw_max: u8,
    pub ht_supp: bool,
    pub he_ul_on: bool,
    pub ps_on: bool,
    pub ant_div_on: bool,
    pub dpsm: bool,
}

/// `PHY_CHNL_BW_40`.
pub const PHY_CHNL_BW_40: u8 = 1;

impl MeConfig {
    /// See the type docs. Derivation (`rwnx_mod_params.c`, `rwnx_main.c`):
    /// - HT: `RWNX_HT_CAPABILITIES` + RX STBC (1 << 8), LDPC, 20/40, max
    ///   A-MSDU, SGI20/40 → `0x0963`; A-MPDU 64K / 16 µs → `0x1F`; MCS0–7 +
    ///   MCS32, `rx_highest` 150, TX MCS defined.
    /// - VHT (2.4 GHz band): `7 << 23` | RX STBC | RX LDPC | SU/MU beamformee,
    ///   STS 3 | MU beamformer | A-MSDU 1 → `0x0398_7111`; MCS 0–9, 1 SS,
    ///   `rx/tx_highest` 180 (40 MHz).
    /// - HE: ALL-ACK; 40 MHz in 2.4 G + 40/80 in 5 G; LDPC, 0.8 µs GI,
    ///   midamble, NDP 4x LTF, Doppler, STBC RX, DCM 16-QAM, partial BW,
    ///   SU beamformee STS 4, NG16, codebooks, triggered feedback, PPE, 20 in
    ///   40 MHz, full-BW SU over MU; MCS 0–9 1 SS; PPE thresholds `{0x18, 0x1C, 0x07}`.
    /// - `tx_lft` 1000 ms, max BW 40 MHz, PS allowed, antenna diversity on.
    #[must_use]
    pub const fn dcdw_default() -> Self {
        Self {
            ht_capa_info: 0x0963,
            a_mpdu_param: 0x1F,
            ht_mcs: [0xFF, 0, 0, 0, 0x01, 0, 0, 0, 0, 0, 150, 0, 0x01, 0, 0, 0],
            vht_supp: true,
            vht_capa_info: 0x0398_7111,
            vht_rx_mcs_map: 0xFFFE,
            vht_rx_highest: 180,
            vht_tx_mcs_map: 0xFFFE,
            vht_tx_highest: 180,
            he_supp: true,
            he_mac_cap: [0, 0, 0x02, 0, 0, 0],
            he_phy_cap: [
                0x06, 0xE0, 0x2B, 0x58, 0x0D, 0xC0, 0xCF, 0x00, 0x02, 0x30, 0x00,
            ],
            he_mcs: [0xFFFD, 0xFFFD, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF],
            he_ppe_thres: [0x18, 0x1C, 0x07],
            tx_lft: 1000,
            phy_bw_max: PHY_CHNL_BW_40,
            ht_supp: true,
            he_ul_on: false,
            ps_on: true,
            ant_div_on: true,
            dpsm: false,
        }
    }

    /// `me_config_req` (112 bytes).
    #[must_use]
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let o = zeroed(out, ME_CONFIG_LEN)?;
        // mac_htcapability @0
        o[0..2].copy_from_slice(&self.ht_capa_info.to_le_bytes());
        o[2] = self.a_mpdu_param;
        o[3..19].copy_from_slice(&self.ht_mcs);
        // mac_vhtcapability @32
        if self.vht_supp {
            o[32..36].copy_from_slice(&self.vht_capa_info.to_le_bytes());
            o[36..38].copy_from_slice(&self.vht_rx_mcs_map.to_le_bytes());
            o[38..40].copy_from_slice(&self.vht_rx_highest.to_le_bytes());
            o[40..42].copy_from_slice(&self.vht_tx_mcs_map.to_le_bytes());
            o[42..44].copy_from_slice(&self.vht_tx_highest.to_le_bytes());
        }
        // mac_hecapability @44
        o[44..50].copy_from_slice(&self.he_mac_cap);
        o[50..61].copy_from_slice(&self.he_phy_cap);
        for (i, v) in self.he_mcs.iter().enumerate() {
            o[62 + 2 * i..64 + 2 * i].copy_from_slice(&v.to_le_bytes());
        }
        o[74..77].copy_from_slice(&self.he_ppe_thres);
        o[100..102].copy_from_slice(&self.tx_lft.to_le_bytes());
        o[102] = self.phy_bw_max;
        o[103] = u8::from(self.ht_supp);
        o[104] = u8::from(self.vht_supp);
        o[105] = u8::from(self.he_supp);
        o[106] = u8::from(self.he_ul_on);
        o[107] = u8::from(self.ps_on);
        o[108] = u8::from(self.ant_div_on);
        o[109] = u8::from(self.dpsm);
        Some(ME_CONFIG_LEN)
    }
}

/// 2.4 GHz channels 1–14 of `rwnx_2ghz_channels`.
pub const CHANNELS_2G4: [u16; 14] = [
    2412, 2417, 2422, 2427, 2432, 2437, 2442, 2447, 2452, 2457, 2462, 2467, 2472, 2484,
];

/// `me_chan_config_req` for a 2.4 GHz-only dongle: `mac_chan_def {freq, band =
/// 2.4 GHz (0), flags, tx_power}` per channel. With the driver's world domain
/// `"00"` (2380–2520 MHz, 20 dBm, no flags) every channel is enabled at
/// 20 dBm. [DO WERYFIKACJI z usbmon.]
#[must_use]
pub fn me_chan_config_2g4(channels: &[u16], tx_power_dbm: i8, out: &mut [u8]) -> Option<usize> {
    let o = zeroed(out, ME_CHAN_CONFIG_LEN)?;
    let n = channels.len().min(14);
    for (i, f) in channels.iter().take(n).enumerate() {
        let e = &mut o[i * 6..i * 6 + 6];
        e[0..2].copy_from_slice(&f.to_le_bytes());
        e[2] = 0; // NL80211_BAND_2GHZ
        e[3] = 0; // flags
        e[4] = byte(tx_power_dbm);
    }
    o[252] = u8::try_from(n).ok()?;
    o[253] = 0;
    Some(ME_CHAN_CONFIG_LEN)
}

/// `mm_set_stack_start_cfm`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackStartCfm {
    pub is_5g_support: bool,
    pub vendor_info: u8,
}

impl StackStartCfm {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        Some(Self {
            is_5g_support: *p.first()? != 0,
            vendor_info: *p.get(1)?,
        })
    }
}

/// `mm_version_cfm` (28 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VersionCfm {
    pub version_lmac: u32,
    pub version_machw_1: u32,
    pub version_machw_2: u32,
    pub version_phy_1: u32,
    pub version_phy_2: u32,
    pub features: u32,
    pub max_sta_nb: u16,
    pub max_vif_nb: u8,
}

impl VersionCfm {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        let w = |i: usize| -> Option<u32> {
            Some(u32::from_le_bytes(p.get(i..i + 4)?.try_into().ok()?))
        };
        Some(Self {
            version_lmac: w(0)?,
            version_machw_1: w(4)?,
            version_machw_2: w(8)?,
            version_phy_1: w(12)?,
            version_phy_2: w(16)?,
            features: w(20)?,
            max_sta_nb: u16::from_le_bytes(p.get(24..26)?.try_into().ok()?),
            max_vif_nb: *p.get(26)?,
        })
    }
}

/// `mm_set_rf_calib_cfm` (gain table addresses).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RfCalibCfm {
    pub rxgain_24g_addr: u32,
    pub rxgain_5g_addr: u32,
    pub txgain_24g_addr: u32,
    pub txgain_5g_addr: u32,
}

impl RfCalibCfm {
    #[must_use]
    pub fn parse(p: &[u8]) -> Option<Self> {
        let w = |i: usize| -> Option<u32> {
            Some(u32::from_le_bytes(p.get(i..i + 4)?.try_into().ok()?))
        };
        Some(Self {
            rxgain_24g_addr: w(0)?,
            rxgain_5g_addr: w(4)?,
            txgain_24g_addr: w(8)?,
            txgain_5g_addr: w(12)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn me_config_layout() {
        let mut b = [0xAAu8; ME_CONFIG_LEN];
        assert_eq!(MeConfig::dcdw_default().encode(&mut b), Some(112));
        assert_eq!(&b[0..3], &[0x63, 0x09, 0x1F]);
        assert_eq!(b[3], 0xFF); // MCS0-7
        assert_eq!(b[7], 0x01); // MCS32
        assert_eq!(&b[13..16], &[150, 0, 0x01]);
        assert_eq!(&b[32..36], &0x0398_7111u32.to_le_bytes());
        assert_eq!(&b[62..64], &[0xFD, 0xFF]);
        assert_eq!(&b[74..77], &[0x18, 0x1C, 0x07]);
        assert_eq!(&b[100..110], &[0xE8, 0x03, 1, 1, 1, 1, 0, 1, 1, 0]);
        assert_eq!(&b[110..], &[0, 0]);
    }

    #[test]
    fn chan_config_layout() {
        let mut b = [0xAAu8; ME_CHAN_CONFIG_LEN];
        assert_eq!(me_chan_config_2g4(&CHANNELS_2G4, 20, &mut b), Some(254));
        assert_eq!(&b[0..6], &[0x6C, 0x09, 0, 0, 20, 0]);
        assert_eq!(&b[78..84], &[0xB4, 0x09, 0, 0, 20, 0]); // 2484
        assert!(b[84..252].iter().all(|&x| x == 0));
        assert_eq!(&b[252..], &[14, 0]);
    }

    #[test]
    fn rf_messages() {
        let mut b = [0u8; RF_CONFIG_LEN];
        assert_eq!(rf_config(16, 1, &[0x0403_0201; 32], &mut b), Some(260));
        assert_eq!(&b[..8], &[1, 16, 16, 0, 1, 2, 3, 4]);
        assert!(b[132..].iter().all(|&x| x == 0));
        let mut c = [0u8; RF_CALIB_LEN];
        assert_eq!(rf_calib_dcdw(&UserConfig::default(), &mut c), Some(24));
        assert_eq!(&c[..4], &[0x8F, 0x0F, 0, 0]);
        assert_eq!(&c[16..24], &[0x03, 0x42, 0x26, 0, 0, 0, 0, 0]);
        let mut t = [0u8; TXPWR_LVL_LEN];
        assert_eq!(
            txpwr_lvl_v2(&UserConfig::default().txpwr_lvl_v2, &mut t),
            Some(95)
        );
        assert_eq!(&t[..2], &[1, 20]);
        assert_eq!(t[34], 15);
        assert!(t[35..].iter().all(|&x| x == 0));
    }
}
