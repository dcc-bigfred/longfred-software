//! Register write lists. The rtw89 sequences of constant writes are kept
//! as `const` slices of [`Op`] run by [`run`]: one loop instead of a state
//! of the async state machine per write, which costs the MCU flash far
//! more than the table (plan v1b §5.3, RTL8852BU budget).

use crate::hci::RegIo;
use crate::phy_init::{RfBusy, write_rf};
use crate::power::{PowerError, write_xtal_si};

/// One register operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// `rtw89_write32`.
    W32(u32, u32),
    /// `rtw89_write32_mask` (field value).
    M32(u32, u32, u32),
    /// `rtw89_write32_set` / `_clr`.
    Set32(u32, u32),
    Clr32(u32, u32),
    /// One read-modify-write: clear the first bits, set the second.
    Rmw(u32, u32, u32),
    /// `rtw89_write8` / `_set` / `_clr` / `_mask`.
    W8(u32, u8),
    Set8(u32, u8),
    Clr8(u32, u8),
    M8(u32, u8, u8),
    /// `rtw89_write16`.
    W16(u32, u16),
    /// `rtw89_phy_write32_mask` (BB, `CR_BASE` added).
    Bb(u32, u32, u32),
    /// `rtw89_phy_write32_set` / `_clr`.
    BbSet(u32, u32),
    BbClr(u32, u32),
    /// `rtw89_write_rf(path, addr, mask, data)`.
    Rf(u8, u32, u32, u32),
    /// `rtw89_mac_write_xtal_si(offset, value, mask)`.
    Si(u8, u8, u8),
    /// `udelay` / `fsleep`.
    Delay(u32),
}

/// Why a list stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpError<E> {
    Io(E),
    /// SWSI or crystal SI busy.
    Busy,
}

impl<E> From<E> for OpError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// A 32-bit operation as (address, bits cleared, bits set); `None` for a
/// plain write.
const fn rmw32(op: Op) -> Option<(u32, u32, u32)> {
    let base = crate::phy_init::CR_BASE;
    Some(match op {
        Op::M32(a, m, v) => (a, m, (v << m.trailing_zeros()) & m),
        Op::Set32(a, b) => (a, 0, b),
        Op::Clr32(a, b) => (a, b, 0),
        Op::Rmw(a, c, s) => (a, c, s),
        Op::Bb(a, m, v) => (a + base, m, (v << m.trailing_zeros()) & m),
        Op::BbSet(a, b) => (a + base, 0, b),
        Op::BbClr(a, b) => (a + base, b, 0),
        _ => return None,
    })
}

/// One operation.
async fn one<I: RegIo>(io: &mut I, op: Op) -> Result<(), OpError<I::Error>> {
    if let Some((a, clr, set)) = rmw32(op) {
        if clr == u32::MAX {
            io.write32(a, set).await?;
        } else {
            let v = io.read32(a).await?;
            io.write32(a, (v & !clr) | set).await?;
        }
        return Ok(());
    }
    match op {
        Op::W32(a, v) => io.write32(a, v).await?,
        Op::W8(a, v) => io.write8(a, v).await?,
        Op::Set8(a, b) => io.write8_set(a, b).await?,
        Op::Clr8(a, b) => io.write8_clr(a, b).await?,
        Op::M8(a, m, v) => {
            let old = io.read8(a).await?;
            let sh = m.trailing_zeros();
            io.write8(a, (old & !m) | ((v << sh) & m)).await?;
        }
        Op::W16(a, v) => io.write16(a, v).await?,
        Op::Rf(p, a, m, v) => write_rf(io, p, a, m, v)
            .await?
            .map_err(|RfBusy| OpError::Busy)?,
        Op::Si(o, v, m) => write_xtal_si(io, o, v, m).await.map_err(|e| match e {
            PowerError::Io(e) => OpError::Io(e),
            _ => OpError::Busy,
        })?,
        Op::Delay(us) => io.delay_us(us).await,
        _ => {}
    }
    Ok(())
}

/// Run `ops` in order.
///
/// # Errors
/// [`OpError`] of the first failing operation.
pub async fn run<I: RegIo>(io: &mut I, ops: &[Op]) -> Result<(), OpError<I::Error>> {
    for &op in ops {
        one(io, op).await?;
    }
    Ok(())
}
