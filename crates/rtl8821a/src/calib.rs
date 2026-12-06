//! RF calibration of the 8821A (rtw88 `rtw8821a.c` `rtw8821a_do_iqk`,
//! `rtw88xxa.c` IQK helpers): TX/RX IQ imbalance with LO leakage, path A.
//! The 8821A has no LCK in rtw88 (`do_lck` is `NULL`).
//!
//! The driver runs it before the first transmission after a channel change
//! (`need_rfk`, not while scanning), when an AP starts and from power
//! tracking when the temperature moved by 8 or more.
//!
//! Faithful to the driver, including its quirks: the "IQK ready" and
//! "TX fail" bits are not checked (rtw88 forces them, the original code had
//! a typo), so TX IQK always takes the first result; RX checks its fail bit
//! with up to 10 tries. Results are signed 11-bit values (`>> 21` in C).

use crate::hci::RegIo;
use crate::phy::{Band, Bw, read_rf, write_rf};
use crate::regs::RFREG_MASK;

// Addresses from the C compiler on rtw88 `reg.h`.
const REG_CCASEL: u16 = 0x082C;
const REG_TXPAUSE: u16 = 0x0522;
const REG_BCN_CTRL: u16 = 0x0550;
const REG_RXPSEL: u16 = 0x0808;
const REG_CCA2ND: u16 = 0x0838;
const REG_CCK_RX: u16 = 0x0A04;
const REG_DAC_RSTB: u16 = 0x090C;
const REG_IQK_COM00: u16 = 0x0978;
const REG_IQK_COM32: u16 = 0x097C;
const REG_IQK_COM64: u16 = 0x0980;
const REG_IQK_COM96: u16 = 0x0984;
const REG_3WIRE_SWA: u16 = 0x0C00;
const REG_RX_IQC_AB_A: u16 = 0x0C10;
const REG_CK_MONHA: u16 = 0x0C5C;
const REG_AFE_PWR1_A: u16 = 0x0C60;
const REG_AFE_PWR2_A: u16 = 0x0C64;
const REG_RX_WAIT_CCA_TX_CCK_RFON_A: u16 = 0x0C68;
const REG_OFDM0_XA_TX_IQ_IMBALANCE: u16 = 0x0C80;
const REG_OFDM0_A_TX_AFE: u16 = 0x0C84;
const REG_OFDM0_XB_TX_IQ_IMBALANCE: u16 = 0x0C88;
const REG_TSSI_TRK_SW: u16 = 0x0C8C;
const REG_LSSI_WRITE_A: u16 = 0x0C90;
const REG_TXAGCIDX: u16 = 0x0C94;
const REG_RFECTL_A: u16 = 0x0CB8;
const REG_IQK_DPD_CFG: u16 = 0x0CC4;
const REG_CFG_PMPD: u16 = 0x0CC8;
const REG_IQC_Y: u16 = 0x0CCC;
const REG_IQC_X: u16 = 0x0CD4;
const REG_INTPO_SETA: u16 = 0x0CE8;
const REG_IQKA_END: u16 = 0x0D00;

const RF_DTXLOK: u8 = 0x08;
const RF_CFGCH: u8 = 0x18;
const RF_MODE_TABLE_ADDR: u8 = 0x30;
const RF_MODE_TABLE_DATA0: u8 = 0x31;
const RF_MODE_TABLE_DATA1: u8 = 0x32;
const RF_TXMOD: u8 = 0x58;
const RF_TXA_PREPAD: u8 = 0x65;
const RF_RXBB2: u8 = 0x8F;
const RF_LUTWE: u8 = 0xEF;
const RF18_BW_MASK: u32 = 0x0C00;

const BIT31: u32 = 1 << 31;
/// `CAL_NUM_8821A`.
const CAL_NUM: usize = 3;

/// One register operation (one `await` site per kind keeps the code small).
#[derive(Clone, Copy)]
enum Op {
    W8(u16, u8),
    W32(u16, u32),
    M32(u16, u32, u32),
    /// RF path A, whole 20-bit register.
    Rf(u8, u32),
}

/// `[31] = 0 → page C`, `[31] = 1 → page C1`.
const PAGE_C: Op = Op::M32(REG_CCASEL, BIT31, 0);
const PAGE_C1: Op = Op::M32(REG_CCASEL, BIT31, 1);

async fn run<I: RegIo>(io: &mut I, ops: &[Op]) -> Result<(), I::Error> {
    for op in ops {
        match *op {
            Op::W8(a, v) => io.write8(a, v).await?,
            Op::W32(a, v) => io.write32(a, v).await?,
            Op::M32(a, m, v) => io.write32_mask(a, m, v).await?,
            Op::Rf(a, v) => write_rf(io, a, RFREG_MASK, v).await?,
        }
    }
    Ok(())
}

/// `rtw88xxa_iqk_backup_mac_bb` registers (`backup_macbb_reg`).
const MACBB: [u16; 8] = [0x520, 0x550, 0x808, 0xA04, 0x90C, 0xC00, 0x838, 0x82C];
/// `backup_afe_reg`.
const AFE: [u16; 4] = [0xC5C, 0xC60, 0xC64, 0xC68];
/// `backup_rf_reg`.
const RF_BACKUP: [u8; 3] = [0x65, 0x8F, 0x00];

/// `rtw88xxa_iqk_configure_mac` (after page C).
const CONFIGURE_MAC: [Op; 6] = [
    PAGE_C,
    Op::W8(REG_TXPAUSE, 0x3F),
    // BIT_EN_BCN_FUNCTION of both ports off.
    Op::M32(REG_BCN_CTRL, 0x0808, 0),
    Op::W8(REG_RXPSEL, 0),
    Op::M32(REG_CCA2ND, 0xF, 0xC),
    Op::W8(REG_CCK_RX + 3, 0xF),
];

/// Tail of `rtw8821a_iqk_restore_afe` (after the AFE registers).
const RESTORE_AFE_TAIL: [Op; 10] = [
    PAGE_C1,
    Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0),
    Op::W32(REG_OFDM0_A_TX_AFE, 0),
    Op::W32(REG_OFDM0_XB_TX_IQ_IMBALANCE, 0),
    Op::W32(REG_TSSI_TRK_SW, 0x3C00_0000),
    Op::W32(REG_LSSI_WRITE_A, 0x0000_0080),
    Op::W32(REG_TXAGCIDX, 0),
    Op::W32(REG_IQK_DPD_CFG, 0x2004_0000),
    Op::W32(REG_CFG_PMPD, 0x2000_0000),
    Op::W32(REG_RFECTL_A, 0),
];

/// Result of one IQK run (signed 11-bit X/Y as filled into the BB), for
/// logs and tests. `None`: no calibration value (TX: nothing written; RX:
/// 0x200/0 written when TX worked).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Iqk {
    pub tx: Option<(i32, i32)>,
    pub rx: Option<(i32, i32)>,
}

/// `rtw8821a_do_iqk`: back up MAC/BB, AFE and RF registers, run IQK,
/// restore. `ext_pa_5g` from [`crate::phy::PhyEfuse`].
///
/// # Errors
/// I/O error (registers may then be left in calibration state; the caller
/// restarts the dongle).
pub async fn do_iqk<I: RegIo>(
    io: &mut I,
    band: Band,
    bw: Bw,
    ext_pa_5g: bool,
) -> Result<Iqk, I::Error> {
    run(io, &[PAGE_C]).await?;
    let mut macbb = [0u32; MACBB.len()];
    for (v, &a) in macbb.iter_mut().zip(&MACBB) {
        *v = io.read32(a).await?;
    }
    let mut afe = [0u32; AFE.len()];
    for (v, &a) in afe.iter_mut().zip(&AFE) {
        *v = io.read32(a).await?;
    }
    let mut rf = [0u32; RF_BACKUP.len()];
    for (v, &a) in rf.iter_mut().zip(&RF_BACKUP) {
        *v = read_rf(io, a, u32::MAX).await?;
    }
    run(io, &CONFIGURE_MAC).await?;

    let res = iqk(io, band, bw, ext_pa_5g).await?;

    run(io, &[PAGE_C]).await?;
    for (&v, &a) in rf.iter().zip(&RF_BACKUP) {
        write_rf(io, a, RFREG_MASK, v).await?;
    }
    for (&v, &a) in afe.iter().zip(&AFE) {
        io.write32(a, v).await?;
    }
    run(io, &RESTORE_AFE_TAIL).await?;
    run(io, &[PAGE_C]).await?;
    for (&v, &a) in macbb.iter().zip(&MACBB) {
        io.write32(a, v).await?;
    }
    Ok(res)
}

/// Signed 11-bit field of `REG_IQKA_END` bits 26:16 (`x <<= 21` then `>> 21`).
#[allow(
    clippy::cast_possible_wrap,
    reason = "sign extension of the 11-bit field"
)]
const fn s11(v: u32) -> i32 {
    ((v << 21) as i32) >> 21
}

/// One shot: start, 10 ms, stop.
async fn shot<I: RegIo>(io: &mut I) -> Result<(), I::Error> {
    run(
        io,
        &[
            Op::W32(REG_IQK_COM64, 0xFA00_0000),
            Op::W32(REG_IQK_COM64, 0xF800_0000),
        ],
    )
    .await?;
    io.delay_us(10_000).await;
    io.write32(REG_RFECTL_A, 0).await
}

/// Read X and Y of the last shot (`sel` = `REG_RFECTL_A` selectors).
async fn read_xy<I: RegIo>(io: &mut I, sel: [u32; 2]) -> Result<(i32, i32), I::Error> {
    let mut xy = [0i32; 2];
    for (v, s) in xy.iter_mut().zip(sel) {
        io.write32(REG_RFECTL_A, s).await?;
        *v = s11(io.read32_mask(REG_IQKA_END, 0x07FF_0000).await?);
    }
    Ok((xy[0], xy[1]))
}

const TX_SEL: [u32; 2] = [0x0200_0000, 0x0400_0000];
const RX_SEL: [u32; 2] = [0x0600_0000, 0x0800_0000];

/// TX IQK without VDF (`rtw8821a_iqk_tx_vdf_false`): one shot, always
/// accepted (see the module note).
async fn tx_plain<I: RegIo>(io: &mut I) -> Result<(i32, i32), I::Error> {
    run(
        io,
        &[
            Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0x1800_8C10),
            Op::W32(REG_OFDM0_A_TX_AFE, 0x3800_8C10),
            Op::W32(REG_RFECTL_A, 0x0010_0000),
        ],
    )
    .await?;
    shot(io).await?;
    read_xy(io, TX_SEL).await
}

/// TX IQK with VDF at 80 MHz (`rtw8821a_iqk_tx_vdf_true`): three shots,
/// the third with the delay term from the first two.
async fn tx_vdf<I: RegIo>(io: &mut I) -> Result<(i32, i32), I::Error> {
    let mut y = [0i32; 3];
    let mut last = (0, 0);
    for k in 0..3 {
        match k {
            0 => {
                run(
                    io,
                    &[
                        Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0x1800_8C38),
                        Op::W32(REG_OFDM0_A_TX_AFE, 0x3800_8C38),
                        Op::M32(REG_INTPO_SETA, BIT31, 0),
                    ],
                )
                .await?;
            }
            1 => {
                run(
                    io,
                    &[
                        Op::M32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 1 << 28, 0),
                        Op::M32(REG_OFDM0_A_TX_AFE, 1 << 28, 0),
                        Op::M32(REG_INTPO_SETA, BIT31, 0),
                    ],
                )
                .await?;
            }
            _ => {
                // (vdf_y[1] >> 20) - (vdf_y[0] >> 20) on the `<< 21` values.
                let mut dt = 2 * (y[1] - y[0]);
                dt = (16 * dt) * 10_000 / 15_708;
                dt = (dt >> 1) + (dt & 1);
                #[allow(clippy::cast_sign_loss, reason = "masked to 14 bits as in C")]
                let dt = dt as u32 & 0x3FFF;
                run(
                    io,
                    &[
                        Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0x1800_8C20),
                        Op::W32(REG_OFDM0_A_TX_AFE, 0x3800_8C20),
                        Op::M32(REG_INTPO_SETA, BIT31, 1),
                        Op::M32(REG_INTPO_SETA, 0x3FFF_0000, dt),
                    ],
                )
                .await?;
            }
        }
        io.write32(REG_RFECTL_A, 0x0010_0000).await?;
        shot(io).await?;
        last = read_xy(io, TX_SEL).await?;
        y[k] = last.1;
    }
    Ok(last)
}

/// RX IQK (`rtw8821a_iqk_rx`): up to 10 shots until the fail bit is clear.
async fn rx<I: RegIo>(io: &mut I) -> Result<Option<(i32, i32)>, I::Error> {
    io.write32(REG_RFECTL_A, 0x0010_0000).await?;
    for _ in 0..10 {
        shot(io).await?;
        if io.read32_mask(REG_IQKA_END, 1 << 11).await? == 0 {
            return Ok(Some(read_xy(io, RX_SEL).await?));
        }
        run(
            io,
            &[
                Op::M32(REG_RX_IQC_AB_A, 0x0000_03FF, 0x200 >> 1),
                Op::M32(REG_RX_IQC_AB_A, 0x03FF_0000, 0),
            ],
        )
        .await?;
    }
    Ok(None)
}

/// `rtw88xxa_iqk_finish`: the mean of the first pair closer than
/// `threshold` in X and Y.
fn finish(xy: &[(i32, i32)], threshold: i32) -> Option<(i32, i32)> {
    for (i, a) in xy.iter().enumerate() {
        for b in &xy[i + 1..] {
            if (a.0 - b.0).abs() < threshold && (a.1 - b.1).abs() < threshold {
                // C division truncates toward zero, as `midpoint` does.
                return Some((a.0.midpoint(b.0), a.1.midpoint(b.1)));
            }
        }
    }
    None
}

/// RF writes of the TX setup (`RF_LUTWE` on, mode table, PAD, RXBB, off);
/// LOK uses entries 1..6 (`RF_LUTWE` stays at its LOK value).
const TX_RF: [Op; 7] = [
    Op::Rf(RF_LUTWE, 0x80000),
    Op::Rf(RF_MODE_TABLE_ADDR, 0x20000),
    Op::Rf(RF_MODE_TABLE_DATA0, 0x0003F),
    Op::Rf(RF_MODE_TABLE_DATA1, 0xF3FC3),
    Op::Rf(RF_TXA_PREPAD, 0x931D5),
    Op::Rf(RF_RXBB2, 0x8A001),
    Op::Rf(RF_LUTWE, 0),
];

/// Common BB part before a TX shot: DAC reset, TXAGC index, TX/RX X,Y.
const fn tx_bb(com96: u32) -> [Op; 5] {
    [
        Op::W32(REG_DAC_RSTB, 0x0000_8000),
        Op::M32(REG_TXAGCIDX, 1, 1),
        Op::W32(REG_IQK_COM00, 0x2900_2000),
        Op::W32(REG_IQK_COM32, 0xA900_2000),
        Op::W32(REG_IQK_COM96, com96),
    ]
}

/// `rtw8821a_iqk` (USB: one RX loop).
#[allow(
    clippy::too_many_lines,
    reason = "one calibration flow, kept in the driver's order"
)]
async fn iqk<I: RegIo>(io: &mut I, band: Band, bw: Bw, ext_pa_5g: bool) -> Result<Iqk, I::Error> {
    let g5 = band == Band::G5;
    let mut tx_xy = [(0i32, 0i32); CAL_NUM];
    let mut rx_xy = [(0i32, 0i32); CAL_NUM];
    let (mut tx_n, mut rx_n) = (0usize, 0usize);
    for cal in 0..CAL_NUM {
        // ---- LOK ----
        run(
            io,
            &[
                PAGE_C,
                Op::W32(REG_AFE_PWR1_A, 0x7777_7777),
                Op::W32(REG_AFE_PWR2_A, 0x7777_7777),
                Op::W32(REG_RX_WAIT_CCA_TX_CCK_RFON_A, 0x1979_1979),
                Op::M32(REG_3WIRE_SWA, 0xF, 0x4),
                Op::M32(REG_CK_MONHA, 0x0700_0000, 0x7),
                Op::Rf(RF_LUTWE, 0x80002),
            ],
        )
        .await?;
        write_rf(io, RF_CFGCH, 0x00C00, 0x3).await?;
        run(io, &TX_RF[1..6]).await?;
        run(io, &tx_bb(0x0046_2910)).await?;
        run(
            io,
            &[
                PAGE_C1,
                Op::W32(
                    REG_OFDM0_XB_TX_IQ_IMBALANCE,
                    if ext_pa_5g { 0x8214_03F7 } else { 0x8214_03F4 },
                ),
                Op::W32(REG_TSSI_TRK_SW, if g5 { 0x6816_3E96 } else { 0x2816_3E96 }),
                Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0x1800_8C10),
                Op::W32(REG_OFDM0_A_TX_AFE, 0x3800_8C10),
                Op::W32(REG_RFECTL_A, 0x0010_0000),
            ],
        )
        .await?;
        shot(io).await?;
        run(io, &[PAGE_C]).await?;
        let lok = read_rf(io, RF_DTXLOK, 0xF_FC00).await?;
        write_rf(io, RF_TXMOD, 0x7_FE00, lok).await?;
        match bw {
            Bw::B40 => write_rf(io, RF_CFGCH, RF18_BW_MASK, 0x1).await?,
            Bw::B80 => write_rf(io, RF_CFGCH, RF18_BW_MASK, 0x0).await?,
            Bw::B20 => {}
        }
        // ---- TX ----
        run(io, &[PAGE_C1, PAGE_C]).await?;
        run(io, &TX_RF).await?;
        run(io, &tx_bb(0x0046_A910)).await?;
        run(
            io,
            &[
                PAGE_C1,
                Op::W32(
                    REG_OFDM0_XB_TX_IQ_IMBALANCE,
                    if ext_pa_5g { 0x8214_03F7 } else { 0x8214_03E3 },
                ),
                Op::W32(REG_TSSI_TRK_SW, if g5 { 0x4016_3E96 } else { 0x0016_3E96 }),
            ],
        )
        .await?;
        let t = if bw == Bw::B80 {
            tx_vdf(io).await?
        } else {
            tx_plain(io).await?
        };
        tx_xy[cal] = t;
        // ---- RX ----
        run(io, &[PAGE_C]).await?;
        run(
            io,
            &[
                Op::Rf(RF_LUTWE, 0x80000),
                Op::Rf(RF_MODE_TABLE_ADDR, 0x30000),
                Op::Rf(RF_MODE_TABLE_DATA0, 0x0002F),
                Op::Rf(RF_MODE_TABLE_DATA1, 0xFFFBB),
                Op::Rf(RF_RXBB2, 0x88001),
                Op::Rf(RF_TXA_PREPAD, 0x931D8),
                Op::Rf(RF_LUTWE, 0),
            ],
        )
        .await?;
        #[allow(clippy::cast_sign_loss, reason = "11-bit fields as in C")]
        let (tx_x, tx_y) = (t.0 as u32 & 0x7FF, t.1 as u32 & 0x7FF);
        run(
            io,
            &[
                Op::M32(REG_IQK_COM00, 0x03FF_8000, tx_x),
                Op::M32(REG_IQK_COM00, 0x0000_07FF, tx_y),
                Op::M32(REG_IQK_COM00, BIT31, 1),
                Op::M32(REG_IQK_COM00, BIT31, 0),
                Op::W32(REG_DAC_RSTB, 0x0000_8000),
                Op::W32(REG_IQK_COM96, 0x0046_A911),
                PAGE_C1,
                Op::W32(REG_OFDM0_XA_TX_IQ_IMBALANCE, 0x3800_8C10),
                Op::W32(REG_OFDM0_A_TX_AFE, 0x1800_8C10),
                Op::W32(REG_OFDM0_XB_TX_IQ_IMBALANCE, 0x0214_0119),
                Op::W32(REG_TSSI_TRK_SW, 0x2816_0D00),
            ],
        )
        .await?;
        tx_n += 1;
        // The driver counts the latest RX result per round and stores it at
        // the round's index.
        if let Some(r) = rx(io).await? {
            rx_xy[cal] = r;
            rx_n += 1;
        }
    }

    let mut res = Iqk::default();
    if tx_n == 0 {
        return Ok(res);
    }
    res.tx = finish(&tx_xy[..tx_n], 3);
    #[allow(clippy::cast_sign_loss, reason = "11-bit fields as in C")]
    let (x, y) = res.tx.map_or((0x200, 0), |(x, y)| (x as u32, y as u32));
    run(
        io,
        &[
            PAGE_C1,
            Op::W32(REG_LSSI_WRITE_A, 0x0000_0080),
            Op::W32(REG_IQK_DPD_CFG, 0x2004_0000),
            Op::W32(REG_CFG_PMPD, 0x2000_0000),
            Op::M32(REG_IQC_Y, 0x7FF, y),
            Op::M32(REG_IQC_X, 0x7FF, x),
        ],
    )
    .await?;
    if rx_n == 0 {
        return Ok(res);
    }
    res.rx = finish(&rx_xy[..rx_n], 4);
    #[allow(clippy::cast_sign_loss, reason = "`unsigned int` shift as in C")]
    let (x, y) = res.rx.map_or((0x200, 0), |(x, y)| (x as u32, y as u32));
    run(
        io,
        &[
            PAGE_C,
            Op::M32(REG_RX_IQC_AB_A, 0x0000_03FF, x >> 1),
            Op::M32(REG_RX_IQC_AB_A, 0x03FF_0000, (y >> 1) & 0x3FF),
        ],
    )
    .await?;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_pairs() {
        assert_eq!(s11(0x7FF), -1);
        assert_eq!(s11(0x200), 0x200);
        assert_eq!(s11(0x400), -0x400);
        assert_eq!(s11(0x1FF), 0x1FF);
        // First close pair wins; C division truncates toward zero.
        assert_eq!(finish(&[(10, 0), (50, 0), (11, -3)], 3), None);
        assert_eq!(finish(&[(10, 0), (50, 0), (11, -2)], 3), Some((10, -1)));
        assert_eq!(finish(&[(10, 0), (20, 0)], 3), None);
        assert_eq!(finish(&[(10, 0)], 3), None);
    }
}
