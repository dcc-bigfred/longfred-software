//! Conditional register tables (rtw88 `phy.c` `rtw_parse_tbl_phy_cond`,
//! `check_positive`; `main.h` `struct rtw_phy_cond`).
//!
//! A table is a list of (word, word) pairs. A pair whose first word has bit
//! 31 (`pos`) set opens / switches a branch (`branch` bits 29:28: IF, ELIF,
//! ELSE, ENDIF) and stores the condition; a pair with bit 30 (`neg`)
//! evaluates the stored condition; other pairs are (address, value) and are
//! applied when the current branch matches. Condition word bits: `rfe` 7:0,
//! `intf` 11:8, `pkg` 15:12, `cut` 27:24; the second word carries the
//! external LNA/PA types (`glna`, `gpa`, `alna`, `apa`).

use crate::hci::RegIo;

const POS: u32 = 1 << 31;
const NEG: u32 = 1 << 30;
const BRANCH_ELSE: u32 = 2;
const BRANCH_ENDIF: u32 = 3;
/// `INTF_USB`.
pub const INTF_USB: u8 = 1 << 1;

/// The driver side of the condition (`rtw_phy_setup_phy_cond`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhyCond {
    /// Chip cut (`hal.cut_version`, 15 when 0).
    pub cut: u8,
    /// Package (15 = unknown).
    pub pkg: u8,
    pub intf: u8,
    /// `efuse.rfe_option`.
    pub rfe: u8,
    pub glna: u8,
    pub gpa: u8,
    pub alna: u8,
    pub apa: u8,
}

impl PhyCond {
    /// USB 8821A with `cut` and `rfe` from the eFuse, no external PA/LNA.
    #[must_use]
    pub const fn usb(cut: u8, rfe: u8) -> Self {
        Self {
            cut: if cut == 0 { 15 } else { cut },
            pkg: 15,
            intf: INTF_USB,
            rfe,
            glna: 0,
            gpa: 0,
            alna: 0,
            apa: 0,
        }
    }

    /// `check_positive` for 8812A / 8821A.
    fn matches(self, c: u32, c2: u32) -> bool {
        let b = c.to_le_bytes();
        let (rfe, intf, pkg, cut) = (b[0], b[1] & 0x0F, b[1] >> 4, b[3] & 0x0F);
        if cut != 0 && cut != self.cut
            || pkg != 0 && pkg != self.pkg
            || intf != 0 && intf != self.intf
        {
            return false;
        }
        if rfe.trailing_zeros() >= 4 {
            return true;
        }
        if rfe & self.rfe != rfe {
            return false;
        }
        let t = c2.to_le_bytes();
        !(rfe & 1 != 0 && t[0] != self.glna
            || rfe & 2 != 0 && t[1] != self.gpa
            || rfe & 4 != 0 && t[2] != self.alna
            || rfe & 8 != 0 && t[3] != self.apa)
    }
}

/// (address, value) pairs of a table (its words) that apply for `cond`.
pub struct Entries<I> {
    words: I,
    cond: PhyCond,
    pos: (u32, u32),
    matched: bool,
    skipped: bool,
}

/// Iterate the applicable entries of a conditional table.
#[must_use]
pub fn entries<I: Iterator<Item = u32>>(words: I, cond: PhyCond) -> Entries<I> {
    Entries {
        words,
        cond,
        pos: (0, 0),
        matched: true,
        skipped: false,
    }
}

impl<I: Iterator<Item = u32>> Iterator for Entries<I> {
    type Item = (u32, u32);

    fn next(&mut self) -> Option<(u32, u32)> {
        loop {
            let (a, b) = (self.words.next()?, self.words.next()?);
            if a & POS != 0 {
                match (a >> 28) & 3 {
                    BRANCH_ENDIF => {
                        self.matched = true;
                        self.skipped = false;
                    }
                    BRANCH_ELSE => self.matched = !self.skipped,
                    _ => self.pos = (a, b),
                }
            } else if a & NEG != 0 {
                if self.skipped {
                    self.matched = false;
                } else if self.cond.matches(self.pos.0, self.pos.1) {
                    self.matched = true;
                    self.skipped = true;
                } else {
                    self.matched = false;
                }
            } else if self.matched {
                return Some((a, b));
            }
        }
    }
}

/// Register address of a table entry (all MAC/BB registers are < 0x10000).
fn reg(addr: u32) -> u16 {
    let b = addr.to_le_bytes();
    u16::from_le_bytes([b[0], b[1]])
}

/// `rtw_phy_cfg_mac`: byte writes.
///
/// # Errors
/// I/O error.
pub async fn apply_mac<I: RegIo>(
    io: &mut I,
    table: impl Iterator<Item = u32>,
    cond: PhyCond,
) -> Result<(), I::Error> {
    for (addr, data) in entries(table, cond) {
        io.write8(reg(addr), data.to_le_bytes()[0]).await?;
    }
    Ok(())
}

/// `rtw_phy_cfg_bb` / `rtw_phy_cfg_agc`: 32-bit writes; in BB tables the
/// addresses 0xFE..0xF9 are delays (50 ms, 5 ms, 1 ms, 50 µs, 5 µs, 1 µs).
///
/// # Errors
/// I/O error.
pub async fn apply_bb<I: RegIo>(
    io: &mut I,
    table: impl Iterator<Item = u32>,
    cond: PhyCond,
) -> Result<(), I::Error> {
    for (addr, data) in entries(table, cond) {
        let delay = match addr {
            0xFE => 50_000,
            0xFD => 5000,
            0xFC => 1000,
            0xFB => 50,
            0xFA => 5,
            0xF9 => 1,
            _ => 0,
        };
        if delay > 0 {
            io.delay_us(delay).await;
        } else {
            io.write32(reg(addr), data).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    const IF_USB_RFE: u32 = POS | (INTF_USB as u32) << 8 | 0x0C;
    const ELIF_SDIO: u32 = POS | 1 << 28 | 4 << 8;
    const ELSE: u32 = POS | 2 << 28;
    const ENDIF: u32 = POS | 3 << 28;

    fn table() -> Vec<u32> {
        std::vec![
            0x10, 1, // unconditional
            IF_USB_RFE, 0, NEG, 0, 0x20, 2, // USB with rfe 0x0C
            ELIF_SDIO, 0, NEG, 0, 0x20, 3, // SDIO
            ELSE, 0, 0x20, 4, // anything else
            ENDIF, 0, 0x30, 5,
        ]
    }

    fn run(c: PhyCond) -> Vec<(u32, u32)> {
        entries(table().into_iter(), c).collect()
    }

    #[test]
    fn branches() {
        // rfe 0x0C has bits 2 and 3 → type checks: alna/apa must be 0.
        assert_eq!(
            run(PhyCond::usb(1, 0x0C)),
            [(0x10, 1), (0x20, 2), (0x30, 5)]
        );
        // Other RFE: falls to ELSE.
        assert_eq!(
            run(PhyCond::usb(1, 0x01)),
            [(0x10, 1), (0x20, 4), (0x30, 5)]
        );
        let mut sdio = PhyCond::usb(1, 0);
        sdio.intf = 4;
        assert_eq!(run(sdio), [(0x10, 1), (0x20, 3), (0x30, 5)]);
    }

    #[test]
    fn generated_agc_table_is_well_formed() {
        use crate::tables::{RTW8821A_AGC, RTW8821A_BB, RTW8821A_MAC};
        let agc = || RTW8821A_AGC.iter().copied();
        let base: Vec<_> = entries(agc(), PhyCond::usb(1, 0)).collect();
        let rfe_c: Vec<_> = entries(agc(), PhyCond::usb(1, 0x0C)).collect();
        // Exactly one branch of each IF block applies: same count, different values.
        assert_eq!(base.len(), rfe_c.len());
        assert_ne!(base, rfe_c);
        assert!(base.iter().all(|(a, _)| a & (POS | NEG) == 0));
        assert_eq!(
            entries(RTW8821A_MAC.iter().copied(), PhyCond::usb(1, 0)).count(),
            RTW8821A_MAC.len() / 2
        );
        assert!(entries(RTW8821A_BB.iter().copied(), PhyCond::usb(1, 0)).count() > 100);
    }
}
