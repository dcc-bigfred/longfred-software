//! Power sequences (rtw88 `mac.c` `rtw_pwr_seq_parser`, tables
//! `rtw8821a_table.c` `card_enable_flow_8821a` / `card_disable_flow_8821a`;
//! USB entries only, generated from the C source).
//!
//! Commands: read-modify-write of a byte under a mask, poll a byte until
//! `(v & mask) == value & mask` (every 50 µs, up to 20 000 times), delay
//! (`offset` µs when `value` = 0, ms when 1). Entries apply to the cut
//! versions in `cut_mask` (`1 << (cut + 1)`).

use crate::hci::RegIo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PwrOp {
    Write,
    Poll,
    Delay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PwrCmd {
    pub offset: u16,
    pub cut_mask: u8,
    pub cmd: PwrOp,
    pub mask: u8,
    pub value: u8,
}

/// `RTW_PWR_POLLING_CNT` at 50 µs.
pub const POLL_COUNT: u32 = 20_000;
const POLL_STEP_US: u32 = 50;

#[derive(Debug, PartialEq, Eq)]
pub enum PowerError<E> {
    Io(E),
    /// Poll of this register timed out.
    Poll(u16),
}

/// `cut_version_to_mask`.
#[must_use]
pub const fn cut_mask(cut: u8) -> u8 {
    1u8.wrapping_shl(cut as u32 + 1)
}

/// Run one flow (list of sequences) for chip cut `cut`.
///
/// # Errors
/// I/O error or a poll that never matched.
pub async fn run<I: RegIo>(
    io: &mut I,
    flow: &[&[PwrCmd]],
    cut: u8,
) -> Result<(), PowerError<I::Error>> {
    let cm = cut_mask(cut);
    for seq in flow {
        for c in *seq {
            if c.cut_mask & cm == 0 {
                continue;
            }
            match c.cmd {
                PwrOp::Write => {
                    let v = io.read8(c.offset).await.map_err(PowerError::Io)?;
                    let v = (v & !c.mask) | (c.value & c.mask);
                    io.write8(c.offset, v).await.map_err(PowerError::Io)?;
                }
                PwrOp::Poll => {
                    let target = c.value & c.mask;
                    let mut ok = false;
                    for _ in 0..POLL_COUNT {
                        if io.read8(c.offset).await.map_err(PowerError::Io)? & c.mask == target {
                            ok = true;
                            break;
                        }
                        io.delay_us(POLL_STEP_US).await;
                    }
                    if !ok {
                        return Err(PowerError::Poll(c.offset));
                    }
                }
                PwrOp::Delay => {
                    let us = if c.value == 0 {
                        u32::from(c.offset)
                    } else {
                        u32::from(c.offset) * 1000
                    };
                    io.delay_us(us).await;
                }
            }
        }
    }
    Ok(())
}

/// `card_enable_flow_8821a`.
pub const CARD_ENABLE_FLOW: [&[PwrCmd]; 2] =
    [TRANS_CARDDIS_TO_CARDEMU_8821A, TRANS_CARDEMU_TO_ACT_8821A];
/// `card_disable_flow_8821a`.
pub const CARD_DISABLE_FLOW: [&[PwrCmd]; 2] =
    [TRANS_ACT_TO_CARDEMU_8821A, TRANS_CARDEMU_TO_CARDDIS_8821A];

// ---- generated from rtw88 rtw8821a_table.c (GPL-2.0 OR BSD-3-Clause) ----

/// `trans_carddis_to_cardemu_8821a` (USB entries).
pub const TRANS_CARDDIS_TO_CARDEMU_8821A: &[PwrCmd] = &[
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x88,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x004A,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x18,
        value: 0x00,
    },
];

/// `trans_cardemu_to_act_8821a` (USB entries).
pub const TRANS_CARDEMU_TO_ACT_8821A: &[PwrCmd] = &[
    PwrCmd {
        offset: 0x0020,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0067,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x10,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0001,
        cut_mask: 0xFF,
        cmd: PwrOp::Delay,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0000,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x20,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x1C,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0006,
        cut_mask: 0xFF,
        cmd: PwrOp::Poll,
        mask: 0x02,
        value: 0x02,
    },
    PwrCmd {
        offset: 0x0006,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x80,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x18,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Poll,
        mask: 0x01,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x004F,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0067,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x30,
        value: 0x30,
    },
    PwrCmd {
        offset: 0x0025,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x40,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0049,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x02,
    },
    PwrCmd {
        offset: 0x0063,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x02,
    },
    PwrCmd {
        offset: 0x0062,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0058,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x005A,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x02,
    },
    PwrCmd {
        offset: 0x002E,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0xFF,
        value: 0x82,
    },
    PwrCmd {
        offset: 0x0010,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x40,
        value: 0x40,
    },
];

/// `trans_act_to_cardemu_8821a` (USB entries).
pub const TRANS_ACT_TO_CARDEMU_8821A: &[PwrCmd] = &[
    PwrCmd {
        offset: 0x001F,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0xFF,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x004F,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0049,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0006,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x02,
        value: 0x02,
    },
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Poll,
        mask: 0x02,
        value: 0x00,
    },
    PwrCmd {
        offset: 0x0000,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x20,
        value: 0x20,
    },
    PwrCmd {
        offset: 0x0020,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x00,
    },
];

/// `trans_cardemu_to_carddis_8821a` (USB entries).
pub const TRANS_CARDEMU_TO_CARDDIS_8821A: &[PwrCmd] = &[
    PwrCmd {
        offset: 0x0005,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x18,
        value: 0x08,
    },
    PwrCmd {
        offset: 0x004A,
        cut_mask: 0xFF,
        cmd: PwrOp::Write,
        mask: 0x01,
        value: 0x01,
    },
];

/// `rtw88xxau_init_power_on`: card enable flow, then DMA / protocol /
/// scheduler / security / 32k timer on in `REG_CR`; on 8821A with
/// `REG_SYS_CFG1 + 3` bit 0 set, `REG_LDO_SWR_CTRL` bit 6.
///
/// # Errors
/// [`PowerError`].
pub async fn init_power_on<I: RegIo>(io: &mut I, cut: u8) -> Result<(), PowerError<I::Error>> {
    use crate::regs::{
        BIT_32K_CAL_TMR_EN, BIT_HCI_RXDMA_EN, BIT_HCI_TXDMA_EN, BIT_MAC_SEC_EN, BIT_PROTOCOL_EN,
        BIT_RXDMA_EN, BIT_SCHEDULE_EN, BIT_TXDMA_EN, REG_CR, REG_LDO_SWR_CTRL, REG_SYS_CFG1,
    };
    run(io, &CARD_ENABLE_FLOW, cut).await?;
    let e = PowerError::Io;
    io.write16(REG_CR, 0).await.map_err(e)?;
    let bits = BIT_HCI_TXDMA_EN
        | BIT_HCI_RXDMA_EN
        | BIT_TXDMA_EN
        | BIT_RXDMA_EN
        | BIT_PROTOCOL_EN
        | BIT_SCHEDULE_EN
        | BIT_MAC_SEC_EN
        | BIT_32K_CAL_TMR_EN;
    io.set16(REG_CR, bits).await.map_err(e)?;
    if io.read8(REG_SYS_CFG1 + 3).await.map_err(e)? & 1 != 0 {
        io.set8(REG_LDO_SWR_CTRL, 1 << 6).await.map_err(e)?;
    }
    Ok(())
}
