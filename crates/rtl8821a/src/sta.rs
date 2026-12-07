//! Station port of the 8821A MAC (rtw88 `mac80211.c`
//! `rtw_ops_add_interface` / `bss_info_changed` / `configure_filter`,
//! `main.c` `rtw_vif_port_config`, port 0): own address, BSSID, network
//! type, AID, beacon function, receive filter (`REG_RCR`).

use crate::hci::RegIo;

const REG_CR: u16 = 0x0100;
const REG_BCN_CTRL: u16 = 0x0550;
const REG_RCR: u16 = 0x0608;
const REG_MACID: u16 = 0x0610;
const REG_BSSID: u16 = 0x0618;
const REG_AID: u16 = 0x06A8;
/// Port 0 network type in `REG_CR`.
const NET_TYPE_MASK: u32 = 0x3_0000;
const BIT_EN_BCN_FUNCTION: u8 = 1 << 3;

/// `RTW_NET_NO_LINK`, `RTW_NET_MGD_LINKED`.
const NET_NO_LINK: u32 = 0;
const NET_MGD_LINKED: u32 = 2;

/// HT / VHT capabilities of the 8821A station (`rtw_init_ht_cap`,
/// `rtw_init_vht_cap`): HT SGI 20/40, 20/40 MHz, DSSS/CCK in 40, RX STBC 1,
/// A-MPDU 64 KiB with 16 µs density, MCS 0–7; VHT SGI 80, RX STBC 1, +HTC,
/// A-MPDU exponent 7, MCS 0–9. Deviations for the MCU: A-MSDU 3839 and VHT
/// MPDU 3895 bytes (one frame per 4 KiB bulk-IN buffer, rtw88: 7935 /
/// 11454), no beamformee (sounding feedback not ported).
pub const PHY_CAPS: longfred_80211::phy::PhyCaps = longfred_80211::phy::PhyCaps {
    ht_cap: 1 << 1 | 1 << 5 | 1 << 6 | 1 << 8 | 1 << 12,
    ampdu: 3 | 7 << 2,
    ht_mcs: 0xFF,
    ht_mcs2: 0,
    ht_highest: 150,
    vht_cap: Some(1 << 5 | 1 << 8 | 1 << 22 | 7 << 23),
    vht_map: 0xFFFE,
    vht_highest: 390,
};

/// `mac_id` of the station interface (first one acquired).
pub const MAC_ID: u8 = 0;

const BIT_APP_FCS: u32 = 1 << 31;
const BIT_APP_MIC: u32 = 1 << 30;
const BIT_APP_ICV: u32 = 1 << 29;
const BIT_APP_PHYSTS: u32 = 1 << 28;
const BIT_VHT_DACK: u32 = 1 << 26;
const BIT_PKTCTL_DLEN: u32 = 1 << 20;
const BIT_HTC_LOC_CTRL: u32 = 1 << 14;
const BIT_CBSSID_BCN: u32 = 1 << 7;
const BIT_CBSSID_DATA: u32 = 1 << 6;
const BIT_AB: u32 = 1 << 3;
const BIT_AM: u32 = 1 << 2;
const BIT_APM: u32 = 1 << 1;

/// Default receive filter (`rtw_core_init` `hal.rcr` + `BIT_VHT_DACK`)
/// with beacons of other BSSs dropped (no `FIF_BCN_PRBRESP_PROMISC`).
pub const RCR_STATION: u32 = BIT_APP_FCS
    | BIT_APP_MIC
    | BIT_APP_ICV
    | BIT_PKTCTL_DLEN
    | BIT_HTC_LOC_CTRL
    | BIT_APP_PHYSTS
    | BIT_AB
    | BIT_AM
    | BIT_APM
    | BIT_VHT_DACK
    | BIT_CBSSID_BCN;
/// While scanning (`FIF_BCN_PRBRESP_PROMISC`): all beacons and data.
pub const RCR_SCAN: u32 = RCR_STATION & !(BIT_CBSSID_BCN | BIT_CBSSID_DATA);

async fn write_addr<I: RegIo>(io: &mut I, at: u16, a: &[u8; 6]) -> Result<(), I::Error> {
    for (i, &b) in (0u16..).zip(a) {
        io.write8(at + i, b).await?;
    }
    Ok(())
}

/// Station interface up (`add_interface`): own address, no link, beacon
/// function, receive filter.
///
/// # Errors
/// I/O error.
pub async fn port_init<I: RegIo>(io: &mut I, mac: &[u8; 6]) -> Result<(), I::Error> {
    write_addr(io, REG_MACID, mac).await?;
    io.write32_mask(REG_CR, NET_TYPE_MASK, NET_NO_LINK).await?;
    io.write8(REG_BCN_CTRL, BIT_EN_BCN_FUNCTION).await?;
    io.write32(REG_RCR, RCR_STATION).await
}

/// Scan filter on / off.
///
/// # Errors
/// I/O error.
pub async fn scan_filter<I: RegIo>(io: &mut I, on: bool) -> Result<(), I::Error> {
    io.write32(REG_RCR, if on { RCR_SCAN } else { RCR_STATION })
        .await
}

/// `BSS_CHANGED_BSSID` (zero = none).
///
/// # Errors
/// I/O error.
pub async fn set_bssid<I: RegIo>(io: &mut I, bssid: &[u8; 6]) -> Result<(), I::Error> {
    write_addr(io, REG_BSSID, bssid).await
}

/// `BSS_CHANGED_ASSOC` (`rtw_vif_assoc_changed`): network type and AID.
///
/// # Errors
/// I/O error.
pub async fn set_assoc<I: RegIo>(io: &mut I, aid: Option<u16>) -> Result<(), I::Error> {
    let (ty, aid) = match aid {
        Some(a) => (NET_MGD_LINKED, u32::from(a)),
        None => (NET_NO_LINK, 0),
    };
    io.write32_mask(REG_CR, NET_TYPE_MASK, ty).await?;
    io.write32_mask(REG_AID, 0x7FF, aid).await
}

const REG_TCR: u16 = 0x0604;
const BIT_TCR_UPDATE_HGQMD: u32 = 1 << 4;
const REG_ATIMWND: u16 = 0x055A;
const ATIMWND_AP: u16 = 0x0A;
const BIT_DIS_TSF_UDT: u8 = 1 << 4;
const NET_AP: u32 = 3;
const REG_DWBCN0_CTRL: u16 = 0x0208;
const BIT_BCN_VALID: u32 = 1 << 16;
const REG_FIFOPAGE_CTRL_2: u16 = 0x0204;
const BIT_BCN_VALID_V1: u16 = 1 << 15;
const REG_FWHW_TXQ_CTRL: u16 = 0x0420;
const BIT_EN_BCNQ_DL: u32 = 1 << 22;
/// `BIT_ENSWBCN` (bit 8 of `REG_CR`) in its second byte.
const ENSWBCN_CR1: u8 = 1;

/// AP port (`add_interface` AP + `start_ap`): BSSID = own address,
/// network type AP, beacon function with TSF updates off, high-queue
/// update, ATIM window.
///
/// # Errors
/// I/O error.
pub async fn ap_port<I: RegIo>(io: &mut I, mac: &[u8; 6]) -> Result<(), I::Error> {
    write_addr(io, REG_MACID, mac).await?;
    write_addr(io, REG_BSSID, mac).await?;
    io.write32_mask(REG_CR, NET_TYPE_MASK, NET_AP).await?;
    io.write8(REG_BCN_CTRL, BIT_EN_BCN_FUNCTION | BIT_DIS_TSF_UDT)
        .await?;
    let tcr = io.read32(REG_TCR).await?;
    io.write32(REG_TCR, tcr | BIT_TCR_UPDATE_HGQMD).await?;
    io.write16(REG_ATIMWND, ATIMWND_AP).await
}

/// First half of `rtw_fw_write_data_rsvd_page` (8051 firmware): returns
/// `(BCN_CTRL, CR+1)` to restore after the beacon went through the beacon
/// queue.
///
/// # Errors
/// I/O error.
pub async fn beacon_download_begin<I: RegIo>(io: &mut I) -> Result<(u8, u8), I::Error> {
    let bcn = io.read8(REG_BCN_CTRL).await?;
    let v = io.read32(REG_DWBCN0_CTRL).await?;
    io.write32(REG_DWBCN0_CTRL, v | BIT_BCN_VALID).await?;
    let cr1 = io.read8(REG_CR + 1).await?;
    io.write8(REG_CR + 1, cr1 | ENSWBCN_CR1).await?;
    io.write8(REG_BCN_CTRL, (bcn & !BIT_EN_BCN_FUNCTION) | BIT_DIS_TSF_UDT)
        .await?;
    Ok((bcn, cr1))
}

/// Second half: wait for `BCN_VALID`, restore and, for a beacon (`bcnq`),
/// enable the beacon queue (`BSS_CHANGED_BEACON_ENABLED`). `boundary` =
/// reserved page boundary. Returns whether the hardware took the download.
///
/// # Errors
/// I/O error.
pub async fn beacon_download_end<I: RegIo>(
    io: &mut I,
    saved: (u8, u8),
    boundary: u16,
    bcnq: bool,
) -> Result<bool, I::Error> {
    let mut ok = false;
    for _ in 0..100 {
        if io.read32(REG_DWBCN0_CTRL).await? & BIT_BCN_VALID != 0 {
            ok = true;
            break;
        }
        io.delay_us(100).await;
    }
    io.write16(REG_FIFOPAGE_CTRL_2, boundary | BIT_BCN_VALID_V1)
        .await?;
    io.write8(REG_BCN_CTRL, saved.0).await?;
    io.write8(REG_CR + 1, saved.1).await?;
    if bcnq {
        let q = io.read32(REG_FWHW_TXQ_CTRL).await?;
        io.write32(REG_FWHW_TXQ_CTRL, q | BIT_EN_BCNQ_DL).await?;
    }
    Ok(ok)
}
