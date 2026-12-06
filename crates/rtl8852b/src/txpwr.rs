//! TX power of the 8852B on a 2.4 GHz channel (rtw89 `phy.c`
//! `rtw89_phy_set_txpwr_{byrate,offset,limit,limit_ru}_ax` and
//! `rtw8852b_common.c` `__rtw8852bx_set_txpwr`): power by rate, rate
//! offsets, TX shape (DFIR of CCK, OFDM triangular window), the regulatory
//! limits and the RU limits for one and two TX paths, then the TX power
//! reference.
//!
//! The tables come from the firmware elements (`TXPWR_BYRATE`,
//! `TXPWR_LMT_2GHZ`, `TXPWR_LMT_RU_2GHZ`, `TX_SHAPE_LMT` of the chip's RFE
//! type), else from the driver tables, as in `rtw89_load_rfe_data_from_fw`.
//! [`load`] keeps only what a 2.4 GHz channel of the AX MAC reads: band 2G,
//! bandwidth index 0, no OFDMA, NSS 1–2, and the limits of one regulation
//! with the worldwide fallback already resolved.
//!
//! No SAR, no 6 GHz TPE, no antenna gain (`rtw89_query_sar` without a
//! source and `rtw89_phy_get_tpe_constraint` off 6 GHz both give the MAC
//! maximum, 63).

use longfred_80211::files::FirmwareFiles;

use crate::bb;
use crate::channel::{Bw, Chan};
use crate::elements::{Elements, Txpwr, id};
use crate::hci::RegIo;
use crate::ops::Op;
use crate::regs::{
    B_TXSHAPE_TRIANGULAR_CFG, R_AX_PWR_BY_RATE, R_AX_PWR_LMT, R_AX_PWR_RATE_OFST_CTRL,
    R_AX_PWR_RU_LMT, R_DCFO_OPT, R_TXFIR0,
};
use crate::tables::{Tables, TablesError};
use crate::tables_layout::{
    RTW89_2G_BW_NUM, RTW89_2G_CH_NUM, RTW89_BAND_NUM, RTW89_BF_NUM, RTW89_NTX_NUM, RTW89_REGD_NUM,
    RTW89_RS_CCK, RTW89_RS_HEDCM, RTW89_RS_LMT_NUM, RTW89_RS_MCS, RTW89_RS_OFDM, RTW89_RS_OFFSET,
    RTW89_RS_TX_SHAPE_NUM, RTW89_RU_NUM, RTW89_WW,
};

/// `enum rtw89_regulation_type`: `RTW89_ETSI`.
pub const REGD_ETSI: u8 = 1;

const CH: usize = RTW89_2G_CH_NUM;
/// RU sizes the AX page has (`RTW89_RU26`, `RU52`, `RU106`).
const RU_AX: usize = 3;
/// `RTW89_RATE_MCS_NUM_AX`.
const MCS_AX: usize = 12;
/// `RTW89_RATE_OFFSET_NUM_AX`.
const OFFSET_AX: usize = 5;
/// `__RTW89_RATE_MCS_NUM`, `__RTW89_RATE_OFFSET_NUM`, `RTW89_NSS_NUM`,
/// `RTW89_NSS_HEDCM_NUM`, `RTW89_OFDMA_NUM`, `RTW89_BYR_BW_NUM`,
/// `NUM_OF_RTW89_REG_6GHZ_POWER`: bounds of the firmware entry checks.
const MCS_ALL: u8 = 16;
const OFFSET_ALL: u8 = 8;
const NSS_ALL: u8 = 4;
const NSS_HEDCM: u8 = 2;
const OFDMA_ALL: u8 = 2;
const BYR_BW_ALL: u8 = 6;
const REG6_ALL: u8 = 3;
/// `RTW89_SAR_TXPWR_MAC_MAX`.
const MAC_MAX: i8 = 63;
/// `sizeof(struct rtw89_fw_txpwr_byrate_entry)`, the largest entry used.
const ENTRY_MAX: usize = 11;
/// 32-bit words of the AX limit page (`RTW89_TXPWR_LMT_PAGE_SIZE_AX` / 4)
/// and of the RU limit page (`RTW89_TXPWR_LMT_RU_PAGE_SIZE_AX` / 4).
const LMT_WORDS: usize = 10;
const RU_WORDS: usize = 6;

/// DFIR coefficients of `rtw8852bx_bb_set_tx_shape_dfir` (`R_TXFIR0`…).
const DFIR_FLAT: [u32; 8] = [
    0x023D_23FF,
    0x0029_B354,
    0x000F_C1C8,
    0x00FD_B053,
    0x00F8_6F9A,
    0x06FA_EF92,
    0x00FE_5FCC,
    0x00FF_DFF5,
];
const DFIR_SHARP: [u32; 8] = [
    0x023D_83FF,
    0x002C_636A,
    0x0013_F204,
    0x0000_8090,
    0x00F8_7FB0,
    0x06F9_9F83,
    0x00FD_BFBA,
    0x0000_3FF5,
];
const DFIR_SHARP_14: [u32; 8] = [
    0x023B_13FF,
    0x001C_42DE,
    0x00FD_B0AD,
    0x00F6_0F6E,
    0x00FD_8F92,
    0x0602_D011,
    0x0001_C02C,
    0x00FF_F00A,
];

/// Rows of 14 channels of the limits (`[bw][ntx][rs][bf]`) and of the
/// RU limits (`[ru][ntx]`).
const LMT_ROWS: usize = RTW89_2G_BW_NUM * RTW89_NTX_NUM * RTW89_RS_LMT_NUM * RTW89_BF_NUM;
const RU_ROWS: usize = RU_AX * RTW89_NTX_NUM;

/// Row of `lmt[bw][ntx][rs][bf]`.
const fn lmt_row(bw: usize, ntx: usize, rs: usize, bf: usize) -> usize {
    ((bw * RTW89_NTX_NUM + ntx) * RTW89_RS_LMT_NUM + rs) * RTW89_BF_NUM + bf
}

/// The TX power tables of one regulation, 2.4 GHz, in RF units
/// (`txpwr_factor_rf` = 2: ¼ dB).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxPower {
    /// `byr[RTW89_BAND_2G][0]`.
    pub cck: [i8; 4],
    pub ofdm: [i8; 8],
    /// `mcs[RTW89_NON_OFDMA][nss]`.
    pub mcs: [[i8; MCS_AX]; 2],
    pub hedcm: [[i8; 4]; 2],
    pub offset: [i8; OFFSET_AX],
    /// Limits, rows [`lmt_row`] of 14 channels: the regulation's value,
    /// else the worldwide one.
    pub lmt: [[i8; CH]; LMT_ROWS],
    /// RU limits, rows `ru * 2 + ntx`.
    pub lmt_ru: [[i8; CH]; RU_ROWS],
    /// `rtw89_get_tx_shape_idx` for CCK and OFDM.
    pub shape: [u8; RTW89_RS_TX_SHAPE_NUM],
}

impl Default for TxPower {
    fn default() -> Self {
        Self {
            cck: [0; 4],
            ofdm: [0; 8],
            mcs: [[0; MCS_AX]; 2],
            hedcm: [[0; 4]; 2],
            offset: [0; OFFSET_AX],
            lmt: [[0; CH]; LMT_ROWS],
            lmt_ru: [[0; CH]; RU_ROWS],
            shape: [0; RTW89_RS_TX_SHAPE_NUM],
        }
    }
}

/// `txpwr_rf_to_mac`: ¼ dB to ½ dB.
const fn rf_to_mac(v: i8) -> i8 {
    v >> 1
}

/// `rtw89_channel_to_idx` (2 GHz; unknown channels give 0 as in rtw89).
fn ch_idx(ch: u8) -> usize {
    if (1..=14).contains(&ch) {
        usize::from(ch - 1)
    } else {
        0
    }
}

fn word(b: &[i8]) -> u32 {
    #[allow(clippy::cast_sign_loss, reason = "register bytes")]
    u32::from_le_bytes([b[0] as u8, b[1] as u8, b[2] as u8, b[3] as u8])
}

fn words<const N: usize>(b: &[i8]) -> [u32; N] {
    let mut w = [0u32; N];
    for (o, c) in w.iter_mut().zip(b.chunks_exact(4)) {
        *o = word(c);
    }
    w
}

impl TxPower {
    /// `rtw89_phy_raw_byr_seek` + store of one byte; places the AX MAC
    /// never reads are dropped.
    fn byr_put(&mut self, rs: u8, nss: u8, idx: u8, v: i8) {
        let i = usize::from(idx);
        let n = usize::from(nss);
        let slot = match usize::from(rs) {
            RTW89_RS_CCK => self.cck.get_mut(i),
            RTW89_RS_OFDM => self.ofdm.get_mut(i),
            RTW89_RS_MCS => self.mcs.get_mut(n).and_then(|m| m.get_mut(i)),
            RTW89_RS_HEDCM => self.hedcm.get_mut(n).and_then(|m| m.get_mut(i)),
            RTW89_RS_OFFSET => self.offset.get_mut(i),
            _ => None,
        };
        if let Some(s) = slot {
            *s = v;
        }
    }

    /// One `rtw89_txpwr_byrate_cfg` / firmware byrate entry of band 2G,
    /// bandwidth 0, no OFDMA.
    fn byr_entry(&mut self, rs: u8, nss: u8, shf: u8, len: u8, data: u32) {
        for i in 0..len {
            #[allow(clippy::cast_possible_truncation, reason = "one byte")]
            let v = data.checked_shr(8 * u32::from(i)).unwrap_or(0) as u8;
            #[allow(clippy::cast_possible_wrap, reason = "s8 table value")]
            self.byr_put(rs, nss, shf.wrapping_add(i), v as i8);
        }
    }

    /// `rtw89_phy_read_txpwr_limit` (2 GHz, no SAR / TPE / antenna gain).
    fn limit(&self, bw: usize, ntx: usize, rs: usize, bf: usize, ch: u8) -> i8 {
        rf_to_mac(self.lmt[lmt_row(bw, ntx, rs, bf)][ch_idx(ch)]).min(MAC_MAX)
    }

    /// `rtw89_phy_read_txpwr_limit_ru`.
    fn limit_ru(&self, ru: usize, ntx: usize, ch: u8) -> i8 {
        rf_to_mac(self.lmt_ru[ru * RTW89_NTX_NUM + ntx][ch_idx(ch)]).min(MAC_MAX)
    }

    /// The 11 words of `rtw89_phy_set_txpwr_byrate_ax` from
    /// `R_AX_PWR_BY_RATE`: NSS 1 CCK, OFDM, MCS, HE DCM; NSS 2 MCS, HE DCM.
    #[must_use]
    pub fn byrate_words(&self) -> [u32; 11] {
        let mut b = [0i8; 44];
        let parts: [&[i8]; 6] = [
            &self.cck,
            &self.ofdm,
            &self.mcs[0],
            &self.hedcm[0],
            &self.mcs[1],
            &self.hedcm[1],
        ];
        let mut at = 0;
        for p in parts {
            for (o, &v) in b[at..at + p.len()].iter_mut().zip(p) {
                *o = rf_to_mac(v);
            }
            at += p.len();
        }
        words(&b)
    }

    /// `rtw89_phy_set_txpwr_offset_ax`: five nibbles for
    /// `R_AX_PWR_RATE_OFST_CTRL[19:0]`.
    #[must_use]
    pub fn offset_field(&self) -> u32 {
        self.offset.iter().enumerate().fold(0, |acc, (i, &v)| {
            #[allow(clippy::cast_sign_loss, reason = "4-bit field of an s8")]
            let n = u32::from(rf_to_mac(v) as u8) & 0xF;
            acc | n << (4 * i)
        })
    }

    /// `struct rtw89_txpwr_limit_ax` of `ntx` for channel `c`
    /// (`rtw89_phy_fill_txpwr_limit_{20m,40m}_ax`).
    #[must_use]
    pub fn limit_page(&self, c: &Chan, ntx: usize) -> [i8; 40] {
        // byte offsets in the page: cck_20m, cck_40m, ofdm, mcs_20m[0..8],
        // mcs_40m[0..4], …
        const CCK20: usize = 0;
        const CCK40: usize = 2;
        const OFDM: usize = 4;
        const MCS20: usize = 6;
        const MCS40: usize = 22;
        let mut p = [0i8; 40];
        let ch = c.central;
        let mut fill = |at: usize, bw: usize, rs: usize, ch: u8| {
            for bf in 0..RTW89_BF_NUM {
                p[at + bf] = self.limit(bw, ntx, rs, bf, ch);
            }
        };
        match c.bw {
            Bw::B20 => {
                fill(CCK20, 0, RTW89_RS_CCK, ch);
                fill(CCK40, 1, RTW89_RS_CCK, ch);
                fill(OFDM, 0, RTW89_RS_OFDM, ch);
                fill(MCS20, 0, RTW89_RS_MCS, ch);
            }
            Bw::B40 => {
                fill(CCK20, 0, RTW89_RS_CCK, ch.wrapping_sub(2));
                fill(CCK40, 1, RTW89_RS_CCK, ch);
                fill(OFDM, 0, RTW89_RS_OFDM, c.primary);
                fill(MCS20, 0, RTW89_RS_MCS, ch.wrapping_sub(2));
                fill(MCS20 + 2, 0, RTW89_RS_MCS, ch.wrapping_add(2));
                fill(MCS40, 1, RTW89_RS_MCS, ch);
            }
        }
        p
    }

    /// `struct rtw89_txpwr_limit_ru_ax` of `ntx` for channel `c`: RU26,
    /// RU52, RU106, eight sections each.
    #[must_use]
    pub fn limit_ru_page(&self, c: &Chan, ntx: usize) -> [i8; 24] {
        let mut p = [0i8; 24];
        let ch = c.central;
        for ru in 0..RU_AX {
            let row = &mut p[ru * 8..ru * 8 + 8];
            match c.bw {
                Bw::B20 => row[0] = self.limit_ru(ru, ntx, ch),
                Bw::B40 => {
                    row[0] = self.limit_ru(ru, ntx, ch.wrapping_sub(2));
                    row[1] = self.limit_ru(ru, ntx, ch.wrapping_add(2));
                }
            }
        }
        p
    }
}

/// Calls `f` for each entry of a firmware TX power element: `ent_sz`
/// bytes, cut or zero-extended to `size` (`rtw89_txpwr_entcpy`); entries
/// longer than `size` count only when the extra bytes are 0
/// (`__fw_txpwr_entry_acceptable`).
async fn for_each_entry<F: FirmwareFiles>(
    files: &mut F,
    t: &Txpwr,
    size: usize,
    f: &mut dyn FnMut(&[u8; ENTRY_MAX]),
) -> Result<(), TablesError<F::Error>> {
    if t.ent_sz == 0 {
        return Ok(());
    }
    let mut cursor = t.entries().cursor();
    while let Some(raw) = cursor.next_entry(files).await? {
        let mut entry = [0u8; ENTRY_MAX];
        let used = raw.len().min(size);
        entry[..used].copy_from_slice(&raw[..used]);
        if raw[used..].iter().all(|&x| x == 0) {
            f(&entry);
        }
    }
    Ok(())
}

/// The four tables: firmware element, driver table, entry size
/// (`sizeof` of the firmware entry struct).
const SOURCES: [(u32, &str, usize); 4] = [
    (id::TXPWR_BYRATE, "rtw89_8852b_txpwr_byrate", ENTRY_MAX),
    (id::TXPWR_LMT_2GHZ, "rtw89_8852b_txpwr_lmt_2g", 7),
    (id::TXPWR_LMT_RU_2GHZ, "rtw89_8852b_txpwr_lmt_ru_2g", 5),
    (id::TX_SHAPE_LMT, "rtw89_8852b_tx_shape_lmt", 5),
];
const BYRATE: usize = 0;
const LMT: usize = 1;
const LMT_RU: usize = 2;
const SHAPE: usize = 3;

/// The tables being loaded: worldwide limits beside the regulation's.
struct Loading {
    p: TxPower,
    regd: usize,
    ww: [[i8; CH]; LMT_ROWS],
    ww_ru: [[i8; CH]; RU_ROWS],
    /// Driver `rtw89_8852b_tx_shape_lmt` values (u8) of 2G CCK, OFDM.
    shape: [i8; RTW89_RS_TX_SHAPE_NUM],
}

impl Loading {
    /// One firmware entry of source `k` (`rtw89_fw_load_txpwr_byrate`,
    /// `…_lmt_2ghz`, `…_lmt_ru_2ghz`, `rtw89_fw_load_tx_shape_lmt` with
    /// their `*_entry_valid` checks); only 2 GHz and the regulation / WW.
    fn entry(&mut self, k: usize, e: &[u8; ENTRY_MAX]) {
        let rg = self.regd;
        #[allow(clippy::cast_possible_wrap, reason = "s8 entry values")]
        match k {
            BYRATE => {
                let (band, nss, rs, shf, len) = (e[0], e[1], e[2], e[3], e[4]);
                let data = u32::from_le_bytes([e[5], e[6], e[7], e[8]]);
                let (bw, ofdma) = (e[9], e[10]);
                let end = shf.saturating_add(len);
                let ok = usize::from(band) < RTW89_BAND_NUM
                    && bw < BYR_BW_ALL
                    && match usize::from(rs) {
                        RTW89_RS_CCK => end <= 4,
                        RTW89_RS_OFDM => end <= 8,
                        RTW89_RS_MCS => end <= MCS_ALL && nss < NSS_ALL && ofdma < OFDMA_ALL,
                        RTW89_RS_HEDCM => end <= 4 && nss < NSS_HEDCM && ofdma < OFDMA_ALL,
                        RTW89_RS_OFFSET => end <= OFFSET_ALL,
                        _ => false,
                    };
                if ok && band == 0 && bw == 0 && ofdma == 0 {
                    self.p.byr_entry(rs, nss, shf, len, data);
                }
            }
            LMT => {
                let [bw, nt, rs, bf, r, ch] = [e[0], e[1], e[2], e[3], e[4], e[5]].map(usize::from);
                let ok = bw < RTW89_2G_BW_NUM
                    && nt < RTW89_NTX_NUM
                    && rs < RTW89_RS_LMT_NUM
                    && bf < RTW89_BF_NUM
                    && r < RTW89_REGD_NUM
                    && ch < CH;
                let row = lmt_row(bw, nt, rs, bf);
                if ok && r == rg {
                    self.p.lmt[row][ch] = e[6] as i8;
                }
                if ok && r == RTW89_WW {
                    self.ww[row][ch] = e[6] as i8;
                }
            }
            LMT_RU => {
                let [u, nt, r, ch] = [e[0], e[1], e[2], e[3]].map(usize::from);
                let ok = u < RTW89_RU_NUM && nt < RTW89_NTX_NUM && r < RTW89_REGD_NUM && ch < CH;
                let row = u * RTW89_NTX_NUM + nt;
                if ok && u < RU_AX && r == rg {
                    self.p.lmt_ru[row][ch] = e[4] as i8;
                }
                if ok && u < RU_AX && r == RTW89_WW {
                    self.ww_ru[row][ch] = e[4] as i8;
                }
            }
            _ => {
                // [band][rs][regd][reg6]; 2 GHz uses the default power class
                let (band, rs, r, v, pwr6) = (e[0], e[1], e[2], e[3], e[4]);
                let ok = usize::from(band) < RTW89_BAND_NUM
                    && usize::from(rs) < RTW89_RS_TX_SHAPE_NUM
                    && usize::from(r) < RTW89_REGD_NUM
                    && pwr6 < REG6_ALL;
                if ok && band == 0 && pwr6 == 0 && usize::from(r) == rg {
                    self.p.shape[usize::from(rs)] = v;
                }
            }
        }
    }

    /// Rows of 2G of driver table `k` and the two regulation rows each:
    /// (bytes of the regulation's value, bytes of the WW value, row length).
    /// `[bw][ntx][rs][bf][regd][ch]`, `[ru][ntx][regd][ch]`,
    /// `[band][rs][regd]` (no WW fallback for the shape).
    fn rows(&mut self, k: usize) -> (&mut [i8], &mut [i8], usize) {
        match k {
            LMT => (
                self.p.lmt.as_flattened_mut(),
                self.ww.as_flattened_mut(),
                CH,
            ),
            LMT_RU => (
                self.p.lmt_ru.as_flattened_mut(),
                self.ww_ru.as_flattened_mut(),
                CH,
            ),
            _ => (&mut self.shape, &mut [], 1),
        }
    }
}

/// Loads the TX power tables of RFE type `rfe` and regulation `regd`
/// (`enum rtw89_regulation_type`, e.g. [`REGD_ETSI`]): per table the
/// firmware element of the RFE type, else the driver table.
///
/// # Errors
/// [`TablesError`]: no element and no driver table, or a read failure.
pub async fn load<F: FirmwareFiles>(
    files: &mut F,
    aid: u16,
    rfe: u8,
    regd: u8,
) -> Result<TxPower, TablesError<F::Error>> {
    let mut l = Loading {
        p: TxPower::default(),
        regd: usize::from(regd),
        ww: [[0; CH]; LMT_ROWS],
        ww_ru: [[0; CH]; RU_ROWS],
        shape: [0; RTW89_RS_TX_SHAPE_NUM],
    };
    for (k, &(elm_id, name, size)) in SOURCES.iter().enumerate() {
        let elm = match Elements::open(files, aid).await? {
            Some(mut e) => e.txpwr(elm_id, rfe).await?,
            None => None,
        };
        if let Some(t) = elm {
            for_each_entry(files, &t, size, &mut |e| l.entry(k, e)).await?;
            continue;
        }
        let t = Tables::open(files).await?.find(name).await?;
        if k == BYRATE {
            // rtw89_phy_load_txpwr_byrate (band 2G; bw and OFDMA are 0)
            let mut c = t.cursor();
            while let Some(b) = c.next_byrate(files).await? {
                if b.band == 0 {
                    l.p.byr_entry(b.rs, b.nss, b.shf, b.len, b.data);
                }
            }
            continue;
        }
        let rg = l.regd;
        let (regd_rows, ww_rows, len) = l.rows(k);
        for (dst, r) in [(regd_rows, rg), (ww_rows, RTW89_WW)] {
            for (row, out) in dst.chunks_exact_mut(len).enumerate() {
                let at = u32::try_from((row * RTW89_REGD_NUM + r) * len)
                    .map_err(|_| TablesError::Format)?;
                let mut b = [0u8; CH];
                t.read(files, at, &mut b[..len]).await?;
                for (o, &x) in out.iter_mut().zip(&b) {
                    #[allow(clippy::cast_possible_wrap, reason = "s8 table")]
                    {
                        *o = x as i8;
                    }
                }
            }
        }
        if k == SHAPE {
            #[allow(clippy::cast_sign_loss, reason = "u8 table read as bytes")]
            {
                l.p.shape = l.shape.map(|v| v as u8);
            }
        }
    }
    resolve(&mut l.p.lmt, &l.ww);
    resolve(&mut l.p.lmt_ru, &l.ww_ru);
    Ok(l.p)
}

/// `lmt = lmt[regd] ?: lmt[WW]`.
fn resolve(regd: &mut [[i8; CH]], ww: &[[i8; CH]]) {
    for (r, w) in regd.as_flattened_mut().iter_mut().zip(ww.as_flattened()) {
        if *r == 0 {
            *r = *w;
        }
    }
}

/// `__rtw8852bx_set_txpwr` for a 2.4 GHz channel: by rate, offsets, TX
/// shape, limits, RU limits, reference (`rtw8852bx_set_txpwr_diff` with
/// no SAR and no antenna gain = `set_txpwr_ref(0)`).
///
/// # Errors
/// I/O.
pub async fn set_txpwr<I: RegIo>(io: &mut I, c: &Chan, p: &TxPower) -> Result<(), I::Error> {
    // by rate, offsets, DFIR of CCK and the OFDM window
    // (rtw8852bx_set_tx_shape), limits and RU limits of 1 and 2 TX
    const N: usize = 11 + 1 + 8 + 1 + 2 * (LMT_WORDS + RU_WORDS);
    let dfir = if c.primary == 14 {
        &DFIR_SHARP_14
    } else if p.shape[RTW89_RS_CCK] == 0 {
        &DFIR_FLAT
    } else {
        &DFIR_SHARP
    };
    let mut ops = [Op::Delay(0); N];
    let mut n = 0;
    let mut push = |op: Op| {
        ops[n] = op;
        n += 1;
    };
    let seq = |push: &mut dyn FnMut(Op), base: u32, w: &[u32], bb: bool| {
        for (i, &v) in (0u32..).zip(w) {
            push(if bb {
                Op::Bb(base + 4 * i, u32::MAX, v)
            } else {
                Op::W32(base + 4 * i, v)
            });
        }
    };
    seq(&mut push, R_AX_PWR_BY_RATE, &p.byrate_words(), false);
    push(Op::M32(R_AX_PWR_RATE_OFST_CTRL, 0xF_FFFF, p.offset_field()));
    seq(&mut push, R_TXFIR0, dfir, true);
    push(Op::Bb(
        R_DCFO_OPT,
        B_TXSHAPE_TRIANGULAR_CFG,
        u32::from(p.shape[RTW89_RS_OFDM]),
    ));
    for ntx in 0..RTW89_NTX_NUM {
        let a = R_AX_PWR_LMT + 40 * u32::try_from(ntx).unwrap_or(0);
        seq(
            &mut push,
            a,
            &words::<LMT_WORDS>(&p.limit_page(c, ntx)),
            false,
        );
    }
    for ntx in 0..RTW89_NTX_NUM {
        let a = R_AX_PWR_RU_LMT + 24 * u32::try_from(ntx).unwrap_or(0);
        seq(
            &mut push,
            a,
            &words::<RU_WORDS>(&p.limit_ru_page(c, ntx)),
            false,
        );
    }
    bb::run_io(io, &ops).await?;
    bb::set_txpwr_ctrl(io).await
}
