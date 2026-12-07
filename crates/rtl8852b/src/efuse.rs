//! eFuse of the 8852B (rtw89 `efuse.c`, `rtw8852b_common.c`): physical map
//! read byte by byte through `R_AX_EFUSE_CTRL` with the eFuse power cut on
//! (`rtw89_dump_physical_efuse_map_ddv`), packed into the logical map
//! (`rtw89_dump_logical_efuse_map`), then the fields the driver uses:
//! MAC address (USB layout), RFE type, crystal cap, country, thermal and RX
//! gain / TSSI calibration bytes; from the "phycap" area the power
//! calibration flag and trims; from two physical bytes the secure boot
//! selection (`rtw89_efuse_read_fw_secure_ax`).
//!
//! Sizes and offsets from `rtw8852b.c` / `struct rtw8852bx_efuse`, printed by
//! a C probe. The DAV map (crystal SI, 96 bytes) is not read: its logical
//! part lies past everything `__rtw8852bx_read_efuse` looks at.

use crate::hci::{RegIo, Timeout, shift_of};
use crate::power::{PowerCfg, PowerError, read_xtal_si, write_xtal_si};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `physical_efuse_size`.
pub const PHY_SIZE: usize = 1216;
/// `logical_efuse_size`.
pub const LOG_SIZE: usize = 2048;
/// `sec_ctrl_efuse_size`.
const SEC_CTRL_SIZE: usize = 4;
/// `phycap_addr` / `phycap_size`.
pub const PHYCAP_ADDR: u32 = 0x580;
pub const PHYCAP_SIZE: usize = 128;
/// `EFUSE_EXTERNALPN_ADDR_AX`: the two secure-boot bytes (in the phycap area).
pub const SECURE_ADDR: u32 = 0x5EC;
/// `PWR_K_CHK_OFFSET` / `PWR_K_CHK_VALUE`.
const PWR_K_CHK: u32 = 0x5E9;
const PWR_K_VALID: u8 = 0xAA;
/// Retries of a whole dump (`rtw89_dump_physical_efuse_map`).
const DUMP_RETRIES: usize = 5;
/// `CHIP_CAV`.
const CHIP_CAV: u8 = 0;

/// Logical offsets (`struct rtw8852bx_efuse`, probe output).
pub mod log {
    /// Calibration window kept in [`super::Efuse`]: `path_a_tssi` up to
    /// `rx_gain_5g_high`.
    pub const CAL_START: usize = 0x210;
    pub const CAL_END: usize = 0x2DD;
    pub const PATH_A_TSSI: usize = 0x210;
    pub const PATH_B_TSSI: usize = 0x23A;
    /// `struct rtw8852bx_tssi_offset`: cck 6 at 0, bw40 5 at 6, 5 GHz 14 at 18.
    pub const TSSI_LEN: usize = 0x20;
    pub const XTAL_K: usize = 0x2B9;
    pub const RFE_TYPE: usize = 0x2CA;
    pub const COUNTRY_CODE: usize = 0x2CB;
    pub const PATH_A_THERM: usize = 0x2D0;
    pub const PATH_B_THERM: usize = 0x2D1;
    pub const RX_GAIN_2G_OFDM: usize = 0x2D4;
    pub const RX_GAIN_2G_CCK: usize = 0x2D6;
    pub const RX_GAIN_5G_LOW: usize = 0x2D8;
    pub const RX_GAIN_5G_MID: usize = 0x2DA;
    pub const RX_GAIN_5G_HIGH: usize = 0x2DC;
    /// `u.mac_addr` (USB).
    pub const USB_MAC: usize = 0x488;
}

/// eFuse failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EfuseError<E> {
    Io(E),
    /// `B_AX_EF_RDY` / `XTAL_SI_RDY` did not come (`-EBUSY`).
    Busy,
    /// Physical map runs past its end or the logical map (`-EINVAL`).
    Layout,
}

impl<E> From<E> for EfuseError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

impl<E> From<PowerError<E>> for EfuseError<E> {
    fn from(e: PowerError<E>) -> Self {
        match e {
            PowerError::Io(e) => Self::Io(e),
            PowerError::Timeout(_) | PowerError::AlreadyOn => Self::Busy,
        }
    }
}

async fn write16_set<I: RegIo>(io: &mut I, addr: u32, bits: u16) -> Result<(), I::Error> {
    let v = io.read16(addr).await?;
    io.write16(addr, v | bits).await
}

async fn write16_clr<I: RegIo>(io: &mut I, addr: u32, bits: u16) -> Result<(), I::Error> {
    let v = io.read16(addr).await?;
    io.write16(addr, v & !bits).await
}

#[allow(clippy::cast_possible_truncation, reason = "16-bit register bits")]
const fn b16(bits: u32) -> u16 {
    bits as u16
}

#[allow(clippy::cast_possible_truncation, reason = "8-bit register bits")]
const fn b8(bits: u32) -> u8 {
    bits as u8
}

/// `rtw89_enable_efuse_pwr_cut_ddv` / `rtw89_disable_efuse_pwr_cut_ddv`.
async fn pwr_cut<I: RegIo>(io: &mut I, cv: u8, on: bool) -> Result<(), I::Error> {
    if on {
        io.write8_set(R_AX_PMC_DBG_CTRL2, b8(B_AX_SYSON_DIS_PMCR_AX_WRMSK))
            .await?;
        write16_set(io, R_AX_SYS_ISO_CTRL, b16(B_AX_PWC_EV2EF_B14)).await?;
        io.delay_us(1000).await;
        write16_set(io, R_AX_SYS_ISO_CTRL, b16(B_AX_PWC_EV2EF_B15)).await?;
        write16_clr(io, R_AX_SYS_ISO_CTRL, b16(B_AX_ISO_EB2CORE)).await?;
        if cv == CHIP_CAV {
            io.write32_set(R_AX_EFUSE_CTRL_1_V1, B_AX_EF_BURST).await?;
        }
    } else {
        if cv == CHIP_CAV {
            io.write32_clr(R_AX_EFUSE_CTRL_1_V1, B_AX_EF_BURST).await?;
        }
        write16_set(io, R_AX_SYS_ISO_CTRL, b16(B_AX_ISO_EB2CORE)).await?;
        write16_clr(io, R_AX_SYS_ISO_CTRL, b16(B_AX_PWC_EV2EF_B15)).await?;
        io.delay_us(1000).await;
        write16_clr(io, R_AX_SYS_ISO_CTRL, b16(B_AX_PWC_EV2EF_B14)).await?;
        io.write8_clr(R_AX_PMC_DBG_CTRL2, b8(B_AX_SYSON_DIS_PMCR_AX_WRMSK))
            .await?;
    }
    Ok(())
}

/// One pass of `rtw89_dump_physical_efuse_map_ddv`. As rtw89, a timeout
/// leaves the power cut on (the retry switches it on again).
async fn dump_once<I: RegIo>(
    io: &mut I,
    cv: u8,
    start: u32,
    out: &mut [u8],
) -> Result<(), EfuseError<I::Error>> {
    pwr_cut(io, cv, true).await?;
    for (addr, b) in (start..).zip(out.iter_mut()) {
        let ctl = (addr << shift_of(B_AX_EF_ADDR_MASK)) & B_AX_EF_ADDR_MASK;
        io.write32(R_AX_EFUSE_CTRL, ctl & !B_AX_EF_RDY).await?;
        let v = io
            .poll32(R_AX_EFUSE_CTRL, 1, 1_000_000, |v| v & B_AX_EF_RDY != 0)
            .await?
            .map_err(|Timeout| EfuseError::Busy)?;
        *b = b8(v & 0xFF);
    }
    pwr_cut(io, cv, false).await?;
    Ok(())
}

/// `rtw89_dump_physical_efuse_map(dav = false)`: `out.len()` bytes from the
/// physical address `start`, five attempts.
///
/// # Errors
/// [`EfuseError`].
pub async fn dump_physical<I: RegIo>(
    io: &mut I,
    cv: u8,
    start: u32,
    out: &mut [u8],
) -> Result<(), EfuseError<I::Error>> {
    let mut last = EfuseError::Busy;
    for _ in 0..DUMP_RETRIES {
        match dump_once(io, cv, start, out).await {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// `rtw89_dump_physical_efuse_map_dav` (crystal SI), for completeness of
/// the port; not used by the 8852B parser.
///
/// # Errors
/// [`EfuseError`].
pub async fn dump_dav<I: RegIo>(
    io: &mut I,
    start: u32,
    out: &mut [u8],
) -> Result<(), EfuseError<I::Error>> {
    for (addr, b) in (start..).zip(out.iter_mut()) {
        write_xtal_si(io, b8(XTAL_SI_CTRL), 0x40, 0xFF).await?;
        write_xtal_si(
            io,
            b8(XTAL_SI_LOW_ADDR),
            b8(addr & 0xFF),
            b8(XTAL_SI_LOW_ADDR_MASK),
        )
        .await?;
        write_xtal_si(
            io,
            b8(XTAL_SI_CTRL),
            b8(addr >> 8),
            b8(XTAL_SI_HIGH_ADDR_MASK),
        )
        .await?;
        write_xtal_si(io, b8(XTAL_SI_CTRL), 0, b8(XTAL_SI_MODE_SEL_MASK)).await?;
        let mut waited = 0;
        while read_xtal_si(io, b8(XTAL_SI_CTRL)).await? & b8(XTAL_SI_RDY) == 0 {
            if waited >= 10_000 {
                return Err(EfuseError::Busy);
            }
            io.delay_us(1).await;
            waited += 1;
        }
        *b = read_xtal_si(io, b8(XTAL_SI_READ_VAL)).await?;
    }
    Ok(())
}

/// `rtw89_dump_logical_efuse_map`: every present word of the physical map
/// as `(logical index, [lo, hi])`, in map order (a later word overrides an
/// earlier one, as the kernel's copy does).
///
/// # Errors
/// [`EfuseError::Layout`].
pub fn logical_words(
    phy: &[u8],
    mut word: impl FnMut(usize, [u8; 2]),
) -> Result<(), EfuseError<core::convert::Infallible>> {
    let size = phy.len().min(PHY_SIZE);
    let mut i = SEC_CTRL_SIZE;
    while i + 1 < size && i < size - SEC_CTRL_SIZE {
        let (hdr1, hdr2) = (phy[i], phy[i + 1]);
        if hdr1 == 0xFF || hdr2 == 0xFF {
            break;
        }
        let blk = usize::from(((hdr2 & 0xF0) >> 4) | ((hdr1 & 0x0F) << 4));
        let word_en = hdr2 & 0xF;
        i += 2;
        for w in 0..4 {
            if word_en & (1 << w) != 0 {
                continue;
            }
            let log_idx = (blk << 3) + (w << 1);
            if i + 1 > size - SEC_CTRL_SIZE - 1 || log_idx + 1 > LOG_SIZE {
                return Err(EfuseError::Layout);
            }
            word(log_idx, [phy[i], phy[i + 1]]);
            i += 2;
        }
    }
    Ok(())
}

/// Secure boot selection (`rtw89_efuse_read_fw_secure_ax`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Secure {
    pub secure_boot: bool,
    /// `can_mss_v0` with `mss_idx`.
    pub mss_v0: Option<u8>,
    /// `can_mss_v1` with (`mss_dev_type` index, `mss_cust_idx`,
    /// `mss_key_num`).
    pub mss_v1: Option<(u8, u8, u8)>,
}

/// `otp_key_info_*`: (externalPN, customer, serialNum) per index.
const OTP_KEY_INFO: [(u8, u8, u8); 2] = [(0, 0, 0), (0, 1, 1)];
/// `RTW89_FW_MSS_DEV_TYPE_FWSEC_DEF`.
const MSS_DEV_TYPE_DEF_IDX: u8 = 0xF;

impl Secure {
    /// The bytes at [`SECURE_ADDR`].
    #[must_use]
    pub fn from_bytes(b1: u8, b2: u8) -> Self {
        let mut s = Self::default();
        if b1 == 0xFF && b2 == 0xFF {
            return s;
        }
        // rtw89_efuse_recognize_mss_index_v0
        let key = (0xFF - b1, 0xF - (b2 & 0x0F), 0x7 - ((b2 & 0x70) >> 4));
        s.mss_v0 = OTP_KEY_INFO
            .iter()
            .position(|k| *k == key)
            .and_then(|i| u8::try_from(i).ok());
        // rtw89_efuse_recognize_mss_info_v1
        let (dev_type, cust, keys) = if b1 == 0xFF && b2 == 0x6E {
            (0xA, 0, 0)
        } else {
            let cust_bits = ((b1 & 0xF0) >> 4) | (((b2 & 0x40) >> 6) << 4);
            (b1 & 0x0F, 0x1F - cust_bits, 0xF - (b2 & 0x0F))
        };
        let idx = match dev_type {
            0xC => Some(0),
            0xA => Some(1),
            0x9 => Some(2),
            0x6 => Some(3),
            0xF => Some(MSS_DEV_TYPE_DEF_IDX),
            _ => None,
        };
        s.mss_v1 = idx.map(|i| (i, cust, keys));
        s.secure_boot = s.mss_v0.is_some() || s.mss_v1.is_some();
        s
    }
}

/// What the driver keeps of the eFuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Efuse {
    /// Autoload done (`R_AX_SYS_WL_EFUSE_CTRL` / `B_AX_AUTOLOAD_SUS`).
    pub valid: bool,
    pub mac: [u8; 6],
    pub rfe_type: u8,
    pub xtal_cap: u8,
    pub country: [u8; 2],
    /// Phycap 0x5E9 == 0xAA.
    pub power_k_valid: bool,
    pub secure: Secure,
    /// Logical bytes [`log::CAL_START`]..[`log::CAL_END`] (0xFF unset).
    pub cal: [u8; log::CAL_END - log::CAL_START],
    /// Physical bytes from [`PHYCAP_ADDR`].
    pub phycap: [u8; PHYCAP_SIZE],
}

impl Efuse {
    /// Parse the physical map and the phycap area.
    ///
    /// # Errors
    /// [`EfuseError::Layout`].
    pub fn parse(
        valid: bool,
        phy: &[u8],
        phycap: &[u8; PHYCAP_SIZE],
    ) -> Result<Self, EfuseError<core::convert::Infallible>> {
        let mut cal = [0xFF; log::CAL_END - log::CAL_START];
        let mut mac = [0xFF; 6];
        logical_words(phy, |idx, w| {
            for (k, b) in (idx..).zip(w) {
                if let Some(c) = k.checked_sub(log::CAL_START).and_then(|o| cal.get_mut(o)) {
                    *c = b;
                }
                if let Some(m) = k.checked_sub(log::USB_MAC).and_then(|o| mac.get_mut(o)) {
                    *m = b;
                }
            }
        })?;
        let at = |o: usize| cal[o - log::CAL_START];
        let cap = |a: u32| phycap[(a - PHYCAP_ADDR) as usize];
        Ok(Self {
            valid,
            mac,
            rfe_type: at(log::RFE_TYPE),
            xtal_cap: at(log::XTAL_K),
            country: [at(log::COUNTRY_CODE), at(log::COUNTRY_CODE + 1)],
            power_k_valid: cap(PWR_K_CHK) == PWR_K_VALID,
            secure: Secure::from_bytes(cap(SECURE_ADDR), cap(SECURE_ADDR + 1)),
            cal,
            phycap: *phycap,
        })
    }

    /// Logical calibration byte at `offset` (one of [`log`]).
    #[must_use]
    pub fn cal_byte(&self, offset: usize) -> u8 {
        offset
            .checked_sub(log::CAL_START)
            .and_then(|o| self.cal.get(o))
            .copied()
            .unwrap_or(0xFF)
    }

    /// Phycap byte at the physical `addr`.
    #[must_use]
    pub fn phycap_byte(&self, addr: u32) -> u8 {
        addr.checked_sub(PHYCAP_ADDR)
            .and_then(|o| self.phycap.get(o as usize))
            .copied()
            .unwrap_or(0xFF)
    }

    /// Power-on settings from this eFuse.
    #[must_use]
    pub fn power_cfg(&self, cv: u8) -> PowerCfg {
        PowerCfg {
            efuse_valid: self.valid,
            power_k_valid: self.power_k_valid,
            rfe_type: self.rfe_type,
            cv,
        }
    }
}

/// Read phycap (with the secure bytes): done right after power on, as rtw89
/// reads the secure selection there, before the firmware download.
///
/// # Errors
/// [`EfuseError`].
pub async fn read_phycap<I: RegIo>(
    io: &mut I,
    cv: u8,
) -> Result<[u8; PHYCAP_SIZE], EfuseError<I::Error>> {
    let mut cap = [0xFF; PHYCAP_SIZE];
    dump_physical(io, cv, PHYCAP_ADDR, &mut cap).await?;
    Ok(cap)
}

/// `rtw89_parse_efuse_map_ax` + `rtw89_parse_phycap_map_ax` for the 8852B:
/// autoload flag, physical map into `phy` (scratch), logical fields.
///
/// # Errors
/// [`EfuseError`].
pub async fn read<I: RegIo>(
    io: &mut I,
    cv: u8,
    phycap: &[u8; PHYCAP_SIZE],
    phy: &mut [u8; PHY_SIZE],
) -> Result<Efuse, EfuseError<I::Error>> {
    let valid = io.read16(R_AX_SYS_WL_EFUSE_CTRL).await? & b16(B_AX_AUTOLOAD_SUS) != 0;
    dump_physical(io, cv, 0, phy).await?;
    Efuse::parse(valid, phy, phycap).map_err(|_| EfuseError::Layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Physical map: sec ctrl, then blocks.
    fn phy(blocks: &[(usize, u8, &[u8])]) -> [u8; PHY_SIZE] {
        let mut m = [0xFF; PHY_SIZE];
        let mut i = SEC_CTRL_SIZE;
        for (blk, word_en, data) in blocks {
            #[allow(clippy::cast_possible_truncation)]
            let (b, w) = (*blk as u8, *word_en);
            m[i] = 0x30 | (b >> 4);
            m[i + 1] = ((b & 0x0F) << 4) | w;
            i += 2;
            m[i..i + data.len()].copy_from_slice(data);
            i += data.len();
        }
        m
    }

    #[test]
    fn logical_map_fields_and_mac() {
        // Block 0x91 = logical 0x488: words 0..2 (MAC), word 3 absent.
        // Block 0x59 = logical 0x2C8: words 1 (0x2CA rfe, 0x2CB country).
        // Block 0x57 = logical 0x2B8: word 0 (0x2B9 xtal).
        let m = phy(&[
            (0x91, 0x8, &[0x00, 0xE0, 0x4C, 0x88, 0x52, 0x01]),
            (0x59, 0xD, &[5, b'P']),
            (0x57, 0xE, &[0x00, 0x3F]),
        ]);
        let mut cap = [0xFF; PHYCAP_SIZE];
        cap[(PWR_K_CHK - PHYCAP_ADDR) as usize] = PWR_K_VALID;
        let e = Efuse::parse(true, &m, &cap).unwrap();
        assert_eq!(e.mac, [0x00, 0xE0, 0x4C, 0x88, 0x52, 0x01]);
        assert_eq!((e.rfe_type, e.country[0], e.xtal_cap), (5, b'P', 0x3F));
        assert!(e.power_k_valid && !e.secure.secure_boot);
        assert_eq!(e.cal_byte(log::PATH_A_THERM), 0xFF);
        assert_eq!(e.power_cfg(1).rfe_type, 5);
    }

    #[test]
    fn map_running_past_its_end_is_refused() {
        let mut m = [0u8; PHY_SIZE];
        m[..SEC_CTRL_SIZE].fill(0xFF);
        // All-zero headers: block 0, all four words present, forever.
        assert_eq!(logical_words(&m, |_, _| {}), Err(EfuseError::Layout));
    }

    #[test]
    fn secure_boot_bytes() {
        assert_eq!(Secure::from_bytes(0xFF, 0xFF), Secure::default());
        // 8852B special case: NONLIN_INBOX_NON_COB.
        let s = Secure::from_bytes(0xFF, 0x6E);
        assert!(s.secure_boot);
        assert_eq!(s.mss_v1, Some((1, 0, 0)));
        // v0 index 1: externalPN 0, customer 1 (b2 low 0xE), serial 1
        // (b2 bits 6:4 = 6); v1 dev type 0xF.
        let s = Secure::from_bytes(0xFF, 0x6E | 0x80);
        assert_eq!(s.mss_v0, Some(1));
        // Unknown device type, no v0 key: not secure.
        let s = Secure::from_bytes(0x01, 0x00);
        assert!(!s.secure_boot);
    }
}
