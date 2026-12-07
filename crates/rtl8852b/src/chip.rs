//! The whole start of the 8852B after the probe (rtw89 `core.c`
//! `rtw89_core_start` for USB): power on with the eFuse facts, DMAC for the
//! download, firmware, MAC initialisation, BB / RF reset, BB / RF / NCTL
//! tables, `rtw89_phy_dm_init` (BB HW set-up, start calibrations, TX power
//! reference, trims, RX / TX paths), PPDU status, RTS threshold; then the
//! channel operations of `rtw89_set_channel` and `rtw8852b_rfk_channel`.
//!
//! [`track`] is the BB part of `rtw89_track_work` (every 2 s). BT
//! coexistence: [`crate::btc`] (Wi-Fi-only state at start).

use longfred_80211::files::FirmwareFiles;

use crate::bb::{self, BbGain, EfuseGain, Subband};
use crate::btc::{self, BtcError};
use crate::channel::{self, Chan, ChanError};
use crate::dm::{self, Dm, DmError};
use crate::dmac::{self, DmacError};
use crate::dpk::{self, Dpk};
use crate::fwdl::{self, FwdlError, H2cOut};
use crate::fwhdr::FileImage;
use crate::h2c::H2c;
use crate::h2creg::RegMsg;
use crate::hci::RegIo;
use crate::iqk::{self, Iqk, IqkError};
use crate::mac_init::{self, MacError};
use crate::mfw;
use crate::phy_init::{self, Config, PhyError, Sources};
use crate::power::{self, PowerError};
use crate::probe::ChipInfo;
use crate::rfk::{self, RfkError, RfkState};
use crate::role::{self, RoleError, Vif};
use crate::tssi::{self, Tssi};
use crate::txpwr::{self, TxPower};

/// `hal->aid` matched against the firmware elements: rtw89 reads it from
/// the crystal SI only on BE chips (`rtw89_read_chip_ver`), so on the AX
/// 8852B it stays 0.
const AID: u16 = 0;

/// TX power regulation (`rtw89_regd_get`): ETSI for the EU countries the
/// product is sold in [DO WERYFIKACJI: the eFuse country code and the
/// `REGD` element are not consulted].
const REGD: u8 = txpwr::REGD_ETSI;

/// Start failure, by stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError<E, T, O> {
    Io(E),
    Power(PowerError<E>),
    Dmac(DmacError<E>),
    Fwdl(FwdlError<E, O>),
    Mac(MacError<E, O>),
    Phy(PhyError<E, T, O>),
    Rfk(RfkError<E, T>),
    Chan(ChanError<E>),
    Iqk(IqkError<E>),
    Dm(DmError<E>),
    Btc(BtcError<E, O>),
    Role(RoleError<E, O>),
    Ps(crate::ps::PsError<E, O>),
    /// `rtw8852b_fw_ce_cv<N>.bin` is not in the container.
    NoFirmware,
}

type R<T, I, F, O> =
    Result<T, StartError<<I as RegIo>::Error, <F as FirmwareFiles>::Error, <O as H2cOut>::Error>>;

/// The radio once started.
#[derive(Debug)]
pub struct Radio {
    pub info: ChipInfo,
    pub efuse_gain: EfuseGain,
    pub bb_gain: BbGain,
    pub sources: Sources,
    pub rfk: RfkState,
    pub iqk: Iqk,
    pub tssi: Tssi,
    pub dpk: Dpk,
    pub txpwr: TxPower,
    pub dm: Dm,
    /// The interface (`add_interface`): station from [`add_station`], AP
    /// after [`crate::ap::start`].
    pub vif: Vif,
    pub h2c: H2c,
    pub reg: RegMsg,
    /// Channel set last.
    pub chan: Option<Chan>,
}

impl Radio {
    fn rfe_cv(&self) -> (u8, u8) {
        (self.info.efuse.rfe_type, self.info.version.cv)
    }
}

/// `rtw89_core_start` up to the first channel. `rx_buf_4k`: bulk-IN
/// buffer of the board in 4 KiB (USB RX aggregation).
///
/// # Errors
/// [`StartError`].
#[allow(clippy::too_many_lines, reason = "the sequence of rtw89_core_start")]
pub async fn start<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    files: &mut F,
    info: ChipInfo,
    rx_buf_4k: u8,
) -> R<Radio, I, F, O> {
    let cv = info.version.cv;
    let rfe = info.efuse.rfe_type;
    // rtw89_mac_preinit: power on with the eFuse facts
    power::power_on(io, &info.efuse.power_cfg(cv))
        .await
        .map_err(StartError::Power)?;
    // rtw89_mac_partial_init: DMAC, firmware
    dmac::pre_init_for_fwdl(io)
        .await
        .map_err(StartError::Dmac)?;
    {
        let name = mfw::ce_file_name(cv);
        let mut image = FileImage::open(files, name.as_str())
            .await
            .map_err(|e| StartError::Fwdl(FwdlError::Image(e)))?
            .ok_or(StartError::NoFirmware)?;
        fwdl::download(io, out, &mut image, false)
            .await
            .map_err(StartError::Fwdl)?;
    }
    // rest of rtw89_mac_init
    let mut h2c = H2c::new();
    mac_init::init_after_fwdl(io, out, &mut h2c, rx_buf_4k)
        .await
        .map_err(StartError::Mac)?;
    // rtw89_chip_reset_bb_rf
    mac_init::disable_bb_rf(io)
        .await
        .map_err(StartError::Power)?;
    mac_init::enable_bb_rf(io)
        .await
        .map_err(StartError::Power)?;
    // rtw89_phy_init_bb_reg
    let sources = phy_init::source(files, AID)
        .await
        .map_err(|e| StartError::Phy(PhyError::Tables(e)))?;
    phy_init::init_reg::<I, F, O>(io, files, sources.bb, rfe, cv, Config::Bb)
        .await
        .map_err(StartError::Phy)?;
    bb::init_txpwr_unit(io).await.map_err(StartError::Io)?;
    let bb_gain = bb::load_bb_gain::<F, I, O>(files, sources.bb_gain, rfe, cv)
        .await
        .map_err(StartError::Phy)?;
    bb::bb_reset(io).await.map_err(StartError::Io)?;
    // rtw89_phy_init_rf_reg (with the firmware pages)
    phy_init::init_rf(io, files, out, &mut h2c, &sources, rfe, cv)
        .await
        .map_err(StartError::Phy)?;
    // rtw89_btc_ntfy_init (Wi-Fi only)
    // awaited through `dyn Future`: kept out of this state machine (−1.3
    // KiB flash, same RAM; a helper `async fn` for it costs 2.5 KiB RAM)
    {
        let f = core::pin::pin!(btc::init(io, out, &mut h2c, rfe, cv));
        let f: core::pin::Pin<&mut dyn core::future::Future<Output = _>> = f;
        f.await.map_err(StartError::Btc)?;
    }
    // rtw89_phy_dm_init
    let mut dm = dm::stat_init(io).await.map_err(StartError::Dm)?;
    let mut efuse_gain = EfuseGain::from_efuse(&info.efuse);
    bb::bb_sethw(io, &mut efuse_gain)
        .await
        .map_err(StartError::Io)?;
    dm::init(io, &mut dm, info.efuse.xtal_cap, cv)
        .await
        .map_err(StartError::Dm)?;
    phy_init::init_nctl::<I, F, O>(io, files, &sources, rfe, cv)
        .await
        .map_err(StartError::Phy)?;
    let mut reg = RegMsg::new();
    let rfk_state = rfk::init(io, files, &mut reg)
        .await
        .map_err(StartError::Rfk)?;
    bb::set_txpwr_ctrl(io).await.map_err(StartError::Io)?;
    bb::power_trim(io, &info.efuse)
        .await
        .map_err(StartError::Io)?
        .map_err(|_| StartError::Rfk(RfkError::Rf))?;
    bb::cfg_txrx_path(io, &efuse_gain, Subband::Ch2G)
        .await
        .map_err(StartError::Io)?;
    // PPDU status on, RTS threshold
    channel::ppdu_status(io, true)
        .await
        .map_err(StartError::Io)?;
    mac_init::rts_threshold(io).await.map_err(StartError::Io)?;
    // rtw89_load_rfe_data_from_fw / rfe_parms: TX power tables
    let txpwr = txpwr::load(files, AID, rfe, REGD)
        .await
        .map_err(|e| StartError::Phy(PhyError::Tables(e)))?;
    let tssi = Tssi::from_efuse(&info.efuse);
    let dpk = Dpk {
        gs: rfk_state.dpk_gs,
        ..Dpk::default()
    };
    let vif = Vif::station(info.efuse.mac, info.phycap.ntx_path());
    Ok(Radio {
        info,
        efuse_gain,
        bb_gain,
        sources,
        rfk: rfk_state,
        iqk: Iqk::default(),
        tssi,
        dpk,
        txpwr,
        dm,
        vif,
        h2c,
        reg,
        chan: None,
    })
}

/// `rtw89_set_channel` (2.4 GHz): MAC / BB / RF, then on the first channel
/// (`rtw8852b_rfk_band_changed`) TSSI with the stored alignment.
///
/// # Errors
/// [`StartError`].
pub async fn set_channel<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    r: &mut Radio,
    c: Chan,
) -> R<(), I, F, O> {
    channel::set_channel(io, &mut r.reg, &c, &r.bb_gain, &r.efuse_gain, &r.txpwr)
        .await
        .map_err(StartError::Chan)?;
    if r.chan.is_none() {
        tssi::tssi_scan(io, files, AID, c.primary, &mut r.tssi)
            .await
            .map_err(StartError::Rfk)?;
    }
    r.chan = Some(c);
    Ok(())
}

/// `rtw8852b_rfk_channel` before associating on the current channel: RX
/// DCK, IQK, TSSI with test frames, DPK.
///
/// # Errors
/// [`StartError`].
pub async fn rfk_channel<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    r: &mut Radio,
) -> R<(), I, F, O> {
    let Some(c) = r.chan else {
        return Ok(());
    };
    let (_, cv) = r.rfe_cv();
    rfk::rx_dck::<I, F>(io, &mut r.reg, r.tssi.mode)
        .await
        .map_err(StartError::Rfk)?;
    iqk::iqk(io, &mut r.reg, &c, &mut r.iqk)
        .await
        .map_err(StartError::Iqk)?;
    tssi::tssi(
        io,
        files,
        &mut r.reg,
        AID,
        c.primary,
        &r.efuse_gain,
        &mut r.tssi,
    )
    .await
    .map_err(StartError::Rfk)?;
    dpk::dpk(io, files, &mut r.reg, &c, r.tssi.mode, cv, &mut r.dpk)
        .await
        .map_err(StartError::Rfk)?;
    Ok(())
}

/// `rtw89_track_work` (BB / RF part), every 2 s: thermal, environment
/// monitor, DIG, DPK tracking, CFO, EDCCA. `linked`: associated;
/// `rssi_min`: average RSSI of the AP (rtw89 units, `u8::MAX` without one).
///
/// # Errors
/// [`StartError::Dm`].
pub async fn track<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    r: &mut Radio,
    linked: bool,
    rssi_min: u8,
) -> R<(), I, F, O> {
    let inp = dm::TrackInput {
        linked,
        rssi_min,
        bw40: r.chan.is_some_and(|c| c.bw == channel::Bw::B40),
        tssi: r.tssi.mode,
    };
    dm::track(io, &mut r.dm, &r.dpk, &inp)
        .await
        .map_err(StartError::Dm)
}

/// `rtw89_core_scan_start` (software scan): TSSI on if it is not
/// (`rtw8852b_wifi_scan_notify`), EDCCA at maximum. The channels are then
/// set with [`set_channel`]; [`track`] is not run while scanning.
/// [WX3: the scan MAC address in the firmware CAM (`rtw89_fw_h2c_cam`),
/// BT coexistence notification.]
///
/// # Errors
/// [`StartError`].
pub async fn scan_start<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    files: &mut F,
    r: &mut Radio,
) -> R<(), I, F, O> {
    if let Some(c) = r.chan
        && !r.tssi.mode[0]
        && !r.tssi.mode[1]
    {
        tssi::tssi(
            io,
            files,
            &mut r.reg,
            AID,
            c.primary,
            &r.efuse_gain,
            &mut r.tssi,
        )
        .await
        .map_err(StartError::Rfk)?;
    }
    dm::config_edcca(io, &mut r.dm, true)
        .await
        .map_err(StartError::Dm)
}

/// `rtw89_core_scan_complete`: TSSI offsets and alignment back, EDCCA
/// levels back, the next DIG run skipped.
///
/// # Errors
/// [`StartError`].
pub async fn scan_end<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    r: &mut Radio,
) -> R<(), I, F, O> {
    tssi::scan_end(io, &r.tssi).await.map_err(StartError::Io)?;
    dm::config_edcca(io, &mut r.dm, false)
        .await
        .map_err(StartError::Dm)?;
    r.dm.dig.bypass_dig = true;
    Ok(())
}

/// `rtw89_ops_add_interface` for the station (`rtw89_mac_vif_init`): port
/// 0, MAC ID 0 tables, firmware role, address CAM, CMAC table.
///
/// # Errors
/// [`StartError::Role`].
pub async fn add_station<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    r: &mut Radio,
) -> R<(), I, F, O> {
    r.vif = Vif::station(r.info.efuse.mac, r.info.phycap.ntx_path());
    role::vif_init(io, out, &mut r.h2c, &r.vif)
        .await
        .map_err(StartError::Role)
}

/// Joining a BSS on channel `ch` (2.4 GHz, 20 MHz) with `bssid`: the
/// channel, the BSSID in the CAM (`BSS_CHANGED_BSSID`), then
/// `rtw89_core_sta_link_add` for the AP: the channel calibrations
/// (`rtw8852b_rfk_channel`) and DIG paused.
///
/// # Errors
/// [`StartError`].
pub async fn join<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    files: &mut F,
    r: &mut Radio,
    ch: u8,
    bssid: [u8; 6],
) -> R<(), I, F, O> {
    set_channel::<I, O, F>(io, files, r, Chan::ht20(ch)).await?;
    role::set_bssid(out, &mut r.h2c, &mut r.vif, bssid)
        .await
        .map_err(|e| StartError::Role(RoleError::H2c(e)))?;
    rfk_channel::<I, O, F>(io, files, r).await?;
    dm::dig_ctrl(io, &mut r.dm, true, false, false)
        .await
        .map_err(StartError::Dm)
}

/// Associated with `aid` (`rtw89_station_mode_sta_assoc` and
/// `__rtw89_ops_bss_assoc`): firmware station state and rate adaptation
/// for the AP (`peer`: legacy rates and HT, up to our TX streams), DIG
/// resumed, port 0 as an
/// infrastructure station with the AP's beacon interval and DTIM period.
///
/// # Errors
/// [`StartError`].
pub async fn associated<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    r: &mut Radio,
    aid: u16,
    peer: &role::RaPeer,
    beacon_int: u16,
    dtim: u8,
) -> R<(), I, F, O> {
    let nss = r.info.phycap.tx_nss;
    role::sta_assoc(out, &mut r.h2c, &mut r.vif, aid, peer, nss)
        .await
        .map_err(|e| StartError::Role(RoleError::H2c(e)))?;
    dm::dig_ctrl(io, &mut r.dm, false, false, true)
        .await
        .map_err(StartError::Dm)?;
    role::port_update(io, &r.vif, beacon_int, dtim)
        .await
        .map_err(|e| StartError::Role(e.into()))
}

/// Link down (`rtw89_core_sta_link_disconnect`, then the BSSID cleared).
///
/// # Errors
/// [`StartError`].
pub async fn leave<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    r: &mut Radio,
) -> R<(), I, F, O> {
    role::sta_disconnect(io, out, &mut r.h2c, &mut r.vif)
        .await
        .map_err(StartError::Role)?;
    role::set_bssid(out, &mut r.h2c, &mut r.vif, [0; 6])
        .await
        .map_err(|e| StartError::Role(RoleError::H2c(e)))
}
