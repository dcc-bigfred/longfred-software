//! Layout of `rtw8852b_tables.bin`, written by `tools/rtw89-tables/gen.py`
//! from Linux `rtw89` (GPL-2.0 OR BSD-3-Clause): values printed by the C compiler.

#![allow(missing_docs)]

pub const RTW89_WW: usize = 0;
pub const RTW89_ETSI: usize = 1;
pub const RTW89_FCC: usize = 2;
pub const RTW89_MKK: usize = 3;
pub const RTW89_REGD_NUM: usize = 19;
pub const RTW89_RS_CCK: usize = 0;
pub const RTW89_RS_OFDM: usize = 1;
pub const RTW89_RS_MCS: usize = 2;
pub const RTW89_RS_HEDCM: usize = 3;
pub const RTW89_RS_OFFSET: usize = 4;
pub const RTW89_RS_NUM: usize = 5;
pub const RTW89_RS_LMT_NUM: usize = 3;
pub const RTW89_RS_TX_SHAPE_NUM: usize = 2;
pub const RTW89_BAND_2G: usize = 0;
pub const RTW89_BAND_5G: usize = 1;
pub const RTW89_BAND_NUM: usize = 3;
pub const RTW89_NSS_1: usize = 0;
pub const RTW89_NSS_2: usize = 1;
pub const RTW89_NTX_NUM: usize = 2;
pub const RTW89_BF_NUM: usize = 2;
pub const RTW89_2G_BW_NUM: usize = 2;
pub const RTW89_5G_BW_NUM: usize = 4;
pub const RTW89_2G_CH_NUM: usize = 14;
pub const RTW89_5G_CH_NUM: usize = 53;
pub const RTW89_RU_NUM: usize = 8;
pub const DELTA_SWINGIDX_SIZE: usize = 30;
pub const RTW89_RFK_F_WRF: usize = 0;
pub const RTW89_RFK_F_WM: usize = 1;
pub const RTW89_RFK_F_WS: usize = 2;
pub const RTW89_RFK_F_WC: usize = 3;
pub const RTW89_RFK_F_DELAY: usize = 4;
/// `_txpwr_track_delta_swingidx_5gb_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_5GB_N_LEN: usize = 90;
/// `_txpwr_track_delta_swingidx_5gb_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_5GB_P_LEN: usize = 90;
/// `_txpwr_track_delta_swingidx_5ga_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_5GA_N_LEN: usize = 90;
/// `_txpwr_track_delta_swingidx_5ga_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_5GA_P_LEN: usize = 90;
/// `_txpwr_track_delta_swingidx_2gb_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2GB_N_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2gb_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2GB_P_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2ga_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2GA_N_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2ga_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2GA_P_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2g_cck_b_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2G_CCK_B_N_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2g_cck_b_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2G_CCK_B_P_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2g_cck_a_n` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2G_CCK_A_N_LEN: usize = 30;
/// `_txpwr_track_delta_swingidx_2g_cck_a_p` (bytes).
pub const _TXPWR_TRACK_DELTA_SWINGIDX_2G_CCK_A_P_LEN: usize = 30;
/// `rtw89_8852b_tx_shape_lmt` (bytes).
pub const RTW89_8852B_TX_SHAPE_LMT_LEN: usize = 114;
/// `rtw89_8852b_tx_shape_lmt_ru` (bytes).
pub const RTW89_8852B_TX_SHAPE_LMT_RU_LEN: usize = 57;
/// `rtw89_8852b_txpwr_lmt_2g` (bytes).
pub const RTW89_8852B_TXPWR_LMT_2G_LEN: usize = 6384;
/// `rtw89_8852b_txpwr_lmt_5g` (bytes).
pub const RTW89_8852B_TXPWR_LMT_5G_LEN: usize = 48336;
/// `rtw89_8852b_txpwr_lmt_ru_2g` (bytes).
pub const RTW89_8852B_TXPWR_LMT_RU_2G_LEN: usize = 4256;
/// `rtw89_8852b_txpwr_lmt_ru_5g` (bytes).
pub const RTW89_8852B_TXPWR_LMT_RU_5G_LEN: usize = 16112;
