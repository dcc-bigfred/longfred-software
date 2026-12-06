//! BB / RF / power tables of the 8852B, read from `rtw8852b_tables.bin` in
//! the `LFAB` container (plan v1b D34): ~240 KB, never in flash or RAM. The
//! file is written by `tools/rtw89-tables/gen.py` from rtw89
//! `rtw8852b_table.c` / `rtw8852b_rfk_table.c`; its layout (array
//! dimensions, enum values) is in [`crate::tables_layout`].
//!
//! Format: `"LF89"`, version u16, count u16, `count` × 60-byte directory
//! entries (name 48 bytes, kind u16, element size u16, offset u32, length
//! u32), then the data. Entries are read in chunks of [`CHUNK`] bytes.

use longfred_80211::files::FirmwareFiles;

/// Name of the file in the container.
pub const FILE: &str = "rtw8852b_tables.bin";
const MAGIC: &[u8; 4] = b"LF89";
const VERSION: u16 = 2;
const DIR_LEN: usize = 60;
const NAME_LEN: usize = 48;
/// Bytes read per flash access.
pub const CHUNK: usize = 256;

/// Element kind of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `struct rtw89_reg2_def`: (addr, data).
    Reg2,
    /// `struct rtw89_reg5_def`: flag, path, addr, mask, data.
    Reg5,
    /// `struct rtw89_txpwr_byrate_cfg`.
    Byrate,
    /// `s8` / `u8` array in C layout.
    Raw,
}

/// One table of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    /// File of the container the table is in.
    pub file: &'static str,
    pub kind: Kind,
    pub elem: usize,
    pub offset: u32,
    pub len: u32,
}

impl Table {
    /// Raw bytes at `at`.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn read<F: FirmwareFiles>(
        &self,
        files: &mut F,
        at: u32,
        buf: &mut [u8],
    ) -> Result<(), TablesError<F::Error>> {
        let len = u32::try_from(buf.len()).map_err(|_| TablesError::Format)?;
        if at.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(TablesError::Format);
        }
        files
            .read(self.file, self.offset + at, buf)
            .await
            .map_err(TablesError::Files)
    }

    /// Element cursor.
    #[must_use]
    pub fn cursor(self) -> Cursor {
        Cursor {
            t: self,
            pos: 0,
            buf: [0; CHUNK],
            fill: 0,
            idx: 0,
        }
    }

    /// Number of elements.
    #[must_use]
    pub fn count(&self) -> usize {
        self.len as usize / self.elem.max(1)
    }
}

/// `struct rtw89_reg5_def` (RFK tables).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reg5 {
    /// `RTW89_RFK_F_*`.
    pub flag: u8,
    pub path: u8,
    pub addr: u32,
    pub mask: u32,
    pub data: u32,
}

/// `struct rtw89_txpwr_byrate_cfg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Byrate {
    pub band: u8,
    pub nss: u8,
    pub rs: u8,
    pub shf: u8,
    pub len: u8,
    pub data: u32,
}

/// Table file failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TablesError<E> {
    Files(E),
    /// No `rtw8852b_tables.bin` in the container.
    Missing,
    /// Bad magic / version / directory.
    Format,
    /// The named table is not in the file (older generator).
    NoTable(&'static str),
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The table file of a container.
pub struct Tables<'a, F> {
    files: &'a mut F,
    count: usize,
    size: u32,
}

impl<'a, F: FirmwareFiles> Tables<'a, F> {
    /// Check the header.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn open(files: &'a mut F) -> Result<Self, TablesError<F::Error>> {
        let size = files
            .size(FILE)
            .await
            .map_err(TablesError::Files)?
            .ok_or(TablesError::Missing)?;
        let mut h = [0u8; 8];
        if (size as usize) < h.len() {
            return Err(TablesError::Format);
        }
        files
            .read(FILE, 0, &mut h)
            .await
            .map_err(TablesError::Files)?;
        if &h[..4] != MAGIC || le16(&h, 4) != VERSION {
            return Err(TablesError::Format);
        }
        let count = usize::from(le16(&h, 6));
        if 8 + count * DIR_LEN > size as usize {
            return Err(TablesError::Format);
        }
        Ok(Self { files, count, size })
    }

    /// Directory entry of `name`.
    ///
    /// # Errors
    /// [`TablesError`]; [`TablesError::NoTable`] when absent.
    pub async fn find(&mut self, name: &'static str) -> Result<Table, TablesError<F::Error>> {
        let mut e = [0u8; DIR_LEN];
        for i in 0..self.count {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "checked against the file size"
            )]
            let at = (8 + i * DIR_LEN) as u32;
            self.files
                .read(FILE, at, &mut e)
                .await
                .map_err(TablesError::Files)?;
            let n = e[..NAME_LEN]
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(NAME_LEN);
            if &e[..n] != name.as_bytes() {
                continue;
            }
            let kind = match le16(&e, NAME_LEN) {
                1 => Kind::Reg2,
                2 => Kind::Reg5,
                3 => Kind::Byrate,
                4 => Kind::Raw,
                _ => return Err(TablesError::Format),
            };
            let t = Table {
                file: FILE,
                kind,
                elem: usize::from(le16(&e, NAME_LEN + 2)),
                offset: le32(&e, NAME_LEN + 4),
                len: le32(&e, NAME_LEN + 8),
            };
            if t.offset
                .checked_add(t.len)
                .is_none_or(|end| end > self.size)
            {
                return Err(TablesError::Format);
            }
            return Ok(t);
        }
        Err(TablesError::NoTable(name))
    }

    /// Raw bytes of `t` at `at`.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn read(
        &mut self,
        t: &Table,
        at: u32,
        buf: &mut [u8],
    ) -> Result<(), TablesError<F::Error>> {
        t.read(self.files, at, buf).await
    }

    /// The container files (for [`Cursor`]).
    pub fn files(&mut self) -> &mut F {
        self.files
    }
}

/// Reads the elements of one table in chunks.
pub struct Cursor {
    t: Table,
    pos: u32,
    buf: [u8; CHUNK],
    fill: usize,
    idx: usize,
}

impl Cursor {
    /// Next element's bytes (`t.elem` long).
    async fn next_raw<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
    ) -> Result<Option<&[u8]>, TablesError<F::Error>> {
        let elem = self.t.elem;
        if elem == 0 || elem > CHUNK {
            return Err(TablesError::Format);
        }
        if self.idx + elem > self.fill {
            let left = self.t.len - self.pos;
            if left < u32::try_from(elem).unwrap_or(u32::MAX) {
                return Ok(None);
            }
            let n = (left as usize).min(CHUNK / elem * elem);
            self.t.read(files, self.pos, &mut self.buf[..n]).await?;
            #[allow(clippy::cast_possible_truncation, reason = "n ≤ CHUNK")]
            {
                self.pos += n as u32;
            }
            self.fill = n;
            self.idx = 0;
        }
        let e = &self.buf[self.idx..self.idx + elem];
        self.idx += elem;
        Ok(Some(e))
    }

    /// Next `(addr, data)` of a [`Kind::Reg2`] table.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn next_reg2<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
    ) -> Result<Option<(u32, u32)>, TablesError<F::Error>> {
        if self.t.kind != Kind::Reg2 {
            return Err(TablesError::Format);
        }
        Ok(self
            .next_raw(files)
            .await?
            .map(|e| (le32(e, 0), le32(e, 4))))
    }

    /// Next entry of a [`Kind::Reg5`] table.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn next_reg5<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
    ) -> Result<Option<Reg5>, TablesError<F::Error>> {
        if self.t.kind != Kind::Reg5 {
            return Err(TablesError::Format);
        }
        Ok(self.next_raw(files).await?.map(|e| Reg5 {
            flag: e[0],
            path: e[1],
            addr: le32(e, 4),
            mask: le32(e, 8),
            data: le32(e, 12),
        }))
    }

    /// Next element of a [`Kind::Raw`] table read as records of
    /// `elem` bytes (firmware TX power entries).
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn next_entry<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
    ) -> Result<Option<&[u8]>, TablesError<F::Error>> {
        if self.t.kind != Kind::Raw {
            return Err(TablesError::Format);
        }
        self.next_raw(files).await
    }

    /// Next entry of a [`Kind::Byrate`] table.
    ///
    /// # Errors
    /// [`TablesError`].
    pub async fn next_byrate<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
    ) -> Result<Option<Byrate>, TablesError<F::Error>> {
        if self.t.kind != Kind::Byrate {
            return Err(TablesError::Format);
        }
        Ok(self.next_raw(files).await?.map(|e| Byrate {
            band: e[0],
            nss: e[1],
            rs: e[2],
            shf: e[3],
            len: e[4],
            data: le32(e, 8),
        }))
    }
}
