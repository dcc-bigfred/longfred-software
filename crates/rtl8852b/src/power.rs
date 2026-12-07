//! Chip version, crystal SI bus and power on / off of the 8852B (rtw89
//! `core.c` `rtw89_read_chip_ver`, `mac.c` `rtw89_mac_power_switch`,
//! `rtw89_mac_{read,write}_xtal_si_ax`, `rtw8852b.c`
//! `rtw8852b_pwr_{on,off}_func`).
//!
//! USB only: no `PCIe` calibration steps; the USB 3 mode switch of
//! `rtw89_usb_switch_mode` is not done (the LPC55 host is USB 2).

use crate::hci::{RegIo, Timeout, shift_of};
use crate::ops::{self, Op, OpError};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

/// `CHIP_CBV` (cut B) — the `cv` comparisons of the power sequence.
pub const CHIP_CBV: u8 = 1;

/// Power failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerError<E> {
    Io(E),
    /// A status bit did not come (`-ETIMEDOUT`).
    Timeout(&'static str),
    /// The MAC was already on after power off / on again (`-EBUSY`).
    AlreadyOn,
}

impl<E> From<E> for PowerError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// `FIELD_PREP`.
const fn field(mask: u32, v: u32) -> u32 {
    (v << shift_of(mask)) & mask
}

/// `rtw89_mac_write_xtal_si_ax`: `offset`, `val` under `mask`.
///
/// # Errors
/// I/O, or the SI command did not finish in 50 ms.
pub async fn write_xtal_si<I: RegIo>(
    io: &mut I,
    offset: u8,
    val: u8,
    mask: u8,
) -> Result<(), PowerError<I::Error>> {
    let cmd = field(B_AX_WL_XTAL_SI_ADDR_MASK, offset.into())
        | field(B_AX_WL_XTAL_SI_DATA_MASK, val.into())
        | field(B_AX_WL_XTAL_SI_BITMASK_MASK, mask.into())
        | field(B_AX_WL_XTAL_SI_MODE_MASK, XTAL_SI_NORMAL_WRITE)
        | B_AX_WL_XTAL_SI_CMD_POLL;
    io.write32(R_AX_WLAN_XTAL_SI_CTRL, cmd).await?;
    io.poll32(R_AX_WLAN_XTAL_SI_CTRL, 50, 50_000, |v| {
        v & B_AX_WL_XTAL_SI_CMD_POLL == 0
    })
    .await?
    .map_err(|Timeout| PowerError::Timeout("xtal si write"))?;
    Ok(())
}

/// `rtw89_mac_read_xtal_si_ax`.
///
/// # Errors
/// As [`write_xtal_si`].
pub async fn read_xtal_si<I: RegIo>(io: &mut I, offset: u8) -> Result<u8, PowerError<I::Error>> {
    let cmd = field(B_AX_WL_XTAL_SI_ADDR_MASK, offset.into())
        | field(B_AX_WL_XTAL_SI_MODE_MASK, XTAL_SI_NORMAL_READ)
        | B_AX_WL_XTAL_SI_CMD_POLL;
    io.write32(R_AX_WLAN_XTAL_SI_CTRL, cmd).await?;
    let v = io
        .poll32(R_AX_WLAN_XTAL_SI_CTRL, 50, 50_000, |v| {
            v & B_AX_WL_XTAL_SI_CMD_POLL == 0
        })
        .await?
        .map_err(|Timeout| PowerError::Timeout("xtal si read"))?;
    #[allow(clippy::cast_possible_truncation, reason = "8-bit field")]
    Ok(((v & B_AX_WL_XTAL_SI_DATA_MASK) >> shift_of(B_AX_WL_XTAL_SI_DATA_MASK)) as u8)
}

/// Chip cut (`hal.cv`) and analog cut (`hal.acv`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChipVersion {
    pub cv: u8,
    pub acv: u8,
}

/// `rtw89_read_chip_ver` for the 8852B (`rtw89_is_rtl885xb`: ACV from SI).
///
/// # Errors
/// I/O / SI timeout.
pub async fn chip_version<I: RegIo>(io: &mut I) -> Result<ChipVersion, PowerError<I::Error>> {
    #[allow(clippy::cast_possible_truncation, reason = "4-bit field")]
    let cv = io.read32_mask(R_AX_SYS_CFG1, B_AX_CHIP_VER_MASK).await? as u8;
    #[allow(clippy::cast_possible_truncation, reason = "4-bit field")]
    let acv = (u32::from(read_xtal_si(io, XTAL_SI_CV as u8).await?) & XTAL_SI_ACV_MASK) as u8;
    Ok(ChipVersion { cv, acv })
}

/// eFuse facts the power sequence uses (unknown at the first power on of
/// the probe: `efuse.valid` false).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerCfg {
    pub efuse_valid: bool,
    pub power_k_valid: bool,
    pub rfe_type: u8,
    pub cv: u8,
}

/// `rtw8852b_pwr_sps_ana`: `RTL8852B_DEFAULT_SPS_ANA` (16-bit write).
#[allow(clippy::cast_possible_truncation, reason = "0x4F42")]
const SPS_ANA: u16 = RTL8852B_DEFAULT_SPS_ANA as u16;

#[allow(
    clippy::cast_possible_truncation,
    reason = "8-bit SI registers and fields"
)]
const fn b(v: u32) -> u8 {
    v as u8
}

/// `rtw89_mac_power_switch_boot_mode` (USB).
async fn leave_boot_mode<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    if io.read32_mask(R_AX_GPIO_MUXCFG, B_AX_BOOT_MODE).await? == 0 {
        return Ok(());
    }
    io.write32_clr(R_AX_SYS_PW_CTRL, B_AX_APFN_ONMAC).await?;
    io.write32_clr(R_AX_SYS_STATUS1, B_AX_AUTO_WLPON).await?;
    io.write32_clr(R_AX_GPIO_MUXCFG, B_AX_BOOT_MODE).await?;
    io.write32_clr(R_AX_RSV_CTRL, B_AX_R_DIS_PRST).await
}

/// `rtw8852b_pwr_sps_dig_off`.
async fn sps_dig_off<I: RegIo>(io: &mut I, cfg: &PowerCfg) -> Result<(), I::Error> {
    if cfg.rfe_type == 0x5 {
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_C1_L1_MASK, 0x1)
            .await?;
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_C2_L1_MASK, 0x1)
            .await?;
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_C3_L1_MASK, 0x2)
            .await?;
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_R1_L1_MASK, 0x1)
            .await
    } else {
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_C1_L1_MASK, 0x1)
            .await?;
        io.write32_mask(R_AX_SPS_DIG_OFF_CTRL0, B_AX_C3_L1_MASK, 0x3)
            .await
    }
}

async fn poll_set<I: RegIo>(
    io: &mut I,
    addr: u32,
    bit: u32,
    what: &'static str,
) -> Result<(), PowerError<I::Error>> {
    io.poll32(addr, 1000, 20_000, |v| v & bit != 0)
        .await?
        .map_err(|Timeout| PowerError::Timeout(what))?;
    Ok(())
}

async fn poll_clear<I: RegIo>(
    io: &mut I,
    addr: u32,
    bit: u32,
    what: &'static str,
) -> Result<(), PowerError<I::Error>> {
    io.poll32(addr, 1000, 20_000, |v| v & bit == 0)
        .await?
        .map_err(|Timeout| PowerError::Timeout(what))?;
    Ok(())
}

/// `rtw8852b_pwr_on_func` (USB).
///
/// # Errors
/// I/O / a status bit did not come.
pub async fn pwr_on_func<I: RegIo>(io: &mut I, cfg: &PowerCfg) -> Result<(), PowerError<I::Error>> {
    run_p(io, &PWR_ON_1).await?;
    poll_set(io, R_AX_SYS_PW_CTRL, B_AX_RDY_SYSPWR, "RDY_SYSPWR").await?;
    run_p(io, &[Op::Set32(R_AX_AFE_LDO_CTRL, B_AX_AON_OFF_PC_EN)]).await?;
    poll_set(io, R_AX_AFE_LDO_CTRL, B_AX_AON_OFF_PC_EN, "AON_OFF_PC_EN").await?;

    sps_dig_off(io, cfg).await?;
    run_p(
        io,
        &[
            Op::Set32(R_AX_SYS_PW_CTRL, B_AX_EN_WLON),
            Op::Set32(R_AX_SYS_PW_CTRL, B_AX_APFN_ONMAC),
        ],
    )
    .await?;
    poll_clear(io, R_AX_SYS_PW_CTRL, B_AX_APFN_ONMAC, "APFN_ONMAC").await?;
    run_p(io, &PWR_ON_2).await?;

    if cfg.efuse_valid && !cfg.power_k_valid {
        run_p(
            io,
            &[
                Op::M32(R_AX_SPS_DIG_ON_CTRL0, B_AX_VOL_L1_MASK, 0x9),
                Op::M32(R_AX_SPS_DIG_ON_CTRL0, B_AX_VREFPFM_L_MASK, 0xA),
            ],
        )
        .await?;
        // The CBV step after this is PCIe only.
    }

    enable_functions(io).await?;
    Ok(())
}

/// A write list of the power sequences; a busy crystal SI is a timeout
/// (as `write_xtal_si`), so `power_on` retries.
async fn run_p<I: RegIo>(io: &mut I, list: &[Op]) -> Result<(), PowerError<I::Error>> {
    ops::run(io, list).await.map_err(|e| match e {
        OpError::Io(e) => PowerError::Io(e),
        OpError::Busy => PowerError::Timeout("xtal si write"),
    })
}

/// `rtw8852b_pwr_on_func` up to `RDY_SYSPWR`.
const PWR_ON_1: [Op; 6] = [
    Op::W16(R_AX_SPS_ANA_ON_CTRL2, SPS_ANA),
    Op::Clr32(R_AX_SYS_PW_CTRL, B_AX_AFSM_WLSUS_EN | B_AX_AFSM_PCIE_SUS_EN),
    Op::Set32(R_AX_SYS_PW_CTRL, B_AX_DIS_WLBT_PDNSUSEN_SOPC),
    Op::Set32(R_AX_WLLPS_CTRL, B_AX_DIS_WLBT_LPSEN_LOPC),
    Op::Clr32(R_AX_SYS_PW_CTRL, B_AX_APDM_HPDN),
    Op::Clr32(R_AX_SYS_PW_CTRL, B_AX_APFM_SWLPS),
];

/// `rtw8852b_pwr_on_func` after `APFN_ONMAC`: platform enable pulses, WL
/// pads and analog parameters over the crystal SI, isolation released.
const PWR_ON_2: [Op; 24] = {
    let pe = b(B_AX_PLATFORM_EN);
    let anapar = b(XTAL_SI_ANAPAR_WL);
    [
        Op::Set8(R_AX_PLATFORM_ENABLE, pe),
        Op::Clr8(R_AX_PLATFORM_ENABLE, pe),
        Op::Set8(R_AX_PLATFORM_ENABLE, pe),
        Op::Clr8(R_AX_PLATFORM_ENABLE, pe),
        Op::Set8(R_AX_PLATFORM_ENABLE, pe),
        Op::Set32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_PTA_1P3),
        Op::Si(anapar, b(XTAL_SI_GND_SHDN_WL), b(XTAL_SI_GND_SHDN_WL)),
        Op::Set32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_RFC_1P3),
        Op::Si(anapar, b(XTAL_SI_SHDN_WL), b(XTAL_SI_SHDN_WL)),
        Op::Si(anapar, b(XTAL_SI_OFF_WEI), b(XTAL_SI_OFF_WEI)),
        Op::Si(anapar, b(XTAL_SI_OFF_EI), b(XTAL_SI_OFF_EI)),
        Op::Si(anapar, 0, b(XTAL_SI_RFC2RF)),
        Op::Si(anapar, b(XTAL_SI_PON_WEI), b(XTAL_SI_PON_WEI)),
        Op::Si(anapar, b(XTAL_SI_PON_EI), b(XTAL_SI_PON_EI)),
        Op::Si(anapar, 0, b(XTAL_SI_SRAM2RFC)),
        Op::Si(b(XTAL_SI_SRAM_CTRL), 0, b(XTAL_SI_SRAM_DIS)),
        Op::Si(b(XTAL_SI_XTAL_XMD_2), 0, b(XTAL_SI_LDO_LPS)),
        Op::Si(b(XTAL_SI_XTAL_XMD_4), 0, b(XTAL_SI_LPS_CAP)),
        Op::Set32(R_AX_PMC_DBG_CTRL2, B_AX_SYSON_DIS_PMCR_AX_WRMSK),
        Op::Set32(R_AX_SYS_ISO_CTRL, B_AX_ISO_EB2CORE),
        Op::Clr32(R_AX_SYS_ISO_CTRL, B_AX_PWC_EV2EF_B15),
        Op::Delay(1000),
        Op::Clr32(R_AX_SYS_ISO_CTRL, B_AX_PWC_EV2EF_B14),
        Op::Clr32(R_AX_PMC_DBG_CTRL2, B_AX_SYSON_DIS_PMCR_AX_WRMSK),
    ]
};

/// End of `rtw8852b_pwr_on_func`: DMAC / CMAC functions, EESK pin as BT log.
async fn enable_functions<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    io.write32_set(
        R_AX_DMAC_FUNC_EN,
        B_AX_MAC_FUNC_EN
            | B_AX_DMAC_FUNC_EN
            | B_AX_MPDU_PROC_EN
            | B_AX_WD_RLS_EN
            | B_AX_DLE_WDE_EN
            | B_AX_TXPKT_CTRL_EN
            | B_AX_STA_SCH_EN
            | B_AX_DLE_PLE_EN
            | B_AX_PKT_BUF_EN
            | B_AX_DMAC_TBL_EN
            | B_AX_PKT_IN_EN
            | B_AX_DLE_CPUIO_EN
            | B_AX_DISPATCHER_EN
            | B_AX_BBRPT_EN
            | B_AX_MAC_SEC_EN
            | B_AX_DMACREG_GCKEN,
    )
    .await?;
    io.write32_set(
        R_AX_CMAC_FUNC_EN,
        B_AX_CMAC_EN
            | B_AX_CMAC_TXEN
            | B_AX_CMAC_RXEN
            | B_AX_FORCE_CMACREG_GCKEN
            | B_AX_PHYINTF_EN
            | B_AX_CMAC_DMA_EN
            | B_AX_PTCLTOP_EN
            | B_AX_SCHEDULER_EN
            | B_AX_TMAC_EN
            | B_AX_RMAC_EN,
    )
    .await?;
    io.write32_mask(
        R_AX_EECS_EESK_FUNC_SEL,
        B_AX_PINMUX_EESK_FUNC_SEL_MASK,
        PINMUX_EESK_FUNC_SEL_BT_LOG,
    )
    .await
}

/// `rtw8852b_pwr_off_func` (USB).
///
/// # Errors
/// I/O / a status bit did not come.
pub async fn pwr_off_func<I: RegIo>(io: &mut I) -> Result<(), PowerError<I::Error>> {
    run_p(io, &PWR_OFF_1).await?;
    poll_clear(io, R_AX_SYS_PW_CTRL, B_AX_APFM_OFFMAC, "APFM_OFFMAC").await?;
    run_p(io, &PWR_OFF_2).await
}

/// `rtw8852b_pwr_off_func` (USB) up to `APFM_OFFMAC`.
const PWR_OFF_1: [Op; 17] = {
    let anapar = b(XTAL_SI_ANAPAR_WL);
    [
        Op::W16(R_AX_SPS_ANA_ON_CTRL2, SPS_ANA),
        Op::Si(anapar, b(XTAL_SI_RFC2RF), b(XTAL_SI_RFC2RF)),
        Op::Si(anapar, 0, b(XTAL_SI_OFF_EI)),
        Op::Si(anapar, 0, b(XTAL_SI_OFF_WEI)),
        Op::Si(b(XTAL_SI_WL_RFC_S0), 0, b(XTAL_SI_RF00)),
        Op::Si(b(XTAL_SI_WL_RFC_S1), 0, b(XTAL_SI_RF10)),
        Op::Si(anapar, b(XTAL_SI_SRAM2RFC), b(XTAL_SI_SRAM2RFC)),
        Op::Si(anapar, 0, b(XTAL_SI_PON_EI)),
        Op::Si(anapar, 0, b(XTAL_SI_PON_WEI)),
        Op::Set32(R_AX_SYS_PW_CTRL, B_AX_EN_WLON),
        Op::Clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG),
        Op::Clr8(R_AX_SYS_FUNC_EN, b(B_AX_FEN_BB_GLB_RSTN | B_AX_FEN_BBRSTB)),
        Op::Clr32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_RFC_1P3),
        Op::Si(anapar, 0, b(XTAL_SI_SHDN_WL)),
        Op::Clr32(R_AX_SYS_ADIE_PAD_PWR_CTRL, B_AX_SYM_PADPDN_WL_PTA_1P3),
        Op::Si(anapar, 0, b(XTAL_SI_GND_SHDN_WL)),
        Op::Set32(R_AX_SYS_PW_CTRL, B_AX_APFM_OFFMAC),
    ]
};

/// `rtw8852b_pwr_off_func` after `APFM_OFFMAC`.
const PWR_OFF_2: [Op; 4] = [
    Op::Clr32(R_AX_SYS_PW_CTRL, B_AX_SOP_EDSWR),
    Op::Set32(R_AX_SYS_SWR_CTRL1, B_AX_SYM_CTRL_SPS_PWMFREQ),
    Op::M32(R_AX_SPS_DIG_ON_CTRL0, B_AX_REG_ZCDC_H_MASK, 0x3),
    Op::Rmw(R_AX_SYS_PW_CTRL, B_AX_AFSM_PCIE_SUS_EN, B_AX_AFSM_WLSUS_EN),
];

/// Outcome of one `rtw89_mac_power_switch(on)`.
enum Switch {
    Done,
    /// `reset_pwr_state` found the MAC on (`-EAGAIN` at probe on USB).
    WasOn,
}

async fn switch_on<I: RegIo>(io: &mut I, cfg: &PowerCfg) -> Result<Switch, PowerError<I::Error>> {
    leave_boot_mode(io).await?;
    if io
        .read32_mask(R_AX_IC_PWR_STATE, B_AX_WLMAC_PWR_STE_MASK)
        .await?
        == MAC_AX_MAC_ON
    {
        return Ok(Switch::WasOn);
    }
    pwr_on_func(io, cfg).await?;
    // `rtw89_mac_update_scoreboard(TP_MAJOR)`; the AX MAC has no AON
    // interrupt to clear.
    #[allow(clippy::cast_possible_truncation, reason = "byte value")]
    io.write8(R_AX_SCOREBOARD + 3, MAC_AX_NOTIFY_TP_MAJOR as u8)
        .await?;
    Ok(Switch::Done)
}

/// Power off (`rtw89_mac_power_switch(false)`).
///
/// # Errors
/// I/O / a status bit did not come.
pub async fn power_off<I: RegIo>(io: &mut I) -> Result<(), PowerError<I::Error>> {
    leave_boot_mode(io).await?;
    pwr_off_func(io).await?;
    #[allow(clippy::cast_possible_truncation, reason = "byte value")]
    io.write8(R_AX_SCOREBOARD + 3, MAC_AX_NOTIFY_PWR_MAJOR as u8)
        .await?;
    Ok(())
}

/// `rtw89_mac_pwr_on`: power on; a MAC left on (USB adapter that ran as a
/// mass storage first, or a failed step) is powered off and on again.
///
/// # Errors
/// [`PowerError`].
pub async fn power_on<I: RegIo>(io: &mut I, cfg: &PowerCfg) -> Result<(), PowerError<I::Error>> {
    match switch_on(io, cfg).await {
        Ok(Switch::Done) => return Ok(()),
        Ok(Switch::WasOn) | Err(PowerError::Timeout(_)) => {}
        Err(e) => return Err(e),
    }
    power_off(io).await?;
    match switch_on(io, cfg).await? {
        Switch::Done => Ok(()),
        Switch::WasOn => Err(PowerError::AlreadyOn),
    }
}
