//! RF calibrations of the 8852B run at start (rtw89 `rtw8852b_rfk.c`,
//! `rtw8852b_rfk_init`): DPD backoff (`rtw8852b_dpk_init`), resistor
//! calibration (`rtw8852b_rck`), DAC / ADC DC calibration (`rtw8852b_dack`)
//! and RX DC calibration (`rtw8852b_rx_dck`, also after each channel
//! change). The `reg5` lists of `rtw8852b_rfk_table.c` are read from
//! `rtw8852b_tables.bin` ([`apply`]); their numbers and the register sets
//! of the code are in [`crate::chip_tables`] / [`crate::regs`].
//!
//! rtw89 tells the BT coexistence of each calibration
//! (`rtw89_btc_ntfy_wl_rfk`); the coexistence H2C come with the BT part
//! of the driver [DO WERYFIKACJI: whether the firmware needs them without
//! BT traffic]. Timeouts are recorded, not fatal, as in rtw89.

use longfred_80211::files::FirmwareFiles;

use crate::h2creg::{RegMsg, RegMsgError};
use crate::hci::RegIo;
use crate::ops::{self, Op, OpError};
use crate::phy_init::{self as phy, RFREG_MASK, RfBusy, read_rf, write_rf};
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;
use crate::tables::{Tables, TablesError};
use crate::tables_layout as layout;

/// Calibration failure (I/O, tables, RF serial interface).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RfkError<E, T> {
    Io(E),
    Tables(TablesError<T>),
    Rf,
    RegMsg(RegMsgError<E>),
}

impl<E, T> From<TablesError<T>> for RfkError<E, T> {
    fn from(e: TablesError<T>) -> Self {
        Self::Tables(e)
    }
}

type R<T, I, F> = Result<T, RfkError<<I as RegIo>::Error, <F as FirmwareFiles>::Error>>;

/// `RTW89_DACK_MSBK_NR`.
const MSBK_NR: usize = 16;
/// `ADDC_T_AVG`.
const ADDC_T_AVG: i32 = 100;

/// `struct rtw89_dack_info` (results kept for reload and the log).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dack {
    pub addck_d: [[u32; 2]; 2],
    pub dadck_d: [[u32; 2]; 2],
    pub biask_d: [[u32; 2]; 2],
    pub msbk_d: [[[u8; MSBK_NR]; 2]; 2],
    pub addck_timeout: [bool; 2],
    pub msbk_timeout: [bool; 2],
    pub dadck_timeout: [bool; 2],
    pub done: bool,
}

/// What the start calibrations leave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RfkState {
    pub dack: Dack,
    /// `dpk->dpk_gs[0]`.
    pub dpk_gs: u8,
    /// RCK result per path (RF 0x1B CA field).
    pub rck: [u32; 2],
}

async fn rf_w<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
    v: u32,
) -> R<(), I, F> {
    write_rf(io, path, addr, mask, v)
        .await
        .map_err(RfkError::Io)?
        .map_err(|RfBusy| RfkError::Rf)
}

async fn rf_r<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    path: u8,
    addr: u32,
    mask: u32,
) -> R<u32, I, F> {
    read_rf(io, path, addr, mask)
        .await
        .map_err(RfkError::Io)?
        .map_err(|RfBusy| RfkError::Rf)
}

/// A write list ([`ops::run`]).
async fn run<I: RegIo, F: FirmwareFiles>(io: &mut I, list: &[Op]) -> R<(), I, F> {
    ops::run(io, list).await.map_err(|e| match e {
        OpError::Io(e) => RfkError::Io(e),
        OpError::Busy => RfkError::Rf,
    })
}

async fn bb_w<I: RegIo, F: FirmwareFiles>(io: &mut I, addr: u32, mask: u32, v: u32) -> R<(), I, F> {
    phy::write32_mask(io, addr, mask, v)
        .await
        .map_err(RfkError::Io)
}

async fn bb_r<I: RegIo, F: FirmwareFiles>(io: &mut I, addr: u32, mask: u32) -> R<u32, I, F> {
    phy::read32_mask(io, addr, mask).await.map_err(RfkError::Io)
}

/// Poll a BB field until non-zero (`read_poll_timeout_atomic`, 1 µs
/// steps); `true` on timeout.
async fn bb_poll<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    addr: u32,
    mask: u32,
    timeout_us: u32,
) -> R<bool, I, F> {
    for _ in 0..=timeout_us {
        if bb_r::<I, F>(io, addr, mask).await? != 0 {
            return Ok(false);
        }
        io.delay_us(1).await;
    }
    Ok(true)
}

/// `rtw89_rfk_parser` of the `reg5` list `name` of `rtw8852b_tables.bin`.
///
/// # Errors
/// [`RfkError`].
pub async fn apply<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    name: &'static str,
) -> R<(), I, F> {
    let t = Tables::open(files).await?.find(name).await?;
    let mut c = t.cursor();
    while let Some(d) = c.next_reg5(files).await? {
        match usize::from(d.flag) {
            layout::RTW89_RFK_F_WRF => rf_w::<I, F>(io, d.path, d.addr, d.mask, d.data).await?,
            layout::RTW89_RFK_F_WM => bb_w::<I, F>(io, d.addr, d.mask, d.data).await?,
            layout::RTW89_RFK_F_WS => phy::write32_set(io, d.addr, d.mask)
                .await
                .map_err(RfkError::Io)?,
            layout::RTW89_RFK_F_WC => io
                .write32_clr(d.addr + phy::CR_BASE, d.mask)
                .await
                .map_err(RfkError::Io)?,
            layout::RTW89_RFK_F_DELAY => io.delay_us(d.data).await,
            _ => return Err(RfkError::Tables(TablesError::Format)),
        }
    }
    Ok(())
}

/// `_set_dpd_backoff(phy 0)`.
async fn dpk_init<I: RegIo, F: FirmwareFiles>(io: &mut I) -> R<u8, I, F> {
    let ofdm = bb_r::<I, F>(io, R_DPD_BF, B_DPD_BF_OFDM).await?;
    let scale = bb_r::<I, F>(io, R_DPD_BF, B_DPD_BF_SCA).await?;
    if ofdm + scale >= 44 {
        for path in 0..2u32 {
            bb_w::<I, F>(io, R_DPD_CH0A + (path << 8), B_DPD_CFG, 0x7F_7F7F).await?;
        }
        Ok(0x7F)
    } else {
        Ok(0x5B)
    }
}

/// `_rck` for one path.
async fn rck<I: RegIo, F: FirmwareFiles>(io: &mut I, path: u8) -> R<u32, I, F> {
    let rf5 = rf_r::<I, F>(io, path, RR_RSV1, RFREG_MASK).await?;
    run::<I, F>(
        io,
        &[
            Op::Rf(path, RR_RSV1, RR_RSV1_RST, 0),
            Op::Rf(path, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX),
            Op::Rf(path, RR_RCKC, RFREG_MASK, 0x0_0240),
        ],
    )
    .await?;
    // poll RR_RCKS bit 3 every 2 µs for 30 µs (the result is read anyway)
    for _ in 0..=15 {
        if rf_r::<I, F>(io, path, RR_RCKS, 1 << 3).await? != 0 {
            break;
        }
        io.delay_us(2).await;
    }
    let v = rf_r::<I, F>(io, path, RR_RCKC, RR_RCKC_CA).await?;
    run::<I, F>(
        io,
        &[
            Op::Rf(path, RR_RCKC, RFREG_MASK, v),
            Op::Rf(path, RR_RSV1, RFREG_MASK, rf5),
        ],
    )
    .await?;
    Ok(v)
}

/// `_drck`.
async fn drck<I: RegIo, F: FirmwareFiles>(io: &mut I) -> R<(), I, F> {
    bb_w::<I, F>(io, R_DRCK_V1, B_DRCK_V1_KICK, 1).await?;
    bb_poll::<I, F>(io, R_DRCK_RS, B_DRCK_RS_DONE, 10_000).await?;
    run::<I, F>(
        io,
        &[
            Op::Bb(R_DRCK_V1, B_DRCK_V1_KICK, 0),
            Op::Bb(R_DRCK_FH, B_DRCK_LAT, 1),
            Op::Delay(1),
            Op::Bb(R_DRCK_FH, B_DRCK_LAT, 0),
        ],
    )
    .await?;
    let rck_d = bb_r::<I, F>(io, R_DRCK_RS, B_DRCK_RS_LPS).await?;
    run::<I, F>(
        io,
        &[
            Op::Bb(R_DRCK_V1, B_DRCK_V1_SEL, 0),
            Op::Bb(R_DRCK_V1, B_DRCK_V1_CV, rck_d),
        ],
    )
    .await
}

/// `_check_addc`: the list, then 100 DC samples (only logged in rtw89).
async fn check_addc<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    path_a: bool,
) -> R<(i32, i32), I, F> {
    let t = if path_a {
        "rtw8852b_check_addc_defs_a"
    } else {
        "rtw8852b_check_addc_defs_b"
    };
    apply::<I, F>(io, files, t).await?;
    let (mut re, mut im) = (0i32, 0i32);
    for _ in 0..ADDC_T_AVG {
        let v = io
            .read32(R_DBG32_D + phy::CR_BASE)
            .await
            .map_err(RfkError::Io)?;
        re += sign12(v >> 12);
        im += sign12(v);
    }
    Ok((re / ADDC_T_AVG, im / ADDC_T_AVG))
}

/// `FIELD_GET_SIGNED` of 12 bits.
#[allow(clippy::cast_possible_wrap, reason = "12-bit two's complement")]
const fn sign12(v: u32) -> i32 {
    ((v & 0xFFF) << 20) as i32 >> 20
}

/// `_addck` for one path.
async fn addck_path<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    a: bool,
    dack: &mut Dack,
) -> R<(), I, F> {
    let (dly, ck, ckr, trg, ck_bit, dbg) = if a {
        (
            R_PATH0_SAMPL_DLY_T_V1,
            R_ADDCK0,
            R_ADDCKR0,
            B_ADDCK0_TRG,
            B_ADDCK0,
            (R_P0_NRBW, B_P0_NRBW_DBG),
        )
    } else {
        (
            R_PATH1_SAMPL_DLY_T_V1,
            R_ADDCK1,
            R_ADDCKR1,
            B_ADDCK1_TRG,
            B_ADDCK1,
            (R_P1_DBGMOD, B_P1_DBGMOD_ON),
        )
    };
    let mut pre = [Op::Delay(0); 10];
    let mut n = 0;
    if a {
        pre[0] = Op::Bb(R_ADDCK0, B_ADDCK0_MAN, 0);
        pre[1] = Op::Bb(R_PATH1_SAMPL_DLY_T_V1, 0x30, 0);
        n = 2;
    }
    for op in [
        Op::Bb(dbg.0, dbg.1, 1),
        Op::Bb(R_ANAPAR, B_ANAPAR_ADCCLK, 0),
        Op::Bb(R_ANAPAR, B_ANAPAR_FLTRST, 0),
        Op::Bb(R_ANAPAR, B_ANAPAR_FLTRST, 1),
        Op::Bb(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xF),
        Op::Bb(R_ANAPAR, B_ANAPAR_EN, 0),
        Op::Bb(dly, 1 << 1, 1),
        Op::Bb(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0x3),
    ] {
        pre[n] = op;
        n += 1;
    }
    run::<I, F>(io, &pre[..n]).await?;
    check_addc::<I, F>(io, files, a).await?;
    run::<I, F>(
        io,
        &[
            Op::Bb(ck, trg, 1),
            Op::Bb(ck, trg, 0),
            Op::Delay(1),
            Op::Bb(ck, ck_bit, 1),
        ],
    )
    .await?;
    dack.addck_timeout[usize::from(!a)] = bb_poll::<I, F>(io, ckr, 1, 10_000).await?;
    check_addc::<I, F>(io, files, a).await?;
    run::<I, F>(
        io,
        &[
            Op::Bb(dly, 1 << 1, 0),
            Op::Bb(R_ANAPAR, B_ANAPAR_EN, 1),
            Op::Bb(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xC),
            Op::Bb(R_ANAPAR, B_ANAPAR_ADCCLK, 1),
            Op::Bb(dbg.0, dbg.1, 0),
        ],
    )
    .await
}

/// `_addck_backup` + `_addck_reload`.
async fn addck_backup_reload<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    dack: &mut Dack,
) -> R<(), I, F> {
    bb_w::<I, F>(io, R_ADDCK0, B_ADDCK0, 0).await?;
    dack.addck_d[0] = [
        bb_r::<I, F>(io, R_ADDCKR0, B_ADDCKR0_A0).await?,
        bb_r::<I, F>(io, R_ADDCKR0, B_ADDCKR0_A1).await?,
    ];
    bb_w::<I, F>(io, R_ADDCK1, B_ADDCK1, 0).await?;
    dack.addck_d[1] = [
        bb_r::<I, F>(io, R_ADDCKR1, B_ADDCKR1_A0).await?,
        bb_r::<I, F>(io, R_ADDCKR1, B_ADDCKR1_A1).await?,
    ];
    let mut reload = [Op::Delay(0); 8];
    for (i, (d, ck, val, val2, man)) in [
        (
            R_ADDCK0D,
            R_ADDCK0,
            B_ADDCK0D_VAL,
            B_ADDCK0D_VAL2,
            B_ADDCK0_MAN,
        ),
        (
            R_ADDCK1D,
            R_ADDCK1,
            B_ADDCK1D_VAL,
            B_ADDCK1D_VAL2,
            B_ADDCK1_MAN,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let [i0, i1] = dack.addck_d[i];
        reload[i * 4..i * 4 + 4].copy_from_slice(&[
            Op::Bb(d, val, i0),
            Op::Bb(ck, B_ADDCK0_VAL, i1 >> 6),
            Op::Bb(d, val2, i1 & 0x3F),
            Op::Bb(ck, man, 0x3),
        ]);
    }
    run::<I, F>(io, &reload).await
}

/// Poll `check` (both parts) until true, 10 ms; `true` on timeout.
async fn dack_wait<I: RegIo, F: FirmwareFiles>(io: &mut I, s0: bool, part1: bool) -> R<bool, I, F> {
    for _ in 0..=10_000 {
        let regs = match (s0, part1) {
            (true, true) => [(R_DACK_S0P0, B_DACK_S0P0_OK), (R_DACK_S0P1, B_DACK_S0P1_OK)],
            (true, false) => [(R_DACK_S0P2, B_DACK_S0P2_OK), (R_DACK_S0P3, B_DACK_S0P3_OK)],
            (false, true) => [(R_DACK_S1P0, B_DACK_S1P0_OK), (R_DACK_S1P1, B_DACK_S1P1_OK)],
            (false, false) => [(R_DACK10S, B_DACK_S1P2_OK), (R_DACK11S, B_DACK_S1P3_OK)],
        };
        let a = bb_r::<I, F>(io, regs[0].0, regs[0].1).await? != 0;
        let b = bb_r::<I, F>(io, regs[1].0, regs[1].1).await? != 0;
        // S0 needs both, S1 one of them (`_dack_s1_check_done`).
        if (s0 && a && b) || (!s0 && (a || b)) {
            return Ok(false);
        }
        io.delay_us(1).await;
    }
    Ok(true)
}

/// `_dack_s0` / `_dack_s1` with the backups.
async fn dack_path<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    s0: bool,
    dack: &mut Dack,
) -> R<(), I, F> {
    let p = usize::from(!s0);
    let lists = if s0 {
        [
            "rtw8852b_dack_s0_1_defs",
            "rtw8852b_dack_s0_2_defs",
            "rtw8852b_dack_s0_3_defs",
        ]
    } else {
        [
            "rtw8852b_dack_s1_1_defs",
            "rtw8852b_dack_s1_2_defs",
            "rtw8852b_dack_s1_3_defs",
        ]
    };
    apply::<I, F>(io, files, lists[0]).await?;
    dack.msbk_timeout[p] = dack_wait::<I, F>(io, s0, true).await?;
    apply::<I, F>(io, files, lists[1]).await?;
    dack.dadck_timeout[p] = dack_wait::<I, F>(io, s0, false).await?;
    apply::<I, F>(io, files, lists[2]).await?;
    if !s0 {
        // _check_dadc(B)
        apply::<I, F>(io, files, "rtw8852b_check_dadc_en_defs_b").await?;
        check_addc::<I, F>(io, files, false).await?;
        apply::<I, F>(io, files, "rtw8852b_check_dadc_dis_defs_b").await?;
    }
    // _dack_backup_s0 / _s1
    let (dbg, idx0, rd0, idx1, rd1, bias, dadck_regs) = if s0 {
        (
            (R_P0_NRBW, B_P0_NRBW_DBG),
            (R_DCOF0, B_DCOF0_V),
            (R_DACK_S0P2, B_DACK_S0M0),
            (R_DCOF8, B_DCOF8_V),
            (R_DACK_S0P3, B_DACK_S0M1),
            [
                (R_DACK_BIAS00, B_DACK_BIAS00),
                (R_DACK_BIAS01, B_DACK_BIAS01),
            ],
            [
                (R_DACK_DADCK00, B_DACK_DADCK00),
                (R_DACK_DADCK01, B_DACK_DADCK01),
            ],
        )
    } else {
        (
            (R_P1_DBGMOD, B_P1_DBGMOD_ON),
            (R_DACK10, B_DACK10),
            (R_DACK10S, B_DACK10S),
            (R_DACK11, B_DACK11),
            (R_DACK11S, B_DACK11S),
            [
                (R_DACK_BIAS10, B_DACK_BIAS10),
                (R_DACK_BIAS11, B_DACK_BIAS11),
            ],
            [
                (R_DACK_DADCK10, B_DACK_DADCK10),
                (R_DACK_DADCK11, B_DACK_DADCK11),
            ],
        )
    };
    bb_w::<I, F>(io, dbg.0, dbg.1, 1).await?;
    for i in 0..MSBK_NR {
        #[allow(clippy::cast_possible_truncation, reason = "index < 16")]
        let iu = i as u32;
        bb_w::<I, F>(io, idx0.0, idx0.1, iu).await?;
        #[allow(clippy::cast_possible_truncation, reason = "u8 in rtw89")]
        {
            dack.msbk_d[p][0][i] = bb_r::<I, F>(io, rd0.0, rd0.1).await? as u8;
        }
        bb_w::<I, F>(io, idx1.0, idx1.1, iu).await?;
        #[allow(clippy::cast_possible_truncation, reason = "u8 in rtw89")]
        {
            dack.msbk_d[p][1][i] = bb_r::<I, F>(io, rd1.0, rd1.1).await? as u8;
        }
    }
    for (k, (r, m)) in bias.into_iter().enumerate() {
        dack.biask_d[p][k] = bb_r::<I, F>(io, r, m).await?;
    }
    for (k, (r, m)) in dadck_regs.into_iter().enumerate() {
        dack.dadck_d[p][k] = bb_r::<I, F>(io, r, m).await?;
    }
    bb_w::<I, F>(io, dbg.0, dbg.1, 0).await
}

/// `_dac_cal`.
async fn dac_cal<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    dack: &mut Dack,
) -> R<(), I, F> {
    dack.done = false;
    let rf0 = rf_r::<I, F>(io, 0, RR_MOD, RFREG_MASK).await?;
    let rf1 = rf_r::<I, F>(io, 1, RR_MOD, RFREG_MASK).await?;
    // _afe_init
    io.write32(R_AX_PHYREG_SET, 0xF)
        .await
        .map_err(RfkError::Io)?;
    apply::<I, F>(io, files, "rtw8852b_afe_init_defs").await?;
    drck::<I, F>(io).await?;
    run::<I, F>(
        io,
        &[
            Op::Rf(0, RR_RSV1, RR_RSV1_RST, 0),
            Op::Rf(1, RR_RSV1, RR_RSV1_RST, 0),
            Op::Rf(0, RR_MOD, RFREG_MASK, 0x3_37E1),
            Op::Rf(1, RR_MOD, RFREG_MASK, 0x3_37E1),
        ],
    )
    .await?;
    addck_path::<I, F>(io, files, true, dack).await?;
    addck_path::<I, F>(io, files, false, dack).await?;
    addck_backup_reload::<I, F>(io, dack).await?;
    run::<I, F>(
        io,
        &[
            Op::Rf(0, RR_MODOPT, RFREG_MASK, 0),
            Op::Rf(1, RR_MODOPT, RFREG_MASK, 0),
        ],
    )
    .await?;
    dack_path::<I, F>(io, files, true, dack).await?;
    dack_path::<I, F>(io, files, false, dack).await?;
    dack.done = true;
    run::<I, F>(
        io,
        &[
            Op::Rf(0, RR_MOD, RFREG_MASK, rf0),
            Op::Rf(1, RR_MOD, RFREG_MASK, rf1),
            Op::Rf(0, RR_RSV1, RR_RSV1_RST, 1),
            Op::Rf(1, RR_RSV1, RR_RSV1_RST, 1),
        ],
    )
    .await
}

/// `_wait_rx_mode` (both paths, 5 ms each).
///
/// # Errors
/// [`RfkError`].
pub async fn wait_rx_mode<I: RegIo, F: FirmwareFiles>(io: &mut I) -> R<(), I, F> {
    for p in 0..2 {
        for _ in 0..=2500 {
            if rf_r::<I, F>(io, p, RR_MOD, RR_MOD_MASK).await? != 2 {
                break;
            }
            io.delay_us(2).await;
        }
    }
    Ok(())
}

/// `rtw8852b_rx_dck`: scheduler TX off, wait for RX mode, `_rx_dck` on both
/// paths (TSSI tracking held while it runs), TX back.
///
/// # Errors
/// [`RfkError`].
pub async fn rx_dck<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    reg: &mut RegMsg,
    tssi_mode: [bool; 2],
) -> R<(), I, F> {
    #[allow(clippy::cast_possible_truncation, reason = "16-bit field")]
    let all = B_AX_CTN_TXEN_ALL_MASK as u16;
    let tx_en = io.read16(R_AX_CTN_TXEN).await.map_err(RfkError::Io)?;
    reg.sch_tx_en(io, 0, all).await.map_err(RfkError::RegMsg)?;
    wait_rx_mode::<I, F>(io).await?;
    for p in 0..2u8 {
        let rf5 = rf_r::<I, F>(io, p, RR_RSV1, RFREG_MASK).await?;
        let tune = rf_r::<I, F>(io, p, RR_DCK, RR_DCK_FINE).await?;
        let trk = R_P0_TSSI_TRK + (u32::from(p) << 13);
        // TSSI tracking held (or a no-op delay), _set_rx_dck, restore
        let hold = |v| {
            if tssi_mode[usize::from(p)] {
                Op::Bb(trk, B_P0_TSSI_TRK_EN, v)
            } else {
                Op::Delay(0)
            }
        };
        run::<I, F>(
            io,
            &[
                hold(1),
                Op::Rf(p, RR_RSV1, RR_RSV1_RST, 0),
                Op::Rf(p, RR_DCK, RR_DCK_FINE, 0),
                Op::Rf(p, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX),
                Op::Rf(p, RR_DCK1, RR_DCK1_CLR, 0),
                Op::Rf(p, RR_DCK, RR_DCK_LV, 0),
                Op::Rf(p, RR_DCK, RR_DCK_LV, 1),
                Op::Delay(1000),
                Op::Rf(p, RR_DCK, RR_DCK_FINE, tune),
                Op::Rf(p, RR_RSV1, RFREG_MASK, rf5),
                hold(0),
            ],
        )
        .await?;
    }
    reg.sch_tx_en(io, tx_en, all)
        .await
        .map_err(RfkError::RegMsg)?;
    Ok(())
}

/// `rtw8852b_rfk_init`: DPK backoff, RCK on both paths, DACK, RX DCK.
///
/// # Errors
/// [`RfkError`].
pub async fn init<I: RegIo, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    reg: &mut RegMsg,
) -> R<RfkState, I, F> {
    let mut st = RfkState {
        dpk_gs: dpk_init::<I, F>(io).await?,
        ..RfkState::default()
    };
    for p in 0..2u8 {
        st.rck[usize::from(p)] = rck::<I, F>(io, p).await?;
    }
    dac_cal::<I, F>(io, files, &mut st.dack).await?;
    rx_dck::<I, F>(io, reg, [false; 2]).await?;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::sign12;

    #[test]
    fn twelve_bit_sign() {
        assert_eq!(
            (sign12(0x7FF), sign12(0x800), sign12(0xFFF)),
            (2047, -2048, -1)
        );
    }
}
