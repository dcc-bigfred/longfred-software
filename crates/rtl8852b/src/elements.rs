//! Firmware elements (rtw89 `fw.c` `rtw89_fw_recognize_elements`): after
//! the last image of `rtw8852b_fw-*.bin` come elements with newer BB / RF /
//! NCTL tables, TX power tables per RFE type and regulatory data. rtw89
//! prefers them to the tables compiled into the driver; so does this port.
//! The Web Serial page stores the element section as [`FILE`] in `LFAB`;
//! without it the driver tables ([`crate::tables`]) are used.
//!
//! Element: header of 32 bytes (`struct rtw89_fw_element_hdr`: id, size
//! without the header, version, `aid`, 8 bytes of the union head), content,
//! next element at the following 16-byte boundary.

use longfred_80211::files::FirmwareFiles;

use crate::tables::{Kind, Table, TablesError};

/// Name of the file in the container.
pub const FILE: &str = "rtw8852b_fw_elm.bin";
const HDR_LEN: u32 = 32;
/// `RTW89_FW_ELEMENT_ALIGN`.
const ALIGN: u32 = 16;
/// `RTW89_TXPWR_CONF_DFLT_RFE_TYPE`.
const DFLT_RFE_TYPE: u8 = 0;

/// `enum rtw89_fw_element_id` (the ones the 8852B uses).
pub mod id {
    pub const BB_REG: u32 = 2;
    pub const BB_GAIN: u32 = 3;
    pub const RADIO_A: u32 = 4;
    pub const RADIO_B: u32 = 5;
    pub const RF_NCTL: u32 = 8;
    pub const TXPWR_BYRATE: u32 = 9;
    pub const TXPWR_LMT_2GHZ: u32 = 10;
    pub const TXPWR_LMT_5GHZ: u32 = 11;
    pub const TXPWR_LMT_RU_2GHZ: u32 = 13;
    pub const TXPWR_LMT_RU_5GHZ: u32 = 14;
    pub const TX_SHAPE_LMT: u32 = 16;
    pub const TX_SHAPE_LMT_RU: u32 = 17;
    pub const TXPWR_TRK: u32 = 18;
    pub const REGD: u32 = 20;
}

/// One element header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub id: u32,
    pub size: u32,
    pub ver: [u8; 4],
    pub aid: u16,
    /// First 8 bytes of the union (`reg2.idx`, `txpwr.rfe_type` / `ent_sz` /
    /// `num_ents`, …).
    pub head: [u8; 8],
    /// Offset of the content in [`FILE`].
    pub content: u32,
}

/// A TX power element (`struct __rtw89_fw_txpwr_element`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Txpwr {
    pub rfe_type: u8,
    pub ent_sz: u8,
    pub num_ents: u32,
    pub table: Table,
}

impl Txpwr {
    /// The entries as records of `ent_sz` bytes (`num_ents` of them, as
    /// far as the element reaches).
    #[must_use]
    pub fn entries(&self) -> Table {
        Table {
            elem: usize::from(self.ent_sz),
            len: self
                .table
                .len
                .min(self.num_ents.saturating_mul(u32::from(self.ent_sz))),
            ..self.table
        }
    }
}

/// The element file of a container.
pub struct Elements<'a, F> {
    files: &'a mut F,
    len: u32,
    /// `hal->aid` of the chip.
    aid: u16,
}

impl<'a, F: FirmwareFiles> Elements<'a, F> {
    /// `None` when the container has no element file.
    ///
    /// # Errors
    /// [`TablesError::Files`].
    pub async fn open(files: &'a mut F, aid: u16) -> Result<Option<Self>, TablesError<F::Error>> {
        let len = files.size(FILE).await.map_err(TablesError::Files)?;
        Ok(len.map(|len| Self { files, len, aid }))
    }

    /// The container files (for [`crate::tables::Cursor`]).
    pub fn files(&mut self) -> &mut F {
        self.files
    }

    /// Header at `off`, `None` past the end (`__rtw89_fw_recognize_elements`
    /// stops when the size runs past the file).
    async fn header(&mut self, off: u32) -> Result<Option<Header>, TablesError<F::Error>> {
        if off + HDR_LEN >= self.len {
            return Ok(None);
        }
        let mut h = [0u8; HDR_LEN as usize];
        self.files
            .read(FILE, off, &mut h)
            .await
            .map_err(TablesError::Files)?;
        let w = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let size = w(4);
        if off.checked_add(size).is_none_or(|end| end >= self.len) {
            return Ok(None);
        }
        let mut head = [0u8; 8];
        head.copy_from_slice(&h[24..32]);
        Ok(Some(Header {
            id: w(0),
            size,
            ver: [h[8], h[9], h[10], h[11]],
            aid: u16::from_le_bytes([h[12], h[13]]),
            head,
            content: off + HDR_LEN,
        }))
    }

    /// Calls `f` for each header in file order; stops when `f` returns
    /// `false`.
    ///
    /// # Errors
    /// [`TablesError::Files`].
    pub async fn walk(
        &mut self,
        mut f: impl FnMut(&Header) -> bool,
    ) -> Result<(), TablesError<F::Error>> {
        let mut off = 0;
        while let Some(h) = self.header(off).await? {
            if !f(&h) {
                break;
            }
            off = (h.content + h.size).next_multiple_of(ALIGN);
        }
        Ok(())
    }

    fn aid_ok(&self, h: &Header) -> bool {
        h.aid == 0 || h.aid == self.aid
    }

    /// `rtw89_build_phy_tbl_from_elm`: the first element `id` (for radios
    /// with `reg2.idx` = `path`) whose `aid` is 0 or the chip's.
    ///
    /// # Errors
    /// [`TablesError::Files`].
    pub async fn phy_table(
        &mut self,
        elm_id: u32,
        path: Option<u8>,
    ) -> Result<Option<Table>, TablesError<F::Error>> {
        let aid = self.aid;
        let mut found = None;
        self.walk(|h| {
            if h.id == elm_id && (h.aid == 0 || h.aid == aid) && path.is_none_or(|p| h.head[0] == p)
            {
                found = Some(Table {
                    file: FILE,
                    kind: Kind::Reg2,
                    elem: 8,
                    offset: h.content,
                    len: h.size / 8 * 8,
                });
                return false;
            }
            true
        })
        .await?;
        Ok(found)
    }

    /// `rtw89_build_txpwr_trk_tbl_from_elm`: row `row` (5 GHz: subband
    /// 0–2) of the tracking type `ty` (`RTW89_FW_TXPWR_TRK_TYPE_*`), 30
    /// bytes (`DELTA_SWINGIDX_SIZE`). `None` without the element or type.
    ///
    /// # Errors
    /// [`TablesError::Files`].
    pub async fn txpwr_trk(
        &mut self,
        ty: u32,
        row: u32,
    ) -> Result<Option<Table>, TablesError<F::Error>> {
        const ROW: u32 = 30;
        let aid = self.aid;
        let mut found = None;
        self.walk(|h| {
            if h.id == id::TXPWR_TRK && (h.aid == 0 || h.aid == aid) {
                found = Some(*h);
                return false;
            }
            true
        })
        .await?;
        let Some(h) = found else {
            return Ok(None);
        };
        let bitmap = u32::from_le_bytes([h.head[0], h.head[1], h.head[2], h.head[3]]);
        if ty >= 32 || bitmap & (1 << ty) == 0 {
            return Ok(None);
        }
        // 6 GHz types (0–3) have 4 rows, 5 GHz (4–7) 3, 2 GHz (8–15) 1.
        let rows = |t: u32| match t {
            0..=3 => 4,
            4..=7 => 3,
            _ => 1,
        };
        let before: u32 = (0..ty).filter(|t| bitmap & (1 << t) != 0).map(rows).sum();
        let at = (before + row) * ROW;
        if row >= rows(ty) || at + ROW > h.size {
            return Ok(None);
        }
        Ok(Some(Table {
            file: FILE,
            kind: Kind::Raw,
            elem: 1,
            offset: h.content + at,
            len: ROW,
        }))
    }

    /// `rtw89_fw_recognize_txpwr_from_elm` for `elm_id`: the last element
    /// of the chip's RFE type, else the default one (RFE 0).
    ///
    /// # Errors
    /// [`TablesError::Files`].
    pub async fn txpwr(
        &mut self,
        elm_id: u32,
        rfe_type: u8,
    ) -> Result<Option<Txpwr>, TablesError<F::Error>> {
        let mut conf: Option<Txpwr> = None;
        let mut hdrs = heapless::Vec::<Header, 48>::new();
        self.walk(|h| {
            if h.id == elm_id {
                let _ = hdrs.push(*h);
            }
            true
        })
        .await?;
        for h in hdrs.iter().filter(|h| self.aid_ok(h)) {
            let rfe = h.head[2];
            let take = rfe == rfe_type
                || (rfe == DFLT_RFE_TYPE && conf.is_none_or(|c| c.rfe_type == DFLT_RFE_TYPE));
            if take {
                conf = Some(Txpwr {
                    rfe_type: rfe,
                    ent_sz: h.head[3],
                    num_ents: u32::from_le_bytes([h.head[4], h.head[5], h.head[6], h.head[7]]),
                    table: Table {
                        file: FILE,
                        kind: Kind::Raw,
                        elem: 1,
                        offset: h.content,
                        len: h.size,
                    },
                });
            }
        }
        Ok(conf)
    }
}
