//! Transport and firmware-file abstractions used by the bring-up sequence.

use crate::dbg;
use crate::frame::task;

/// Message exchange with the dongle (USB host side implements it with
/// [`crate::frame::encode_cmd`] on the message bulk-OUT endpoint and
/// [`crate::frame::RxSplit`] on the message bulk-IN endpoint).
#[allow(async_fn_in_trait)]
pub trait Dongle {
    type Error: core::fmt::Debug;

    /// Send message `id` to firmware task `dest` with `params`, wait for the
    /// message `cfm` and copy its parameters into `out`. Returns their length.
    /// The driver waits 4000 ms (`RWNX_80211_CMD_TIMEOUT_MS`).
    async fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, Self::Error>;
}

/// Files of the `LFAB` container (or any other store).
#[allow(async_fn_in_trait)]
pub trait FirmwareFiles {
    type Error: core::fmt::Debug;

    /// Size of `name`, `None` when absent.
    async fn size(&mut self, name: &str) -> Result<Option<u32>, Self::Error>;

    /// Read `buf.len()` bytes of `name` at `offset`.
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), Self::Error>;
}

/// Bring-up failure.
#[derive(Debug, PartialEq, Eq)]
pub enum BootError<D, F> {
    Dongle(D),
    Files(F),
    /// A required firmware file is not in the container.
    MissingFile(&'static str),
    /// Confirmation shorter than its struct.
    BadConfirm(u16),
    /// Chip revision without a port (DC/DW U01, `chip_sub_id == 0`).
    UnsupportedRevision(u8),
}

pub type BootResult<T, D, F> =
    Result<T, BootError<<D as Dongle>::Error, <F as FirmwareFiles>::Error>>;

/// Memory/boot helpers over a [`Dongle`].
pub struct Dbg<'a, D> {
    pub dongle: &'a mut D,
}

impl<D: Dongle> Dbg<'_, D> {
    async fn call<E>(
        &mut self,
        id: u16,
        dest: u16,
        p: &[u8],
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, BootError<D::Error, E>> {
        self.dongle
            .request(id, dest, p, cfm, out)
            .await
            .map_err(BootError::Dongle)
    }

    pub async fn mem_read<E>(&mut self, addr: u32) -> Result<u32, BootError<D::Error, E>> {
        let mut p = [0u8; 4];
        let _ = dbg::mem_read(addr, &mut p);
        let mut out = [0u8; 8];
        let n = self
            .call(
                dbg::DBG_MEM_READ_REQ,
                task::DBG,
                &p,
                dbg::DBG_MEM_READ_CFM,
                &mut out,
            )
            .await?;
        dbg::parse_mem_read_cfm(&out[..n])
            .map(|(_, v)| v)
            .ok_or(BootError::BadConfirm(dbg::DBG_MEM_READ_CFM))
    }

    pub async fn mem_write<E>(
        &mut self,
        addr: u32,
        data: u32,
    ) -> Result<(), BootError<D::Error, E>> {
        let mut p = [0u8; 8];
        let _ = dbg::mem_write(addr, data, &mut p);
        self.call(
            dbg::DBG_MEM_WRITE_REQ,
            task::DBG,
            &p,
            dbg::DBG_MEM_WRITE_CFM,
            &mut [0u8; 8],
        )
        .await
        .map(|_| ())
    }

    pub async fn mask_write<E>(
        &mut self,
        addr: u32,
        mask: u32,
        data: u32,
    ) -> Result<(), BootError<D::Error, E>> {
        let mut p = [0u8; 12];
        let _ = dbg::mem_mask_write(addr, mask, data, &mut p);
        self.call(
            dbg::DBG_MEM_MASK_WRITE_REQ,
            task::DBG,
            &p,
            dbg::DBG_MEM_MASK_WRITE_CFM,
            &mut [0u8; 8],
        )
        .await
        .map(|_| ())
    }

    /// One `MEM_BLOCK_WRITE` (≤ 512 bytes).
    pub async fn block_write<E>(
        &mut self,
        addr: u32,
        data: &[u8],
    ) -> Result<(), BootError<D::Error, E>> {
        let mut p = [0u8; dbg::BLOCK_WRITE_LEN];
        let n = dbg::mem_block_write(addr, data, &mut p)
            .ok_or(BootError::BadConfirm(dbg::DBG_MEM_BLOCK_WRITE_REQ))?;
        self.call(
            dbg::DBG_MEM_BLOCK_WRITE_REQ,
            task::DBG,
            &p[..n],
            dbg::DBG_MEM_BLOCK_WRITE_CFM,
            &mut [0u8; 8],
        )
        .await
        .map(|_| ())
    }

    /// Words written as consecutive 512-byte blocks (driver loops in
    /// `aicwf_patch_config_8800dc`).
    pub async fn block_write_words<E>(
        &mut self,
        addr: u32,
        words: &[u32],
    ) -> Result<(), BootError<D::Error, E>> {
        let mut at = addr;
        for chunk in words.chunks(dbg::BLOCK_MAX / 4) {
            let mut b = [0u8; dbg::BLOCK_MAX];
            for (d, w) in b.chunks_exact_mut(4).zip(chunk) {
                d.copy_from_slice(&w.to_le_bytes());
            }
            let n = chunk.len() * 4;
            self.block_write(at, &b[..n]).await?;
            at = at.wrapping_add(u32::try_from(n).unwrap_or(0));
        }
        Ok(())
    }

    pub async fn start_app<E>(
        &mut self,
        addr: u32,
        boot_type: u32,
    ) -> Result<(), BootError<D::Error, E>> {
        let mut p = [0u8; 8];
        let _ = dbg::start_app(addr, boot_type, &mut p);
        self.call(
            dbg::DBG_START_APP_REQ,
            task::DBG,
            &p,
            dbg::DBG_START_APP_CFM,
            &mut [0u8; 8],
        )
        .await
        .map(|_| ())
    }

    /// `rwnx_plat_bin_fw_upload_2`: the whole file at `addr`, 512-byte blocks.
    pub async fn upload<F: FirmwareFiles>(
        &mut self,
        files: &mut F,
        name: &'static str,
        addr: u32,
    ) -> Result<(), BootError<D::Error, F::Error>> {
        let size = files
            .size(name)
            .await
            .map_err(BootError::Files)?
            .ok_or(BootError::MissingFile(name))?;
        let mut off = 0u32;
        let mut buf = [0u8; dbg::BLOCK_MAX];
        while off < size {
            let n = usize::try_from((size - off).min(512)).unwrap_or(512);
            files
                .read(name, off, &mut buf[..n])
                .await
                .map_err(BootError::Files)?;
            self.block_write(addr + off, &buf[..n]).await?;
            off += u32::try_from(n).unwrap_or(512);
        }
        Ok(())
    }
}
