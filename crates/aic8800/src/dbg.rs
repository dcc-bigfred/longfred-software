//! `TASK_DBG` messages (memory access, application start) in the exact
//! parameter layout of the Linux `aic8800_fdrv` (`struct dbg_*_req`, sizes
//! checked with the C compiler: `dbg_mem_block_write_req` is always 520 bytes).

pub use crate::msg_ids::{
    DBG_MEM_BLOCK_WRITE_CFM, DBG_MEM_BLOCK_WRITE_REQ, DBG_MEM_MASK_WRITE_CFM,
    DBG_MEM_MASK_WRITE_REQ, DBG_MEM_READ_CFM, DBG_MEM_READ_REQ, DBG_MEM_WRITE_CFM,
    DBG_MEM_WRITE_REQ, DBG_START_APP_CFM, DBG_START_APP_REQ,
};

/// Largest `MEM_BLOCK_WRITE` payload (`memdata[512 / 4]`).
pub const BLOCK_MAX: usize = 512;
/// `sizeof(struct dbg_mem_block_write_req)`.
pub const BLOCK_WRITE_LEN: usize = 8 + BLOCK_MAX;

/// `HOST_START_APP_*` boot types (`lmac_msg.h`).
pub const BOOT_AUTO: u32 = 1;
pub const BOOT_CUSTOM: u32 = 2;
pub const BOOT_REBOOT: u32 = 3;
pub const BOOT_FNCALL: u32 = 4;
pub const BOOT_DUMMY: u32 = 5;

fn words<const N: usize>(w: [u32; N], out: &mut [u8]) -> Option<usize> {
    let out = out.get_mut(..4 * N)?;
    for (chunk, v) in out.chunks_exact_mut(4).zip(w) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
    Some(4 * N)
}

/// `dbg_mem_read_req {memaddr}`.
#[must_use]
pub fn mem_read(addr: u32, out: &mut [u8]) -> Option<usize> {
    words([addr], out)
}

/// `dbg_mem_write_req {memaddr, memdata}`.
#[must_use]
pub fn mem_write(addr: u32, data: u32, out: &mut [u8]) -> Option<usize> {
    words([addr, data], out)
}

/// `dbg_mem_mask_write_req {memaddr, memmask, memdata}`.
#[must_use]
pub fn mem_mask_write(addr: u32, mask: u32, data: u32, out: &mut [u8]) -> Option<usize> {
    words([addr, mask, data], out)
}

/// `dbg_start_app_req {bootaddr, boottype}`.
#[must_use]
pub fn start_app(addr: u32, boot_type: u32, out: &mut [u8]) -> Option<usize> {
    words([addr, boot_type], out)
}

/// `dbg_mem_block_write_req {memaddr, memsize, memdata[128]}`: always
/// [`BLOCK_WRITE_LEN`] bytes, data zero-padded (the driver zero-allocates the
/// whole struct).
#[must_use]
pub fn mem_block_write(addr: u32, data: &[u8], out: &mut [u8]) -> Option<usize> {
    if data.len() > BLOCK_MAX {
        return None;
    }
    let size = u32::try_from(data.len()).ok()?;
    let out = out.get_mut(..BLOCK_WRITE_LEN)?;
    out.fill(0);
    out[0..4].copy_from_slice(&addr.to_le_bytes());
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out[8..8 + data.len()].copy_from_slice(data);
    Some(BLOCK_WRITE_LEN)
}

/// `dbg_mem_read_cfm {memaddr, memdata}`.
#[must_use]
pub fn parse_mem_read_cfm(params: &[u8]) -> Option<(u32, u32)> {
    let w = |i: usize| -> Option<u32> {
        Some(u32::from_le_bytes(params.get(i..i + 4)?.try_into().ok()?))
    };
    Some((w(0)?, w(4)?))
}

/// First word of a `*_CFM` (status; 0 = OK).
#[must_use]
pub fn parse_status(params: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(params.get(..4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_driver_enum() {
        assert_eq!(DBG_MEM_READ_REQ, 0x400);
        assert_eq!(DBG_MEM_BLOCK_WRITE_REQ, 0x40B);
        assert_eq!(DBG_START_APP_REQ, 0x40D);
        assert_eq!(DBG_MEM_MASK_WRITE_REQ, 0x411);
    }

    #[test]
    fn block_write_is_fixed_size() {
        let mut out = [0xEEu8; 600];
        let n = mem_block_write(0x18_0000, &[1, 2, 3, 4, 5], &mut out);
        assert_eq!(n, Some(520));
        assert_eq!(&out[..13], &[0, 0, 0x18, 0, 5, 0, 0, 0, 1, 2, 3, 4, 5]);
        assert!(out[13..520].iter().all(|&b| b == 0));
        assert!(mem_block_write(0, &[0; BLOCK_MAX + 1], &mut out).is_none());
    }

    #[test]
    fn read_confirm() {
        let mut p = [0u8; 8];
        p[..4].copy_from_slice(&0x4050_0000u32.to_le_bytes());
        p[4..].copy_from_slice(&0x0003_0012u32.to_le_bytes());
        assert_eq!(parse_mem_read_cfm(&p), Some((0x4050_0000, 0x0003_0012)));
        assert_eq!(parse_mem_read_cfm(&p[..6]), None);
    }
}
