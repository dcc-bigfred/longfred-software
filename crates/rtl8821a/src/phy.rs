//! Baseband / RF of the 8821A (1T1R, path A) — rtw88 `rtw88xxa.c`:
//! `rtw88xxa_phy_read_rf`, `rtw_phy_write_rf_reg_sipi`, `phy_bb_config`,
//! `phy_rf_config`, `switch_band`, `switch_channel`, `post_set_bw_mode`,
//! `set_channel_rf`, `set_channel_bb_swing`, and the tail of
//! `rtw88xxa_power_on`. Transmit power: [`crate::txpower`]; IQK:
//! [`crate::calib`]; DIG and power tracking: [`crate::dig`], [`crate::pwrtrack`].

use crate::hci::RegIo;
use crate::lz::table;
use crate::phy_table::{self, PhyCond};
use crate::regs::{
    BB_SWING_MASK, BIT_BT_PTA_EN, BIT_CHECK_CCK_EN, BIT_DPDT_SEL_EN, BIT_DPDT_WL_SEL,
    BIT_FEN_BB_GLB_RST, BIT_FEN_BB_RSTB, BIT_FEN_USBA, BIT_RF_EN, BIT_RF_RSTB, BIT_RF_SDM_RSTB,
    BIT_RFMOD, BIT_RFMOD_40M, BIT_RFMOD_80M, BIT_RX_PSEL_RST, REG_3WIRE_SWA, REG_ACLK_MON,
    REG_ADC160, REG_ADCCLK, REG_AFE_CTRL3, REG_BAR_MODE_CTRL, REG_BWINDICATION, REG_CCA2ND,
    REG_CCK_CHECK, REG_CCK_RX, REG_CLKTRK, REG_DATA_SC, REG_EARLY_MODE_CONTROL, REG_FWHW_TXQ_CTRL,
    REG_GPIO_MUXCFG, REG_HSSI_READ, REG_HWSEQ_CTRL, REG_L1PKTH, REG_LED_CFG, REG_LSSI_WRITE_A,
    REG_NAV_CTRL, REG_PI_READ_A, REG_QUEUE_CTRL, REG_RF_B_CTRL, REG_RF_CTRL, REG_RFE_INV_A,
    REG_RFE_PINMUX_A, REG_RRSR, REG_RXPSEL, REG_RXSB, REG_SEC_CMD, REG_SI_READ_A, REG_SYS_FUNC_EN,
    REG_SYS_SDIO_CTRL, REG_TX_RPT_TIME, REG_TXPKT_EMPTY, REG_TXPSEL, REG_TXSCALE_A, REG_TXSCALE_B,
    REG_USB_HRPWM, REG_WMAC_TRXPTCL_CTL, RF_CFGCH, RF18_BAND_MASK, RF18_BW_MASK, RF18_CHANNEL_MASK,
    RF18_RFSI_MASK, RFREG_MASK,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    G2,
    G5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bw {
    B20,
    B40,
    B80,
}

/// `RTW_SC_*` (primary 20 MHz position).
pub mod sc {
    pub const DONT_CARE: u8 = 0;
    pub const UPPER_20: u8 = 1;
    pub const LOWER_20: u8 = 2;
    pub const UPMOST_20: u8 = 3;
    pub const LOWEST_20: u8 = 4;
    pub const UPPER_40: u8 = 9;
    pub const LOWER_40: u8 = 10;
}

/// eFuse fields the PHY uses (`rtw88xxa_read_efuse`, 8821A: no external
/// PA/LNA, RFE 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhyEfuse {
    pub crystal_cap: u8,
    pub thermal_meter: u8,
    pub tx_bb_swing_2g: u8,
    pub tx_bb_swing_5g: u8,
    /// External 5 GHz PA (`pa_type` 0xBC bit 0, 0xFF = none; `rtw_chip_efuse_info_setup`).
    pub ext_pa_5g: bool,
}

impl PhyEfuse {
    /// From the logical map (`struct rtw88xxa_efuse`: `xtal_k` 0xB9,
    /// `thermal_meter` 0xBA, `tx_bb_swing_setting_2g/5g` 0xC6/0xC7).
    #[must_use]
    pub fn from_map(log: &[u8; crate::efuse::LOG_SIZE]) -> Self {
        Self {
            crystal_cap: if log[0xB9] == 0xFF { 0x20 } else { log[0xB9] },
            thermal_meter: log[0xBA],
            // Unprogrammed (0xFF) counts as 0 (`rtw_chip_efuse_info_setup`).
            tx_bb_swing_2g: if log[0xC6] == 0xFF { 0 } else { log[0xC6] },
            tx_bb_swing_5g: if log[0xC7] == 0xFF { 0 } else { log[0xC7] },
            ext_pa_5g: log[0xBC] != 0xFF && log[0xBC] & 1 != 0,
        }
    }

    /// `rtw88xxa_get_bb_swing` (path A).
    #[must_use]
    pub fn bb_swing(&self, band: Band) -> u32 {
        const SETTING: [u32; 4] = [0x200, 0x16A, 0x101, 0x0B6];
        let s = match band {
            Band::G2 => self.tx_bb_swing_2g,
            Band::G5 => self.tx_bb_swing_5g,
        };
        SETTING[usize::from(s & 0x3)]
    }

    /// Path B setting (bits 3:2), written though the 8821A has one path.
    #[must_use]
    pub fn bb_swing_b(&self, band: Band) -> u32 {
        const SETTING: [u32; 4] = [0x200, 0x16A, 0x101, 0x0B6];
        let s = match band {
            Band::G2 => self.tx_bb_swing_2g,
            Band::G5 => self.tx_bb_swing_5g,
        };
        SETTING[usize::from((s >> 2) & 0x3)]
    }
}

/// `rtw88xxa_phy_read_rf` (path A, 8821A: 20 µs before the read).
///
/// # Errors
/// I/O error.
pub async fn read_rf<I: RegIo>(io: &mut I, addr: u8, mask: u32) -> Result<u32, I::Error> {
    let pi = io.read32_mask(REG_3WIRE_SWA, 0x4).await? != 0;
    io.write32_mask(REG_HSSI_READ, 0xFF, u32::from(addr))
        .await?;
    io.delay_us(20).await;
    let reg = if pi { REG_PI_READ_A } else { REG_SI_READ_A };
    io.read32_mask(reg, mask).await
}

/// `rtw_phy_write_rf_reg_sipi` (path A): `addr << 20 | data` to the LSSI
/// register, read-modify-write for a partial mask, 13 µs settle.
///
/// # Errors
/// I/O error.
pub async fn write_rf<I: RegIo>(
    io: &mut I,
    addr: u8,
    mask: u32,
    data: u32,
) -> Result<(), I::Error> {
    let mask = mask & RFREG_MASK;
    let data = if mask == RFREG_MASK {
        data
    } else {
        let old = read_rf(io, addr, RFREG_MASK).await?;
        (old & !mask) | (data << mask.trailing_zeros())
    };
    io.write32(
        REG_LSSI_WRITE_A,
        ((u32::from(addr) << 20) | (data & 0xF_FFFF)) & 0x0FFF_FFFF,
    )
    .await?;
    io.delay_us(13).await;
    Ok(())
}

/// `rtw_phy_cfg_rf` over a conditional table: 0xFFE = 50 ms, 0xFE = 100 µs,
/// else a full-mask RF write and 1 µs.
///
/// # Errors
/// I/O error.
pub async fn apply_rf<I: RegIo>(
    io: &mut I,
    table: impl Iterator<Item = u32>,
    cond: PhyCond,
) -> Result<(), I::Error> {
    for (addr, data) in phy_table::entries(table, cond) {
        match addr {
            0xFFE => io.delay_us(50_000).await,
            0xFE => io.delay_us(100).await,
            _ => {
                write_rf(io, addr.to_le_bytes()[0], RFREG_MASK, data).await?;
                io.delay_us(1).await;
            }
        }
    }
    Ok(())
}

/// `rtw88xxa_phy_bb_config` + `phy_rf_config` (USB).
///
/// # Errors
/// I/O error.
pub async fn bb_rf_config<I: RegIo>(
    io: &mut I,
    cond: PhyCond,
    efuse: &PhyEfuse,
) -> Result<(), I::Error> {
    let v = io.read8(REG_SYS_FUNC_EN).await? | BIT_FEN_USBA;
    io.write8(REG_SYS_FUNC_EN, v).await?;
    io.write8(REG_SYS_FUNC_EN, v | BIT_FEN_BB_RSTB | BIT_FEN_BB_GLB_RST)
        .await?;
    let rf = BIT_RF_EN | BIT_RF_RSTB | BIT_RF_SDM_RSTB;
    io.write8(REG_RF_CTRL, rf).await?;
    io.write8(REG_RF_B_CTRL, rf).await?;
    phy_table::apply_bb(io, table::BB.words(), cond).await?;
    phy_table::apply_bb(io, table::AGC.words(), cond).await?;
    let cap = u32::from(efuse.crystal_cap & 0x3F);
    io.write32_mask(REG_AFE_CTRL3, 0x00FF_F000, cap | (cap << 6))
        .await?;
    apply_rf(io, table::RF_A.words(), cond).await
}

/// Basic rate bitmaps (`DESC_RATE*`): 1, 2, 5.5, 11, 6, 12, 24 Mb/s on
/// 2.4 GHz; 6, 12, 24 Mb/s on 5 GHz.
const BASIC_2G: u32 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6) | (1 << 8);
const BASIC_5G: u32 = (1 << 4) | (1 << 6) | (1 << 8);

/// `rtw88xxa_switch_band` for the 8821A without BT (RTL8811AU, one antenna:
/// the driver switches the external band switch itself).
///
/// # Errors
/// I/O error.
pub async fn switch_band<I: RegIo>(
    io: &mut I,
    band: Band,
    btcoex: bool,
    efuse: &PhyEfuse,
) -> Result<(), I::Error> {
    if !btcoex {
        // rtw8821a_set_ext_band_switch
        io.write32_mask(REG_LED_CFG, BIT_DPDT_SEL_EN, 0).await?;
        io.write32_mask(REG_LED_CFG, BIT_DPDT_WL_SEL, 1).await?;
        io.write32_mask(REG_RFE_INV_A, 0xF, 7).await?;
        io.write32_mask(REG_RFE_INV_A, 0xF0, 7).await?;
        let sel = if band == Band::G2 { 1 } else { 2 };
        io.write32_mask(REG_RFE_INV_A, (1 << 29) | (1 << 28), sel)
            .await?;
    }
    match band {
        Band::G2 => {
            set32(io, REG_RXPSEL, BIT_RX_PSEL_RST).await?;
            // rtw8821a_phy_set_rfe_reg_24g (no external LNA)
            io.write32_mask(REG_RFE_PINMUX_A, 0xF000, 0x7).await?;
            io.write32_mask(REG_RFE_PINMUX_A, 0xF0, 0x7).await?;
            rfe_bypass_ext_lna(io).await?;
            io.write32_mask(REG_TXSCALE_A, 0xF00, 0).await?;
            io.write32_mask(REG_TXPSEL, 0xF0, 0x1).await?;
            io.write32_mask(REG_CCK_RX, 0x0F00_0000, 0x1).await?;
            io.write32_mask(REG_RRSR, 0xF_FFFF, BASIC_2G).await?;
            io.clr8(REG_CCK_CHECK, BIT_CHECK_CCK_EN).await?;
        }
        Band::G5 => {
            // rtw8821a_phy_set_rfe_reg_5g
            io.write32_mask(REG_RFE_PINMUX_A, 0xF000, 0x5).await?;
            io.write32_mask(REG_RFE_PINMUX_A, 0xF0, 0x4).await?;
            rfe_bypass_ext_lna(io).await?;
            io.set8(REG_CCK_CHECK, BIT_CHECK_CCK_EN).await?;
            // Wait for the TX queues to drain (≤ 2.5 ms).
            for _ in 0..50 {
                if io.read16(REG_TXPKT_EMPTY).await? & 0x30 == 0x30 {
                    break;
                }
                io.delay_us(50).await;
            }
            set32(io, REG_RXPSEL, BIT_RX_PSEL_RST).await?;
            io.write32_mask(REG_TXSCALE_A, 0xF00, 1).await?;
            io.write32_mask(REG_TXPSEL, 0xF0, 0).await?;
            io.write32_mask(REG_CCK_RX, 0x0F00_0000, 0xF).await?;
            io.write32_mask(REG_RRSR, 0xF_FFFF, BASIC_5G).await?;
        }
    }
    // rtw88xxa_set_channel_bb_swing (power tracking state is software, WR2b)
    io.write32_mask(REG_TXSCALE_A, BB_SWING_MASK, efuse.bb_swing(band))
        .await?;
    io.write32_mask(REG_TXSCALE_B, BB_SWING_MASK, efuse.bb_swing_b(band))
        .await
}

async fn rfe_bypass_ext_lna<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    io.write32_mask(REG_RFE_INV_A, 1 << 20, 0).await?;
    io.write32_mask(REG_RFE_INV_A, 1 << 22, 0).await?;
    io.write32_mask(REG_RFE_PINMUX_A, 0x7, 0x7).await?;
    io.write32_mask(REG_RFE_PINMUX_A, 0x700, 0x7).await
}

async fn set32<I: RegIo>(io: &mut I, addr: u16, bits: u32) -> Result<(), I::Error> {
    let v = io.read32(addr).await?;
    io.write32(addr, v | bits).await
}

/// `REG_CLKTRK` frequency area per channel (`rtw88xxa_switch_channel`).
#[must_use]
pub const fn fc_area(ch: u8) -> u32 {
    match ch {
        36..=48 => 0x494,
        50..=64 => 0x453,
        100..=116 => 0x452,
        118.. => 0x412,
        _ => 0x96A,
    }
}

/// RF 0x18 band bits per channel (`rf_mod_ag`).
#[must_use]
pub const fn rf_mod_ag(ch: u8) -> u32 {
    match ch {
        36..=64 => 0x101,
        100..=140 => 0x301,
        141.. => 0x501,
        _ => 0x000,
    }
}

/// `rtw88xxa_set_channel`: band switch when needed, channel, bandwidth
/// (`post_set_bw_mode`, 1T1R), RF bandwidth. `primary` = [`sc`] value.
///
/// # Errors
/// I/O error.
pub async fn set_channel<I: RegIo>(
    io: &mut I,
    ch: u8,
    bw: Bw,
    primary: u8,
    btcoex: bool,
    efuse: &PhyEfuse,
) -> Result<(), I::Error> {
    let old = if io.read8(REG_CCK_CHECK).await? & BIT_CHECK_CCK_EN != 0 {
        Band::G5
    } else {
        Band::G2
    };
    let new = if ch > 14 { Band::G5 } else { Band::G2 };
    if new != old {
        switch_band(io, new, btcoex, efuse).await?;
    }
    // switch_channel
    io.write32_mask(REG_CLKTRK, 0x1FFE_0000, fc_area(ch))
        .await?;
    write_rf(io, RF_CFGCH, RF18_RFSI_MASK | RF18_BAND_MASK, rf_mod_ag(ch)).await?;
    write_rf(io, RF_CFGCH, RF18_CHANNEL_MASK, u32::from(ch)).await?;
    // post_set_bw_mode
    let v = io.read16(REG_WMAC_TRXPTCL_CTL).await? & !BIT_RFMOD;
    let v = v | match bw {
        Bw::B80 => BIT_RFMOD_80M,
        Bw::B40 => BIT_RFMOD_40M,
        Bw::B20 => 0,
    };
    io.write16(REG_WMAC_TRXPTCL_CTL, v).await?;
    let txsc20 = primary;
    let txsc40 = match bw {
        Bw::B80 if txsc20 == sc::UPPER_20 || txsc20 == sc::UPMOST_20 => sc::UPPER_40,
        Bw::B80 => sc::LOWER_40,
        _ => 0,
    };
    let txsc = (txsc20 & 0xF) | ((txsc40 & 0xF) << 4);
    io.write8(REG_DATA_SC, txsc).await?;
    let reg_837 = io.read8(REG_BWINDICATION + 3).await?;
    let txsc32 = u32::from(txsc);
    match bw {
        Bw::B20 => {
            io.write32_mask(REG_ADCCLK, 0x0030_03C3, 0x0030_0200)
                .await?;
            io.write32_mask(REG_ADC160, 1 << 30, 0).await?;
            io.write32_mask(REG_L1PKTH, 0x03C0_0000, 8).await?;
        }
        Bw::B40 => {
            io.write32_mask(REG_ADCCLK, 0x0030_03C3, 0x0030_0201)
                .await?;
            io.write32_mask(REG_ADC160, 1 << 30, 0).await?;
            io.write32_mask(REG_ADCCLK, 0x3C, txsc32).await?;
            io.write32_mask(REG_CCA2ND, 0xF000_0000, txsc32).await?;
            let l1 = if reg_837 & (1 << 2) != 0 { 6 } else { 8 };
            io.write32_mask(REG_L1PKTH, 0x03C0_0000, l1).await?;
            let rxsb = io.read32(REG_RXSB).await?;
            let rxsb = if txsc == sc::UPPER_20 {
                rxsb | (1 << 4)
            } else {
                rxsb & !(1 << 4)
            };
            io.write32(REG_RXSB, rxsb).await?;
        }
        Bw::B80 => {
            io.write32_mask(REG_ADCCLK, 0x0030_03C3, 0x0030_0202)
                .await?;
            io.write32_mask(REG_ADC160, 1 << 30, 1).await?;
            io.write32_mask(REG_ADCCLK, 0x3C, txsc32).await?;
            io.write32_mask(REG_CCA2ND, 0xF000_0000, txsc32).await?;
            let l1 = if reg_837 & (1 << 2) != 0 { 5 } else { 7 };
            io.write32_mask(REG_L1PKTH, 0x03C0_0000, l1).await?;
        }
    }
    // set_channel_rf
    let rf_bw = match bw {
        Bw::B20 => 3,
        Bw::B40 => 1,
        Bw::B80 => 0,
    };
    write_rf(io, RF_CFGCH, RF18_BW_MASK, rf_bw).await
}

/// Tail of `rtw88xxa_power_on` after BB/RF config and the 2.4 GHz / 20 MHz
/// band switch (USB, no BT): security engine, HW sequence numbers, BAR,
/// NAV, PTA off, RTS bandwidth, TX report, early mode, USB mode reset, ACK
/// for management frames.
///
/// # Errors
/// I/O error.
pub async fn power_on_tail<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    io.write32(REG_SEC_CMD, (1 << 31) | (1 << 30)).await?;
    io.write8(REG_HWSEQ_CTRL, 0xFF).await?;
    io.write32(REG_BAR_MODE_CTRL, 0x0201_FFFF).await?;
    io.write8(REG_NAV_CTRL + 2, 0).await?;
    io.clr8(REG_GPIO_MUXCFG, BIT_BT_PTA_EN).await?;
    io.clr8(REG_QUEUE_CTRL, 1 << 3).await?;
    io.write8(REG_FWHW_TXQ_CTRL + 1, 0x0F).await?;
    io.write8(REG_EARLY_MODE_CONTROL + 3, 0x01).await?;
    io.write16(REG_TX_RPT_TIME, 0x3DF0).await?;
    io.write8(REG_SYS_SDIO_CTRL, 0).await?;
    io.write8(REG_ACLK_MON, 0).await?;
    io.write8(REG_USB_HRPWM, 0).await?;
    set32(io, REG_FWHW_TXQ_CTRL, 1 << 12).await
}
