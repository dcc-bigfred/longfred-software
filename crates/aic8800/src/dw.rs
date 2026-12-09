//! AIC8800DC/DW bring-up (TX1U Nano = DW), step for step as the Linux
//! `aic8800_fdrv` does it with its default USB build (`CONFIG_ROM_PATCH_EN`,
//! `CONFIG_START_FROM_BOOTROM`, `CONFIG_DPD` + `CONFIG_FORCE_DPD_CALIB`,
//! testmode 0, no power limits):
//!
//! 1. `aicwf_usb_config` — USB settings for ROM `0x119`;
//! 2. `system_config_8800dc` — chip id / sub id, BBPLL, system tables;
//! 3. `aicwf_plat_patch_load_8800dc` — Wi-Fi ROM patch at `0x18_0000`;
//! 4. `aicwf_patch_config_8800dc` — wifisetting, LDPC, AGC, TX gain tables,
//!    patch table file (+ `aicwf_patch_var_config_8800dc` on "H" chips);
//! 5. `aicwf_dpd_calib_8800dc` — calibration firmware at `0x13_0000`, run as a
//!    function call, results read back (skipped when the misc RAM already
//!    holds valid results);
//! 6. user config file (`aic_userconfig_8800dw.txt`);
//! 7. `wdt_config` (sub id < 2), `start_from_bootrom` — start LMAC at
//!    `0x15_0000` with boot type DUMMY;
//! 8. `rwnx_cfg80211_init`: `MM_SET_STACK_START`, `MM_GET_FW_VERSION`,
//!    `aicwf_set_rf_config_8800dc` (TX power level/offset, 4 RF tables,
//!    RF calibration), `MM_GET_MAC_ADDR`, `MM_RESET`, `MM_VERSION`,
//!    `ME_CONFIG`, `ME_CHAN_CONFIG`.
//!
//! Deviation: where the driver ignores a failed memory write and carries on,
//! this port stops with [`BootError`] (the next step would fail anyway).

use heapless::String;
use longfred_80211::stages::Stages;

use crate::dbg::{BOOT_DUMMY, BOOT_FNCALL};
use crate::dongle::{BootError, BootResult, Dbg, Dongle, FirmwareFiles};
use crate::frame::task;
use crate::lmac::{self, MeConfig, RfCalibCfm, StackStartCfm, VersionCfm};
use crate::msg_ids as m;
use crate::tables_dc as t;
use crate::userconfig::UserConfig;

pub const CHIP_ID_ADDR: u32 = 0x4050_0000;
pub const SUB_ID_ADDR: u32 = 0x0000_0020;
pub const USB_CFG_ADDR: u32 = 0x4020_0024;
pub const ROM_FMAC_PATCH_ADDR: u32 = 0x0018_0000;
pub const ROM_FMAC_CALIB_ADDR: u32 = 0x0013_0000;
pub const RAM_LMAC_FW_ADDR: u32 = 0x0015_0000;
/// Calibration entry (`fw_addr` in `aicwf_dpd_calib_8800dc`, Thumb bit set).
pub const CALIB_ENTRY: u32 = 0x0013_0009;
/// ROM pointer block used by patch config and misc RAM (`cfg_base`).
pub const CFG_BASE: u32 = 0x0001_0164;
const PATCH_VARGRP_MAGIC: u32 = 0x4756_4150;
/// `rf_misc_ram_t` offsets: `bit_mask[3] + reserved` @0, `dpd_high[96]` @16,
/// `loft_res[18]` @1744.
const MISC_DPD_HIGH: u32 = 16;
const MISC_LOFT_RES: u32 = 16 + 96 * 4 * 3 + 48 * 4 * 3;
/// Patch table file: 124-byte description + base word, pairs from word 32.
const PATCH_TBL_DESC: usize = 128;

/// DC or DW (selects the user config file name).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Dc,
    Dw,
}

impl Variant {
    const fn userconfig(self) -> &'static str {
        match self {
            Self::Dc => "aic_userconfig_8800dc.txt",
            Self::Dw => "aic_userconfig_8800dw.txt",
        }
    }
}

/// Files per chip revision.
struct RevFiles {
    patch: &'static str,
    patch_tbl: &'static str,
    calib: &'static str,
}

const U02: RevFiles = RevFiles {
    patch: "fmacfw_patch_8800dc_u02.bin",
    patch_tbl: "fmacfw_patch_tbl_8800dc_u02.bin",
    calib: "fmacfw_calib_8800dc_u02.bin",
};
const H_U02: RevFiles = RevFiles {
    patch: "fmacfw_patch_8800dc_h_u02.bin",
    patch_tbl: "fmacfw_patch_tbl_8800dc_h_u02.bin",
    calib: "fmacfw_calib_8800dc_h_u02.bin",
};

/// DPD/LOFT calibration read back after the calibration run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DpdResult {
    pub bit_mask: [u32; 4],
    pub dpd_high: [u32; 96],
    pub loft_res: [u32; 18],
}

/// What bring-up learned about the dongle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DwInfo {
    pub chip_id: u8,
    pub sub_id: u8,
    /// `chip_mcu_id` (bit 25 of the chip id word clear → 1).
    pub mcu_id: u8,
    /// "H" chip (`chip_id & 0xC0 == 0xC0`).
    pub h_chip: bool,
    /// `None` when the misc RAM already held valid calibration.
    pub dpd: Option<DpdResult>,
    pub five_g: bool,
    pub fw_version: String<63>,
    pub mac: [u8; 6],
    pub version: VersionCfm,
    pub rf_calib: RfCalibCfm,
}

async fn msg<D: Dongle, E>(
    d: &mut D,
    id: u16,
    dest: u16,
    params: &[u8],
    cfm: u16,
    out: &mut [u8],
) -> Result<usize, BootError<D::Error, E>> {
    d.request(id, dest, params, cfm, out)
        .await
        .map_err(BootError::Dongle)
}

/// Chip identity read in `system_config_8800dc`.
struct ChipIds {
    chip_id: u8,
    sub_id: u8,
    mcu_id: u8,
    h_chip: bool,
}

/// Run the whole bring-up. `files` must hold the patch, patch table and
/// calibration files of the chip revision (see [`crate::boot`]); the user
/// config file is optional.
pub async fn bring_up<D: Dongle, F: FirmwareFiles>(
    dongle: &mut D,
    files: &mut F,
    variant: Variant,
) -> BootResult<DwInfo, D, F> {
    let mut dbg = Dbg {
        dongle: &mut *dongle,
    };
    // Step times (review S5: the bring-up has never been measured; the
    // patch, the patch table and the calibration firmware come from the
    // host's flash, which may be slower than the USB writes).
    let mut st = Stages::new();
    usb_config(&mut dbg).await?;
    let usb_ms = st.lap();
    let chip = system_config(&mut dbg).await?;
    let system_ms = st.lap();
    let rev = match chip.sub_id {
        1 => &U02,
        2 => &H_U02,
        other => return Err(BootError::UnsupportedRevision(other)),
    };
    dbg.upload(files, rev.patch, ROM_FMAC_PATCH_ADDR).await?;
    let patch_ms = st.lap();
    patch_config(&mut dbg, files, &chip, rev).await?;
    let tables_ms = st.lap();
    let dpd = dpd_calib(&mut dbg, files, rev.calib).await?;
    let dpd_ms = st.lap();
    let cfg = load_userconfig::<D, F>(files, variant).await?;
    let userconfig_ms = st.lap();
    // wdt_config + start_from_bootrom
    if chip.sub_id < 2 {
        let [a, mask, v] = t::WDT_TBL_MASKED[0];
        dbg.mask_write(a, mask, v).await?;
    }
    let _ = dbg.mem_read(RAM_LMAC_FW_ADDR).await?;
    dbg.start_app(RAM_LMAC_FW_ADDR, BOOT_DUMMY).await?;
    let start_ms = st.lap();
    let r = fullmac_init(dongle, &cfg, chip, dpd).await;
    let init_ms = st.lap();
    log::info!(
        "aic: dw steps {} ms (usb {} ms, system {} ms, patch {} ms, tables {} ms, \
         calibration {} ms, userconfig {} ms, start {} ms, init {} ms)",
        st.total(),
        usb_ms,
        system_ms,
        patch_ms,
        tables_ms,
        dpd_ms,
        userconfig_ms,
        start_ms,
        init_ms
    );
    r
}

/// `aicwf_usb_config`.
async fn usb_config<D: Dongle, E>(dbg: &mut Dbg<'_, D>) -> Result<(), BootError<D::Error, E>> {
    if dbg.mem_read(USB_CFG_ADDR).await? & 0xFFFF == 0x119 {
        for [a, v] in t::USBCFG_TBL {
            dbg.mem_write(a, v).await?;
        }
    }
    Ok(())
}

/// `system_config_8800dc` with `set_bbpll_config`.
async fn system_config<D: Dongle, E>(
    dbg: &mut Dbg<'_, D>,
) -> Result<ChipIds, BootError<D::Error, E>> {
    let id_word = dbg.mem_read(CHIP_ID_ADDR).await?;
    let chip_id = id_word.to_le_bytes()[2];
    let mcu_id = u8::from((id_word >> 25) & 1 == 0);
    let sub_id = dbg.mem_read(SUB_ID_ADDR).await?.to_le_bytes()[0];
    let h_chip = chip_id & 0xC0 == 0xC0;
    // Crystal provided by the CPU: make sure the BBPLL is configured.
    if dbg.mem_read(0x4050_0148).await? & 1 != 0 {
        let v = dbg.mem_read(0x4050_5010).await?;
        if v >> 29 != 3 {
            dbg.mem_write(0x4050_5010, (v | (1 << 29) | (1 << 30)) & !(1 << 31))
                .await?;
        }
    }
    let _ = dbg.mem_read(0x4050_0010).await?;
    for [a, v] in t::SYSCFG_TBL_8800DC {
        dbg.mem_write(a, v).await?;
    }
    let masked: &[[u32; 3]] = if h_chip {
        &t::SYSCFG_TBL_MASKED_8800DC_H
    } else {
        &t::SYSCFG_TBL_MASKED_8800DC
    };
    for &[a, mut mask, mut v] in masked {
        if a == 0 {
            break;
        }
        if a == 0x7000_1000 && mcu_id == 0 {
            mask |= (1 << 8) | (1 << 15);
            v |= (1 << 8) | (1 << 15);
        }
        dbg.mask_write(a, mask, v).await?;
    }
    if sub_id == 0 {
        for [a, mask, v] in t::SYSCFG_TBL_MASKED_8800DC_U01 {
            dbg.mask_write(a, mask, v).await?;
        }
    }
    Ok(ChipIds {
        chip_id,
        sub_id,
        mcu_id,
        h_chip,
    })
}

/// `aicwf_patch_config_8800dc` (testmode 0, `adap_test` 0) and
/// `aicwf_patch_var_config_8800dc`.
async fn patch_config<D: Dongle, F: FirmwareFiles>(
    dbg: &mut Dbg<'_, D>,
    files: &mut F,
    chip: &ChipIds,
    rev: &RevFiles,
) -> BootResult<(), D, F> {
    let wifisetting = dbg.mem_read(CFG_BASE).await?;
    let ldpc = dbg.mem_read(CFG_BASE + 8).await?;
    let agc = dbg.mem_read(CFG_BASE + 0xC).await?;
    let txgain = dbg.mem_read(CFG_BASE + 0x10).await?;
    for [off, v] in t::PATCH_TBL_WIFISETTING {
        dbg.mem_write(wifisetting + off, v).await?;
    }
    dbg.block_write_words(ldpc, &t::LDPC_CFG_RAM).await?;
    dbg.block_write_words(agc, &t::AGC_CFG_RAM).await?;
    let gain: &[u32] = if chip.h_chip {
        &t::TXGAIN_MAP_H
    } else {
        &t::TXGAIN_MAP
    };
    dbg.block_write_words(txgain, gain).await?;
    patch_table_load(dbg, files, rev.patch_tbl).await?;
    if chip.sub_id == 2 && dbg.mem_read(ROM_FMAC_PATCH_ADDR).await? == PATCH_VARGRP_MAGIC {
        // Without CONFIG_POWER_LIMIT the flags are read but never changed.
        let _ = dbg.mem_read(ROM_FMAC_PATCH_ADDR + 4).await?;
    }
    Ok(())
}

/// `rwnx_plat_userconfig_load_8800dw` (file optional).
async fn load_userconfig<D: Dongle, F: FirmwareFiles>(
    files: &mut F,
    variant: Variant,
) -> BootResult<UserConfig, D, F> {
    let mut cfg = UserConfig::default();
    let name = variant.userconfig();
    if let Some(size) = files.size(name).await.map_err(BootError::Files)? {
        let mut buf = [0u8; 2048];
        let n = usize::try_from(size).unwrap_or(0).min(buf.len());
        files
            .read(name, 0, &mut buf[..n])
            .await
            .map_err(BootError::Files)?;
        cfg.parse(&buf[..n]);
    }
    Ok(cfg)
}

/// `rwnx_cfg80211_init` messages from `MM_SET_STACK_START` to `ME_CHAN_CONFIG`.
async fn fullmac_init<D: Dongle, E>(
    dongle: &mut D,
    cfg: &UserConfig,
    chip: ChipIds,
    dpd: Option<DpdResult>,
) -> Result<DwInfo, BootError<D::Error, E>> {
    let mut p = [0u8; lmac::ME_CHAN_CONFIG_LEN + 8];
    let mut out = [0u8; 64];
    let n = lmac::set_stack_start(1, 0, 0, 0, &mut p).unwrap_or(0);
    let r = msg(
        dongle,
        m::MM_SET_STACK_START_REQ,
        task::MM,
        &p[..n],
        m::MM_SET_STACK_START_CFM,
        &mut out,
    )
    .await?;
    let stack =
        StackStartCfm::parse(&out[..r]).ok_or(BootError::BadConfirm(m::MM_SET_STACK_START_CFM))?;

    let n = lmac::get_fw_version(&mut p).unwrap_or(0);
    let r = msg(
        dongle,
        m::MM_GET_FW_VERSION_REQ,
        task::MM,
        &p[..n],
        m::MM_GET_FW_VERSION_CFM,
        &mut out,
    )
    .await?;
    let fw_version = fw_version_text(&out[..r]);

    let rf_calib = rf_config(dongle, cfg, chip.h_chip, &mut p, &mut out).await?;

    let n = lmac::get_mac_addr(&mut p).unwrap_or(0);
    let r = msg(
        dongle,
        m::MM_GET_MAC_ADDR_REQ,
        task::MM,
        &p[..n],
        m::MM_GET_MAC_ADDR_CFM,
        &mut out,
    )
    .await?;
    let mac: [u8; 6] = out[..r]
        .get(..6)
        .and_then(|s| s.try_into().ok())
        .ok_or(BootError::BadConfirm(m::MM_GET_MAC_ADDR_CFM))?;

    msg(
        dongle,
        m::MM_RESET_REQ,
        task::MM,
        &[],
        m::MM_RESET_CFM,
        &mut out,
    )
    .await?;
    let r = msg(
        dongle,
        m::MM_VERSION_REQ,
        task::MM,
        &[],
        m::MM_VERSION_CFM,
        &mut out,
    )
    .await?;
    let version = VersionCfm::parse(&out[..r]).ok_or(BootError::BadConfirm(m::MM_VERSION_CFM))?;

    let n = MeConfig::dcdw_default().encode(&mut p).unwrap_or(0);
    msg(
        dongle,
        m::ME_CONFIG_REQ,
        task::ME,
        &p[..n],
        m::ME_CONFIG_CFM,
        &mut out,
    )
    .await?;
    let n = lmac::me_chan_config_2g4(&lmac::CHANNELS_2G4, 20, &mut p).unwrap_or(0);
    msg(
        dongle,
        m::ME_CHAN_CONFIG_REQ,
        task::ME,
        &p[..n],
        m::ME_CHAN_CONFIG_CFM,
        &mut out,
    )
    .await?;

    Ok(DwInfo {
        chip_id: chip.chip_id,
        sub_id: chip.sub_id,
        mcu_id: chip.mcu_id,
        h_chip: chip.h_chip,
        dpd,
        five_g: stack.is_5g_support,
        fw_version,
        mac,
        version,
        rf_calib,
    })
}

/// `mm_get_fw_version_cfm {fw_version_len, fw_version[63]}` as text.
fn fw_version_text(cfm: &[u8]) -> String<63> {
    let mut s = String::new();
    if let Some((&len, rest)) = cfm.split_first() {
        let len = usize::from(len).min(rest.len()).min(63);
        let text = rest[..len].split(|&b| b == 0).next().unwrap_or(&[]);
        for &c in text {
            let _ = s.push(if c.is_ascii_graphic() || c == b' ' {
                char::from(c)
            } else {
                '?'
            });
        }
    }
    s
}

/// `aicwf_set_rf_config_8800dc` (testmode 0).
async fn rf_config<D: Dongle, E>(
    dongle: &mut D,
    cfg: &UserConfig,
    h_chip: bool,
    p: &mut [u8],
    out: &mut [u8],
) -> Result<RfCalibCfm, BootError<D::Error, E>> {
    let lvl = cfg.effective_txpwr_lvl();
    if lvl.enable != 0 {
        let n = lmac::txpwr_lvl_v2(&lvl, p).unwrap_or(0);
        msg(
            dongle,
            m::MM_SET_TXPWR_IDX_LVL_REQ,
            task::MM,
            &p[..n],
            m::MM_SET_TXPWR_IDX_LVL_CFM,
            out,
        )
        .await?;
    }
    if cfg.txpwr_ofst.enable != 0 {
        let n = lmac::txpwr_ofst(&cfg.txpwr_ofst, p).unwrap_or(0);
        msg(
            dongle,
            m::MM_SET_TXPWR_OFST_REQ,
            task::MM,
            &p[..n],
            m::MM_SET_TXPWR_OFST_CFM,
            out,
        )
        .await?;
    }
    let (tx0, tx1): (&[u32], &[u32]) = if h_chip {
        (
            &t::WIFI_TXGAIN_TABLE_24G_8800DCDW_H,
            &t::WIFI_TXGAIN_TABLE_24G_1_8800DCDW_H,
        )
    } else {
        (
            &t::WIFI_TXGAIN_TABLE_24G_8800DCDW,
            &t::WIFI_TXGAIN_TABLE_24G_1_8800DCDW,
        )
    };
    let tables: [(u8, u8, &[u32]); 4] = [
        (0, 1, tx0),
        (16, 1, tx1),
        (0, 0, &t::WIFI_RXGAIN_TABLE_24G_20M_8800DCDW),
        (32, 0, &t::WIFI_RXGAIN_TABLE_24G_40M_8800DCDW),
    ];
    for (ofst, sel, table) in tables {
        let n = lmac::rf_config(ofst, sel, table, p).unwrap_or(0);
        msg(
            dongle,
            m::MM_SET_RF_CONFIG_REQ,
            task::MM,
            &p[..n],
            m::MM_SET_RF_CONFIG_CFM,
            out,
        )
        .await?;
    }
    let n = lmac::rf_calib_dcdw(cfg, p).unwrap_or(0);
    let r = msg(
        dongle,
        m::MM_SET_RF_CALIB_REQ,
        task::MM,
        &p[..n],
        m::MM_SET_RF_CALIB_CFM,
        out,
    )
    .await?;
    RfCalibCfm::parse(&out[..r]).ok_or(BootError::BadConfirm(m::MM_SET_RF_CALIB_CFM))
}

/// `aicwf_patch_table_load`: the first 128 bytes as one block at the address
/// in word 0, then `(addr, value)` pairs from word 32.
async fn patch_table_load<D: Dongle, F: FirmwareFiles>(
    dbg: &mut Dbg<'_, D>,
    files: &mut F,
    name: &'static str,
) -> BootResult<(), D, F> {
    let size = files
        .size(name)
        .await
        .map_err(BootError::Files)?
        .ok_or(BootError::MissingFile(name))?;
    let size = usize::try_from(size).unwrap_or(0);
    let mut head = [0u8; PATCH_TBL_DESC];
    let n = size.min(PATCH_TBL_DESC);
    files
        .read(name, 0, &mut head[..n])
        .await
        .map_err(BootError::Files)?;
    let base = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    dbg.block_write(base, &head[..n]).await?;
    let words = size / 4;
    let mut i = PATCH_TBL_DESC / 4;
    while i + 1 < words {
        let mut pair = [0u8; 8];
        let off = u32::try_from(i * 4).unwrap_or(u32::MAX);
        files
            .read(name, off, &mut pair)
            .await
            .map_err(BootError::Files)?;
        let a = u32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
        let v = u32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
        dbg.mem_write(a, v).await?;
        i += 2;
    }
    Ok(())
}

async fn read_words<D: Dongle, E>(
    dbg: &mut Dbg<'_, D>,
    addr: u32,
    out: &mut [u32],
) -> Result<(), BootError<D::Error, E>> {
    let mut a = addr;
    for w in out {
        *w = dbg.mem_read(a).await?;
        a += 4;
    }
    Ok(())
}

/// `aicwf_misc_ram_valid_check_8800dc` + `aicwf_dpd_calib_8800dc`.
async fn dpd_calib<D: Dongle, F: FirmwareFiles>(
    dbg: &mut Dbg<'_, D>,
    files: &mut F,
    calib: &'static str,
) -> BootResult<Option<DpdResult>, D, F> {
    let misc = dbg.mem_read(CFG_BASE + 0x14).await?;
    let mut bm = [0u32; 4];
    read_words(dbg, misc, &mut bm).await?;
    if bm[0] == 0 && bm[1] & 0xFFF0_0000 == 0x8000_0000 && bm[2] == 0 && bm[3] & 0xFFFF_FF00 == 0 {
        return Ok(None);
    }
    dbg.upload(files, calib, ROM_FMAC_CALIB_ADDR).await?;
    dbg.start_app(CALIB_ENTRY, BOOT_FNCALL).await?;
    let misc = dbg.mem_read(CFG_BASE + 0x14).await?;
    let mut r = DpdResult {
        bit_mask: [0; 4],
        dpd_high: [0; 96],
        loft_res: [0; 18],
    };
    read_words(dbg, misc, &mut r.bit_mask).await?;
    read_words(dbg, misc + MISC_DPD_HIGH, &mut r.dpd_high).await?;
    read_words(dbg, misc + MISC_LOFT_RES, &mut r.loft_res).await?;
    Ok(Some(r))
}
