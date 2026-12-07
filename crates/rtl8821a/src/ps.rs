//! Leisure power save of the station (rtw88 `ps.c`, `fw.c`): the firmware
//! sleeps between beacons (`H2C_SET_PWR_MODE`) and wakes the AP with the
//! `PS-Poll` / `Null` / `QoS Null` templates in the reserved pages
//! (`rtw_add_rsvd_page_sta`, downloaded on association).
//!
//! USB: no deep mode (`rtw_usb_deep_ps` / `link_ps` do nothing), so LPS is
//! the H2C alone. The runtime enters it from the 2 s watchdog when the link
//! is quiet (`RTW_LPS_THRESHOLD`) and power save is allowed, leaves it at
//! every watchdog round (`rtw_watch_dog_work`) and before any command.

use crate::hci::RegIo;
use crate::trx::{self, TX_DESC_LEN, TxInfo};

/// `chip->page_size` of the 8821A.
pub const PAGE_SIZE: usize = 256;
/// The first page carries the download's own TX descriptor.
const PAGE_MARGIN: usize = PAGE_SIZE - TX_DESC_LEN;

/// Reserved page of each template (page 0 = `RSVD_DUMMY`).
pub const PAGE_PS_POLL: u8 = 1;
pub const PAGE_QOS_NULL: u8 = 2;
pub const PAGE_NULL: u8 = 3;

/// Frames per watchdog period (TX or RX) that keep the station awake.
pub const LPS_THRESHOLD: u32 = 50;

const REG_TCR: u16 = 0x0604;
const BIT_PWRMGT_HWDATA_EN: u32 = 1 << 7;

/// Reserved-page download after the first TX descriptor
/// (`rtw_build_rsvd_page`): a 1-byte dummy, then `PS-Poll`, `QoS Null` and `Null`,
/// each with its descriptor at the start of its page
/// (`rtw_tx_rsvd_page_pkt_info_update`). Returns the length (`out` ≥ 800).
#[must_use]
pub fn sta_rsvd_pages(mac: &[u8; 6], bssid: &[u8; 6], aid: u16, g5: bool, out: &mut [u8]) -> usize {
    out[0] = 0;
    // ieee80211_pspoll_get: AID with the two top bits in the duration field.
    let mut ps_poll = [0u8; 16];
    ps_poll[0] = 0xA4;
    ps_poll[2..4].copy_from_slice(&(aid | 0xC000).to_le_bytes());
    ps_poll[4..10].copy_from_slice(bssid);
    ps_poll[10..16].copy_from_slice(mac);
    // ieee80211_nullfunc_get: To-DS (QoS Null: TID 7).
    let mut null = [0u8; 26];
    null[0] = 0x48;
    null[1] = 0x01;
    null[4..10].copy_from_slice(bssid);
    null[10..16].copy_from_slice(mac);
    null[16..22].copy_from_slice(bssid);
    let mut qos_null = null;
    qos_null[0] = 0xC8;
    qos_null[24] = 7;
    let base = TxInfo::mgmt(0, g5);
    let pages: [(u8, &[u8], TxInfo); 3] = [
        (
            PAGE_PS_POLL,
            &ps_poll,
            TxInfo {
                dis_qselseq: false,
                en_hwseq: false,
                nav_use_hdr: true,
                ..base
            },
        ),
        (
            PAGE_QOS_NULL,
            &qos_null,
            TxInfo {
                bt_null: true,
                ..base
            },
        ),
        (PAGE_NULL, &null[..24], base),
    ];
    let mut end = 1;
    for (page, frame, info) in pages {
        let at = PAGE_MARGIN + PAGE_SIZE * usize::from(page - 1);
        let mut d = [0u8; TX_DESC_LEN];
        trx::fill_tx_desc(&info, u16::try_from(frame.len()).unwrap_or(0), &mut d);
        out[at..at + TX_DESC_LEN].copy_from_slice(&d);
        out[at + TX_DESC_LEN..at + TX_DESC_LEN + frame.len()].copy_from_slice(frame);
        end = at + TX_DESC_LEN + frame.len();
    }
    end
}

/// After `SET_PWR_MODE` (active): the firmware tells the AP with a Null
/// frame and then restores `REG_TCR`; up to 5 × 20 ms, else clear the
/// power-management bit ourselves (`rtw_fw_leave_lps_check`, register
/// variant). Returns whether the firmware did it.
///
/// # Errors
/// I/O error.
pub async fn leave_check<I: RegIo>(io: &mut I) -> Result<bool, I::Error> {
    for _ in 0..5 {
        if io.read32(REG_TCR).await? & BIT_PWRMGT_HWDATA_EN == 0 {
            return Ok(true);
        }
        io.delay_us(20_000).await;
    }
    let v = io.read32(REG_TCR).await?;
    io.write32(REG_TCR, v & !BIT_PWRMGT_HWDATA_EN).await?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_on_their_pages() {
        let mac = [2, 0, 0, 0, 0, 1];
        let bssid = [2, 0, 0, 0, 0, 0xAA];
        let mut out = [0u8; 1024];
        let n = sta_rsvd_pages(&mac, &bssid, 5, false, &mut out);
        // Page p starts at 216 + 256·(p − 1) after the download descriptor.
        let at = |p: usize| PAGE_MARGIN + PAGE_SIZE * (p - 1);
        let pp = &out[at(1)..];
        assert_eq!(u16::from_le_bytes([pp[0], pp[1]]), 16, "packet size");
        assert_eq!((pp[5] & 0x1F), 0x12, "qsel MGMT");
        assert_eq!(pp[13] & 0x80, 0x80, "NAVUSEHDR");
        assert_eq!(&pp[40..44], &[0xA4, 0, 5, 0xC0]);
        let q = &out[at(2)..];
        assert_eq!(q[10] & 0x80, 0x80, "BT_NULL");
        assert_eq!((q[40], q[41], q[64]), (0xC8, 0x01, 7));
        let z = &out[at(3)..];
        assert_eq!(u16::from_le_bytes([z[0], z[1]]), 24);
        assert_eq!(&z[40..42], &[0x48, 0x01]);
        assert_eq!(&z[44..50], &bssid);
        assert_eq!(n, at(3) + 40 + 24);
    }
}
