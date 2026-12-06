//! Register message channel to the firmware (rtw89 `fw.c`
//! `rtw89_fw_msg_reg`): four H2C data registers, a trigger, an answer in
//! four C2H data registers; both sides count their messages in `UDM1`.
//! Used where the driver needs an immediate answer (scheduler TX enable,
//! PHY capabilities).

use crate::hci::RegIo;
#[allow(clippy::wildcard_imports, reason = "the generated register list")]
use crate::regs::*;

const H2C_DATA: [u32; 4] = [
    R_AX_H2CREG_DATA0,
    R_AX_H2CREG_DATA1,
    R_AX_H2CREG_DATA2,
    R_AX_H2CREG_DATA3,
];
const C2H_DATA: [u32; 4] = [
    R_AX_C2HREG_DATA0,
    R_AX_C2HREG_DATA1,
    R_AX_C2HREG_DATA2,
    R_AX_C2HREG_DATA3,
];

/// Register message failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegMsgError<E> {
    Io(E),
    /// The firmware did not take the previous message (5 ms).
    Busy,
    /// No answer (`RTW89_C2H_TIMEOUT_USB`).
    NoAnswer,
    /// An answer of another kind.
    Unexpected(u8),
}

impl<E> From<E> for RegMsgError<E> {
    fn from(e: E) -> Self {
        Self::Io(e)
    }
}

/// Message counters (`fw_info->h2c_counter` / `c2h_counter`).
#[derive(Debug, Default)]
pub struct RegMsg {
    h2c_counter: u8,
    c2h_counter: u8,
}

impl RegMsg {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            h2c_counter: 0,
            c2h_counter: 0,
        }
    }

    /// `rtw89_fw_write_h2c_reg` + `rtw89_fw_read_c2h_reg`: `words` after
    /// the header word fields (function, length); returns the answer's
    /// function id and its four words.
    ///
    /// # Errors
    /// [`RegMsgError`].
    pub async fn call<I: RegIo>(
        &mut self,
        io: &mut I,
        func: u32,
        content_len: u32,
        mut words: [u32; 4],
    ) -> Result<(u8, [u32; 4]), RegMsgError<I::Error>> {
        // H2C: wait until the firmware took the previous one (1 ms / 5 ms).
        io.poll32(R_AX_H2CREG_CTRL, 1000, 5000, |v| v.trailing_zeros() >= 8) // low byte (read8) zero
            .await?
            .map_err(|_| RegMsgError::Busy)?;
        let len = (content_len + RTW89_H2CREG_HDR_LEN).div_ceil(4);
        words[0] = crate::dmac::replace(words[0], RTW89_H2CREG_HDR_FUNC_MASK, func);
        words[0] = crate::dmac::replace(words[0], RTW89_H2CREG_HDR_LEN_MASK, len);
        for (r, w) in H2C_DATA.into_iter().zip(words) {
            io.write32(r, w).await?;
        }
        self.h2c_counter = self.h2c_counter.wrapping_add(1);
        counter(io, B_AX_UDM1_HALMAC_H2C_DEQ_CNT_MASK, self.h2c_counter).await?;
        #[allow(clippy::cast_possible_truncation, reason = "bit 0")]
        io.write8(R_AX_H2CREG_CTRL, B_AX_H2CREG_TRIGGER as u8)
            .await?;
        // C2H
        io.poll32(R_AX_C2HREG_CTRL, 1, RTW89_C2H_TIMEOUT_USB, |v| {
            v & 0xFF != 0
        })
        .await?
        .map_err(|_| RegMsgError::NoAnswer)?;
        let mut ans = [0u32; 4];
        for (a, r) in ans.iter_mut().zip(C2H_DATA) {
            *a = io.read32(r).await?;
        }
        io.write8(R_AX_C2HREG_CTRL, 0).await?;
        self.c2h_counter = self.c2h_counter.wrapping_add(1);
        counter(io, B_AX_UDM1_HALMAC_C2H_ENQ_CNT_MASK, self.c2h_counter).await?;
        #[allow(clippy::cast_possible_truncation, reason = "7-bit field")]
        let id = (ans[0] & RTW89_C2HREG_HDR_FUNC_MASK) as u8;
        Ok((id, ans))
    }

    /// `rtw89_hw_sch_tx_en_h2c(band 0)`: scheduler TX enable bits under
    /// `mask`; the firmware answers with `TX_PAUSE_RPT`.
    ///
    /// # Errors
    /// [`RegMsgError`].
    pub async fn sch_tx_en<I: RegIo>(
        &mut self,
        io: &mut I,
        tx_en: u16,
        mask: u16,
    ) -> Result<(), RegMsgError<I::Error>> {
        let w0 = crate::dmac::enc(u32::from(tx_en), RTW89_H2CREG_SCH_TX_EN_W0_EN);
        let w1 = crate::dmac::enc(u32::from(mask), RTW89_H2CREG_SCH_TX_EN_W1_MASK);
        // struct rtw89_h2creg_sch_tx_en: w0, w1 → 8 bytes − header.
        let (id, _) = self
            .call(
                io,
                RTW89_FWCMD_H2CREG_FUNC_SCH_TX_EN,
                8 - RTW89_H2CREG_HDR_LEN,
                [w0, w1, 0, 0],
            )
            .await?;
        if u32::from(id) == RTW89_FWCMD_C2HREG_FUNC_TX_PAUSE_RPT {
            Ok(())
        } else {
            Err(RegMsgError::Unexpected(id))
        }
    }
}

/// `RF_A`, `RF_B`, `RF_AB` (`enum rtw89_rf_path_bit`); 0 = not set.
pub const RF_A: u8 = 1;
pub const RF_B: u8 = 2;
pub const RF_AB: u8 = 3;
/// `chip->tx_nss` / `rx_nss` of the 8852B.
const CHIP_NSS: u8 = 2;

/// `rtw89_mac_setup_phycap_part0`: what the firmware reports of the module
/// and the antenna choice derived from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhyCap {
    /// `hal->tx_nss`, `hal->rx_nss` (reported, capped by the chip).
    pub tx_nss: u8,
    pub rx_nss: u8,
    /// Reported antenna counts.
    pub tx_ant: u8,
    pub rx_ant: u8,
    /// `hal->antenna_tx` / `antenna_rx` (0 = both paths).
    pub antenna_tx: u8,
    pub antenna_rx: u8,
    /// `hal->tx_path_diversity`.
    pub tx_path_diversity: bool,
}

impl PhyCap {
    /// From the four answer words (`struct rtw89_c2hreg_phycap`).
    #[must_use]
    pub fn from_words(w: &[u32; 4]) -> Self {
        let f = |v: u32, m: u32| -> u8 {
            #[allow(clippy::cast_possible_truncation, reason = "8-bit fields")]
            {
                ((v & m) >> m.trailing_zeros()) as u8
            }
        };
        let tx_nss = f(w[1], RTW89_C2HREG_PHYCAP_W1_TX_NSS);
        let rx_nss = f(w[0], RTW89_C2HREG_PHYCAP_W0_RX_NSS);
        let tx_ant = f(w[3], RTW89_C2HREG_PHYCAP_W3_ANT_TX_NUM);
        let rx_ant = f(w[3], RTW89_C2HREG_PHYCAP_W3_ANT_RX_NUM);
        let cap = |n: u8| if n == 0 { CHIP_NSS } else { n.min(CHIP_NSS) };
        let mut c = Self {
            tx_nss: cap(tx_nss),
            rx_nss: cap(rx_nss),
            tx_ant,
            rx_ant,
            ..Self::default()
        };
        if tx_ant == 1 {
            c.antenna_tx = RF_B;
        }
        if rx_ant == 1 {
            c.antenna_rx = RF_B;
        }
        if tx_nss == 1 && tx_ant == 2 && rx_ant == 2 {
            c.antenna_tx = RF_B;
            c.tx_path_diversity = true;
        }
        c
    }

    /// TX paths of the CMAC table (`__rtw89_fw_h2c_set_tx_path`).
    #[must_use]
    pub const fn ntx_path(&self) -> u8 {
        if self.antenna_tx == 0 {
            RF_AB
        } else {
            self.antenna_tx
        }
    }
}

impl RegMsg {
    /// `rtw89_mac_read_phycap(part 0)` (`GET_FEATURE`, AX: no content) and
    /// `rtw89_mac_setup_phycap_part0` (`cnv_efuse_state` is empty on AX).
    ///
    /// # Errors
    /// [`RegMsgError`] (answer not `PHY_CAP`: `Unexpected`).
    pub async fn phycap<I: RegIo>(&mut self, io: &mut I) -> Result<PhyCap, RegMsgError<I::Error>> {
        let w0 = crate::dmac::enc(0, RTW89_H2CREG_GET_FEATURE_PART_NUM);
        let (id, w) = self
            .call(io, RTW89_FWCMD_H2CREG_FUNC_GET_FEATURE, 0, [w0, 0, 0, 0])
            .await?;
        if u32::from(id) == RTW89_FWCMD_C2HREG_FUNC_PHY_CAP {
            Ok(PhyCap::from_words(&w))
        } else {
            Err(RegMsgError::Unexpected(id))
        }
    }
}

/// `rtw89_write8_mask(UDM1 + 1, mask >> 8, counter)`.
async fn counter<I: RegIo>(io: &mut I, mask16: u32, v: u8) -> Result<(), I::Error> {
    let mask = mask16 >> 8;
    let old = u32::from(io.read8(R_AX_UDM1 + 1).await?);
    #[allow(clippy::cast_possible_truncation, reason = "8-bit register")]
    let new = crate::dmac::replace(old, mask, u32::from(v)) as u8;
    io.write8(R_AX_UDM1 + 1, new).await
}
