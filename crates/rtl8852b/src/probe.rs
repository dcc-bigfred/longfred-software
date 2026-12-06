//! Probe of the chip (rtw89 `core.c` `rtw89_chip_info_setup` up to the
//! eFuse): chip version, power on (with the secure-boot bytes, read there by
//! `rtw89_mac_power_switch`), `rtw89_mac_partial_init` (DMAC for the
//! download, firmware), eFuse and phycap maps, the PHY capabilities
//! reported by the firmware, power off. The full MAC / BB /
//! RF initialisation (WX2) powers on again with the eFuse known.

use longfred_80211::files::FirmwareFiles;

use crate::dmac::{self, DmacError};
use crate::efuse::{self, Efuse, EfuseError, PHY_SIZE};
use crate::fwdl::{self, FwdlError, H2cOut};
use crate::fwhdr::FileImage;
use crate::h2creg::{PhyCap, RegMsg, RegMsgError};
use crate::hci::RegIo;
use crate::mfw;
use crate::power::{self, ChipVersion, PowerCfg, PowerError};

/// What the probe learns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChipInfo {
    pub version: ChipVersion,
    /// Firmware major.minor.sub.index.
    pub fw_version: [u8; 4],
    pub efuse: Efuse,
    /// `rtw89_mac_setup_phycap` (firmware report).
    pub phycap: PhyCap,
}

/// Probe failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError<E, O> {
    Power(PowerError<E>),
    Efuse(EfuseError<E>),
    Dmac(DmacError<E>),
    Fwdl(FwdlError<E, O>),
    /// `rtw8852b_fw_ce_cv<N>.bin` not in the `LFAB` container.
    NoFirmware,
    /// The eFuse asks for a signed download (not supported).
    SecureBoot,
    /// `GET_FEATURE` (PHY capabilities) failed.
    RegMsg(RegMsgError<E>),
}

impl<E, O> From<PowerError<E>> for ProbeError<E, O> {
    fn from(e: PowerError<E>) -> Self {
        Self::Power(e)
    }
}

impl<E, O> From<EfuseError<E>> for ProbeError<E, O> {
    fn from(e: EfuseError<E>) -> Self {
        Self::Efuse(e)
    }
}

impl<E, O> From<DmacError<E>> for ProbeError<E, O> {
    fn from(e: DmacError<E>) -> Self {
        Self::Dmac(e)
    }
}

impl<E, O> From<FwdlError<E, O>> for ProbeError<E, O> {
    fn from(e: FwdlError<E, O>) -> Self {
        Self::Fwdl(e)
    }
}

async fn probe_on<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    files: &mut F,
    version: ChipVersion,
    phy: &mut [u8; PHY_SIZE],
) -> Result<ChipInfo, ProbeError<I::Error, O::Error>> {
    let cv = version.cv;
    let phycap = efuse::read_phycap(io, cv).await?;
    let secure = efuse::Secure::from_bytes(
        phycap[(efuse::SECURE_ADDR - efuse::PHYCAP_ADDR) as usize],
        phycap[(efuse::SECURE_ADDR + 1 - efuse::PHYCAP_ADDR) as usize],
    );
    if secure.secure_boot {
        return Err(ProbeError::SecureBoot);
    }
    dmac::pre_init_for_fwdl(io).await?;
    let name = mfw::ce_file_name(cv);
    let mut image = FileImage::open(files, name.as_str())
        .await
        .map_err(|e| ProbeError::Fwdl(FwdlError::Image(e)))?
        .ok_or(ProbeError::NoFirmware)?;
    let fw = fwdl::download(io, out, &mut image, false).await?;
    let efuse = efuse::read(io, cv, &phycap, phy).await?;
    // rtw89_mac_setup_phycap (counters start again with the download)
    let caps = RegMsg::new().phycap(io).await.map_err(ProbeError::RegMsg)?;
    Ok(ChipInfo {
        version,
        fw_version: fw.version,
        efuse,
        phycap: caps,
    })
}

/// `rtw89_chip_info_setup` (USB, no BB pre-init). The chip is powered off
/// afterwards, also on failure. `phy` is scratch for the physical eFuse
/// map.
///
/// # Errors
/// [`ProbeError`].
pub async fn probe<I: RegIo, O: H2cOut, F: FirmwareFiles>(
    io: &mut I,
    out: &mut O,
    files: &mut F,
    phy: &mut [u8; PHY_SIZE],
) -> Result<ChipInfo, ProbeError<I::Error, O::Error>> {
    let version = power::chip_version(io).await?;
    power::power_on(
        io,
        &PowerCfg {
            cv: version.cv,
            ..PowerCfg::default()
        },
    )
    .await?;
    let r = probe_on(io, out, files, version, phy).await;
    let off = power::power_off(io).await;
    let info = r?;
    off?;
    Ok(info)
}
