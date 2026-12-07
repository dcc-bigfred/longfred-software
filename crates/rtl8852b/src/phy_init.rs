//! BB / RF / NCTL tables applied to the chip (rtw89 `phy.c`
//! `rtw89_phy_init_reg`, `rtw89_phy_config_bb_reg`,
//! `rtw89_phy_config_rf_reg_v1`, `rtw89_phy_init_rf_reg`,
//! `rtw89_phy_init_rf_nctl`).
//!
//! A table starts with headlines (`0xF…`: RFE type / chip cut of each
//! variant); one is chosen, then `IF` / `ELIF` / `ELSE` / `END` / `CHECK`
//! entries select the lines of that variant. BB lines are writes at
//! `0x10000 + addr` or delays; RF lines go through the serial interface
//! (SWSI) or, with address bit 16, directly to `0xE000` / `0xF000` + 4 ×
//! addr; RF lines at 0x100 and above are also sent to the firmware in pages
//! of 500 (`H2C_CL_OUTSRC_RF_REG_A/B`) after the whole table — here by a
//! second pass over the table instead of a 6 KB buffer.
//!
//! The tables come from [`crate::elements`] when the firmware file carries
//! them, else from [`crate::tables`] (see [`source`]).

use longfred_80211::files::FirmwareFiles;

use crate::dmac::enc;
use crate::elements::{Elements, id};
use crate::fwdl::H2cOut;
use crate::h2c::{CAT_OUTSRC, H2c, H2cError};
use crate::hci::{RegIo, Timeout, shift_of};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::tables::{Table, Tables, TablesError};

/// `phy_def.cr_base` (AX).
pub const CR_BASE: u32 = 0x10000;
/// `RFREG_MASK`.
pub const RFREG_MASK: u32 = 0xF_FFFF;
/// `rtw8852b_chip_info.rf_base_addr`.
const RF_BASE: [u32; 2] = [0xE000, 0xF000];
/// `RTW89_RF_ADDR_ADSEL_MASK`.
const RF_ADSEL: u32 = 1 << 16;
/// `BYPASS_CR_DATA`.
const BYPASS_CR_DATA: u32 = 0xBABE_CAFE;
/// `RTW89_H2C_RF_PAGE_SIZE` / `RTW89_H2C_RF_PAGE_NUM`.
const RF_PAGE_SIZE: usize = 500;
const RF_PAGE_NUM: usize = 3;
/// `H2C_CL_OUTSRC_RF_REG_A` (+1 for path B).
const CL_OUTSRC_RF_REG_A: u32 = 0x8;
/// `PHY_COND_*`, `PHY_HEADLINE_VALID`.
const COND_IF: u32 = 0x8;
const COND_ELIF: u32 = 0x9;
const COND_ELSE: u32 = 0xA;
const COND_END: u32 = 0xB;
const COND_CHECK: u32 = 0x4;
const HEADLINE: u32 = 0xF;
const DONT_CARE: u32 = 0xFF;
/// Headlines read at most (the 8852B tables have 12).
const MAX_HEADLINES: usize = 64;

/// PHY set-up failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhyError<E, T, O> {
    Io(E),
    Tables(TablesError<T>),
    H2c(H2cError<O>),
    /// No headline for this RFE type / cut (`invalid PHY package`).
    Package {
        rfe: u8,
        cv: u8,
    },
    /// `ELSE` without a matched branch (`failed to load CR`).
    Branch,
    /// SWSI busy / NCTL not ready.
    Timeout(&'static str),
    /// More RF lines for the firmware than 3 pages.
    RfPages,
}

impl<E, T, O> From<TablesError<T>> for PhyError<E, T, O> {
    fn from(e: TablesError<T>) -> Self {
        Self::Tables(e)
    }
}

type R<T, I, F, O> =
    Result<T, PhyError<<I as RegIo>::Error, <F as FirmwareFiles>::Error, <O as H2cOut>::Error>>;

/// `rtw89_phy_write32`.
///
/// # Errors
/// I/O.
pub async fn write32<I: RegIo>(io: &mut I, addr: u32, v: u32) -> Result<(), I::Error> {
    io.write32(addr + CR_BASE, v).await
}

/// `rtw89_phy_write32_mask`.
///
/// # Errors
/// I/O.
pub async fn write32_mask<I: RegIo>(
    io: &mut I,
    addr: u32,
    mask: u32,
    v: u32,
) -> Result<(), I::Error> {
    if mask == u32::MAX {
        return write32(io, addr, v).await;
    }
    io.write32_mask(addr + CR_BASE, mask, v).await
}

/// `rtw89_phy_read32_mask`.
///
/// # Errors
/// I/O.
pub async fn read32_mask<I: RegIo>(io: &mut I, addr: u32, mask: u32) -> Result<u32, I::Error> {
    io.read32_mask(addr + CR_BASE, mask).await
}

/// `rtw89_phy_write32_set`.
///
/// # Errors
/// I/O.
pub async fn write32_set<I: RegIo>(io: &mut I, addr: u32, bits: u32) -> Result<(), I::Error> {
    io.write32_set(addr + CR_BASE, bits).await
}

/// `rtw89_phy_check_swsi_busy` until free (30 µs).
async fn swsi_wait<I: RegIo>(io: &mut I) -> Result<bool, I::Error> {
    for _ in 0..=30 {
        let v = io.read32(R_SWSI_V1 + CR_BASE).await?;
        if v & (B_SWSI_W_BUSY_V1 | B_SWSI_R_BUSY_V1) == 0 {
            return Ok(true);
        }
        io.delay_us(1).await;
    }
    Ok(false)
}

/// RF access failed (`write rf busy swsi`, `read swsi busy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RfBusy;

/// `rtw89_phy_write_rf_v1`: direct for addresses with bit 16, else SWSI.
///
/// # Errors
/// I/O; `Ok(Err(RfBusy))` when SWSI stays busy.
pub async fn write_rf<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
    data: u32,
) -> Result<Result<(), RfBusy>, I::Error> {
    let mask = mask & RFREG_MASK;
    if addr & RF_ADSEL != 0 {
        // rtw89_phy_write_rf
        let direct = RF_BASE[usize::from(path & 1)] + ((addr & 0xFF) << 2);
        write32_mask(io, direct, mask, data).await?;
        io.delay_us(1).await;
        return Ok(Ok(()));
    }
    // rtw89_phy_write_rf_a
    if !swsi_wait(io).await? {
        return Ok(Err(RfBusy));
    }
    let mut data = data & RFREG_MASK;
    let masked = mask != RFREG_MASK;
    if masked {
        write32_mask(io, R_SWSI_BIT_MASK_V1, RFREG_MASK, mask).await?;
        data = (data << shift_of(mask)) & RFREG_MASK;
    }
    let v = enc(u32::from(masked), B_SWSI_DATA_BIT_MASK_EN_V1)
        | enc(u32::from(path), B_SWSI_DATA_PATH_V1)
        | enc(addr, B_SWSI_DATA_ADDR_V1)
        | enc(data, B_SWSI_DATA_VAL_V1);
    write32(io, R_SWSI_DATA_V1, v).await?;
    Ok(Ok(()))
}

/// `rtw89_phy_read_rf_v1`.
///
/// # Errors
/// I/O; `Ok(Err(RfBusy))` (rtw89: `INV_RF_DATA`).
pub async fn read_rf<I: RegIo>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
) -> Result<Result<u32, RfBusy>, I::Error> {
    let mask = mask & RFREG_MASK;
    if addr & RF_ADSEL != 0 {
        let direct = RF_BASE[usize::from(path & 1)] + ((addr & 0xFF) << 2);
        return Ok(Ok(read32_mask(io, direct, mask).await?));
    }
    if !swsi_wait(io).await? {
        return Ok(Err(RfBusy));
    }
    let v = enc(u32::from(path), B_SWSI_READ_ADDR_PATH_V1) | enc(addr, B_SWSI_READ_ADDR_ADDR_V1);
    write32_mask(io, R_SWSI_READ_ADDR_V1, B_SWSI_READ_ADDR_V1, v).await?;
    io.delay_us(2).await;
    let done = io
        .poll32(R_SWSI_V1 + CR_BASE, 1, 30, |v| {
            v & B_SWSI_R_DATA_DONE_V1 != 0
        })
        .await?;
    if done == Err(Timeout) {
        return Ok(Err(RfBusy));
    }
    Ok(Ok(read32_mask(io, R_SWSI_V1, mask).await?))
}

/// What the lines of a table are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Config {
    /// `rtw89_phy_config_bb_reg` (BB, NCTL).
    Bb,
    /// `rtw89_phy_config_rf_reg_v1` for a path.
    Rf(u8),
}

const fn target(addr: u32) -> u32 {
    addr & 0x0FFF_FFFF
}

/// `get_phy_compare`.
const fn compare(rfe: u32, cv: u32) -> u32 {
    (rfe & 0xFF) << 16 | (cv & 0xFF)
}

/// `rtw89_phy_sel_headline` over the headlines read.
fn sel_headline(heads: &[u32], rfe: u8, cv: u8) -> Option<usize> {
    let (rfe, cv) = (u32::from(rfe), u32::from(cv));
    for want in [compare(rfe, cv), compare(rfe, DONT_CARE)] {
        if let Some(i) = heads.iter().position(|h| target(*h) == want) {
            return Some(i);
        }
    }
    for want_rfe in [rfe, DONT_CARE] {
        let mut best: Option<(usize, u32)> = None;
        for (i, h) in heads.iter().enumerate() {
            let (r, c) = ((h >> 16) & 0xFF, h & 0xFF);
            if r == want_rfe && best.is_none_or(|(_, m)| c >= m) {
                best = Some((i, c));
            }
        }
        if let Some((i, _)) = best {
            return Some(i);
        }
    }
    None
}

/// Line filter of `rtw89_phy_init_reg`.
struct Branches {
    cfg_target: u32,
    target: u32,
    matched: bool,
    found: bool,
}

impl Branches {
    /// `Ok(true)` when the line is to be configured.
    fn line(&mut self, addr: u32) -> Result<bool, ()> {
        match addr >> 28 {
            COND_IF | COND_ELIF => self.target = target(addr),
            COND_ELSE => {
                self.matched = false;
                if !self.found {
                    return Err(());
                }
            }
            COND_END => {
                self.matched = true;
                self.found = false;
            }
            COND_CHECK => {
                if self.found {
                    self.matched = false;
                } else if self.target == self.cfg_target {
                    self.matched = true;
                    self.found = true;
                } else {
                    self.matched = false;
                }
            }
            _ => return Ok(self.matched),
        }
        Ok(false)
    }
}

/// Read the headlines and position a cursor on the first line.
async fn open_table<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    files: &mut F,
    table: Table,
    rfe: u8,
    cv: u8,
) -> R<(crate::tables::Cursor, Branches, Option<(u32, u32)>), I, F, O> {
    let mut c = table.cursor();
    let mut heads = heapless::Vec::<u32, MAX_HEADLINES>::new();
    let mut first = None;
    while let Some((a, d)) = c.next_reg2(files).await? {
        if a >> 28 != HEADLINE {
            first = Some((a, d));
            break;
        }
        heads.push(a).map_err(|_| PhyError::Package { rfe, cv })?;
    }
    let cfg_target = if heads.is_empty() {
        0
    } else {
        target(heads[sel_headline(&heads, rfe, cv).ok_or(PhyError::Package { rfe, cv })?])
    };
    let br = Branches {
        cfg_target,
        target: 0,
        matched: true,
        found: false,
    };
    Ok((c, br, first))
}

/// `rtw89_phy_init_reg` with the writes of `cfg`.
///
/// # Errors
/// [`PhyError`].
pub async fn init_reg<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    io: &mut I,
    files: &mut F,
    table: Table,
    rfe: u8,
    cv: u8,
    cfg: Config,
) -> R<(), I, F, O> {
    let (mut c, mut br, mut next) = open_table::<I, F, O>(files, table, rfe, cv).await?;
    while let Some((addr, data)) = next {
        if br.line(addr).map_err(|()| PhyError::Branch)? {
            configure::<I, F, O>(io, cfg, addr, data).await?;
        }
        next = c.next_reg2(files).await?;
    }
    Ok(())
}

async fn configure<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    io: &mut I,
    cfg: Config,
    addr: u32,
    data: u32,
) -> R<(), I, F, O> {
    match cfg {
        Config::Bb => {
            let us = match addr {
                0xFE => 50_000,
                0xFD => 5000,
                0xFC => 1000,
                0xFB => 50,
                0xFA => 5,
                0xF9 => 1,
                _ => 0,
            };
            if us > 0 {
                io.delay_us(us).await;
            } else if data != BYPASS_CR_DATA {
                write32(io, addr, data).await.map_err(PhyError::Io)?;
            }
        }
        Config::Rf(path) => {
            if addr == 0xFE {
                io.delay_us(50_000).await;
            } else {
                write_rf(io, path, addr, RFREG_MASK, data)
                    .await
                    .map_err(PhyError::Io)?
                    .map_err(|RfBusy| PhyError::Timeout("SWSI"))?;
            }
        }
    }
    Ok(())
}

/// The lines of `table` that `rtw89_phy_init_reg` configures, to `f`
/// (tables parsed into RAM, like the BB gain table).
///
/// # Errors
/// [`PhyError`].
pub async fn for_each_line<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    files: &mut F,
    table: Table,
    rfe: u8,
    cv: u8,
    mut f: impl FnMut(u32, u32),
) -> R<(), I, F, O> {
    let (mut c, mut br, mut next) = open_table::<I, F, O>(files, table, rfe, cv).await?;
    while let Some((addr, data)) = next {
        if br.line(addr).map_err(|()| PhyError::Branch)? {
            f(addr, data);
        }
        next = c.next_reg2(files).await?;
    }
    Ok(())
}

/// `rtw89_phy_cofig_rf_reg_store` + `rtw89_phy_config_rf_reg_fw`: the RF
/// lines at 0x100 and above as `(addr << 20) | data`, in pages of 500.
///
/// # Errors
/// [`PhyError`].
pub async fn send_rf_pages<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    files: &mut F,
    out: &mut O,
    h2c: &mut H2c,
    table: Table,
    rfe: u8,
    cv: u8,
    path: u8,
) -> R<usize, I, F, O> {
    let (mut c, mut br, mut next) = open_table::<I, F, O>(files, table, rfe, cv).await?;
    let mut page = [0u8; RF_PAGE_SIZE * 4];
    let (mut n, mut pg, mut total) = (0usize, 0u8, 0usize);
    let class = CL_OUTSRC_RF_REG_A + u32::from(path);
    while let Some((addr, data)) = next {
        if br.line(addr).map_err(|()| PhyError::Branch)? && addr != 0xFE && addr >= 0x100 {
            if usize::from(pg) >= RF_PAGE_NUM {
                return Err(PhyError::RfPages);
            }
            let v = (addr << 20) | data;
            page[4 * n..4 * n + 4].copy_from_slice(&v.to_le_bytes());
            n += 1;
            total += 1;
            if n == RF_PAGE_SIZE {
                h2c.send(out, CAT_OUTSRC, class, u32::from(pg), false, false, &page)
                    .await
                    .map_err(PhyError::H2c)?;
                n = 0;
                pg += 1;
            }
        }
        next = c.next_reg2(files).await?;
    }
    if n > 0 {
        h2c.send(
            out,
            CAT_OUTSRC,
            class,
            u32::from(pg),
            false,
            false,
            &page[..4 * n],
        )
        .await
        .map_err(PhyError::H2c)?;
    }
    Ok(total)
}

/// `rtw89_phy_preinit_rf_nctl_ax` (8852B).
async fn preinit_nctl<I: RegIo>(io: &mut I) -> Result<Result<(), Timeout>, I::Error> {
    write32_set(io, R_IOQ_IQK_DPK, 0x3).await?;
    write32_set(io, R_GNT_BT_WGT_EN, 0x1).await?;
    write32_set(io, R_P0_PATH_RST, 0x800_0000).await?;
    write32_set(io, R_P1_PATH_RST, 0x800_0000).await?;
    write32_set(io, R_IOQ_IQK_DPK, 0x2).await?;
    write32(io, R_NCTL_CFG, 0x8).await?;
    // rtw89_phy_nctl_poll every 10 µs for 1 ms
    for _ in 0..=100 {
        write32(io, 0x8080, 0x4).await?;
        io.delay_us(1).await;
        if io.read32(0x8080 + CR_BASE).await? == 0x4 {
            return Ok(Ok(()));
        }
        io.delay_us(10).await;
    }
    Ok(Err(Timeout))
}

/// Where each table comes from.
#[derive(Clone, Copy, Debug)]
pub struct Sources {
    pub bb: Table,
    pub bb_gain: Table,
    pub rf: [Table; 2],
    pub nctl: Table,
}

/// Tables of the firmware elements, else of `rtw8852b_tables.bin`
/// (`elm_info->bb_tbl ? : chip->bb_table` & co.).
///
/// # Errors
/// [`TablesError`]: neither source has a table.
pub async fn source<F: FirmwareFiles>(
    files: &mut F,
    aid: u16,
) -> Result<Sources, TablesError<F::Error>> {
    let mut from_elm = [None; 5];
    if let Some(mut e) = Elements::open(files, aid).await? {
        let want = [
            (id::BB_REG, None),
            (id::BB_GAIN, None),
            (id::RADIO_A, Some(0)),
            (id::RADIO_B, Some(1)),
            (id::RF_NCTL, None),
        ];
        for (slot, (eid, path)) in from_elm.iter_mut().zip(want) {
            *slot = e.phy_table(eid, path).await?;
        }
    }
    let names = [
        "rtw89_8852b_phy_bb_regs",
        "rtw89_8852b_phy_bb_reg_gain",
        "rtw89_8852b_phy_radioa_regs",
        "rtw89_8852b_phy_radiob_regs",
        "rtw89_8852b_phy_nctl_regs",
    ];
    let mut t = [None; 5];
    if from_elm.iter().any(Option::is_none) {
        let mut lf = Tables::open(files).await?;
        for (i, name) in names.into_iter().enumerate() {
            if from_elm[i].is_none() {
                t[i] = Some(lf.find(name).await?);
            }
        }
    }
    let pick = |i: usize| from_elm[i].or(t[i]).ok_or(TablesError::NoTable(names[i]));
    Ok(Sources {
        bb: pick(0)?,
        bb_gain: pick(1)?,
        rf: [pick(2)?, pick(3)?],
        nctl: pick(4)?,
    })
}

/// `rtw89_phy_init_rf_reg` (both paths, then their firmware pages) and
/// `rtw89_phy_init_rf_nctl`. Returns the RF lines given to the firmware.
///
/// # Errors
/// [`PhyError`].
#[allow(clippy::too_many_arguments, reason = "chip facts and I/O")]
pub async fn init_rf<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    io: &mut I,
    files: &mut F,
    out: &mut O,
    h2c: &mut H2c,
    src: &Sources,
    rfe: u8,
    cv: u8,
) -> R<usize, I, F, O> {
    let mut sent = 0;
    for path in 0..2u8 {
        let t = src.rf[usize::from(path)];
        init_reg::<I, F, O>(io, files, t, rfe, cv, Config::Rf(path)).await?;
        sent += send_rf_pages::<I, F, O>(files, out, h2c, t, rfe, cv, path).await?;
    }
    Ok(sent)
}

/// `rtw89_phy_init_rf_nctl` (the 8852B has no post table).
///
/// # Errors
/// [`PhyError`].
pub async fn init_nctl<I: RegIo, F: FirmwareFiles, O: H2cOut>(
    io: &mut I,
    files: &mut F,
    src: &Sources,
    rfe: u8,
    cv: u8,
) -> R<(), I, F, O> {
    preinit_nctl(io)
        .await
        .map_err(PhyError::Io)?
        .map_err(|Timeout| PhyError::Timeout("NCTL"))?;
    init_reg::<I, F, O>(io, files, src.nctl, rfe, cv, Config::Bb).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_rules() {
        // rfe 1 cv 0, rfe 1 cv 1, rfe 2 cv 0xFF.
        let heads = [0xF001_0000, 0xF001_0001, 0xF002_00FF];
        assert_eq!(sel_headline(&heads, 1, 1), Some(1), "exact");
        assert_eq!(sel_headline(&heads, 2, 1), Some(2), "cv don't care");
        assert_eq!(sel_headline(&heads, 1, 5), Some(1), "highest cv of the RFE");
        assert_eq!(sel_headline(&heads, 9, 0), None);
        let heads = [0xF0FF_0003];
        assert_eq!(sel_headline(&heads, 9, 0), Some(0), "RFE don't care");
    }

    #[test]
    fn branches() {
        let mut b = Branches {
            cfg_target: 0x0002_0001,
            target: 0,
            matched: true,
            found: false,
        };
        let lines = [
            (0x8001_0000, false), // IF rfe1
            (0x4000_0000, false), // CHECK
            (0x0000_0010, false), // not ours
            (0x9002_0001, false), // ELIF rfe2 cv1
            (0x4000_0000, false), // CHECK: match
            (0x0000_0020, true),
            (0xA000_0000, false), // ELSE
            (0x0000_0030, false),
            (0xB000_0000, false), // END
            (0x0000_0040, true),
        ];
        for (a, want) in lines {
            assert_eq!(b.line(a), Ok(want), "{a:#x}");
        }
    }
}
