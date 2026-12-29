//! RTL8852BU / RTL8832BU on the expansion port (plan v1b §9.7, tor WX;
//! cecha `wifi-rtl8852b`, obraz `longfred-v1b-ax`): register access over
//! endpoint 0 (vendor request 0x05, 24-bit address), firmware commands on
//! the H2C bulk-OUT endpoint, firmware `rtw8852b_fw_ce_cv<N>.bin` from the
//! `LFAB` container in U2: the probe ([`longfred_rtl8852b::probe`]: power,
//! firmware, eFuse, WX1), the start ([`chip::start`]: MAC / BB / RF,
//! calibrations, channel 1, station role, WX2), then the runtime
//! ([`longfred_rtl8852b::runtime::serve`], WX3) with the station SME in the
//! Wi-Fi task ([`super::wifi`]). The modules `chip` and `tssi` of the driver
//! run from RAM ([`super::overlay`], D36), loaded at the first bring-up.
//!
//! [DO WERYFIKACJI na płytce z Archer TX20U Nano: całość.]

use embassy_time::{Duration, Timer, with_timeout};
use longfred_80211::outline::outlined;
use longfred_80211::stages::Stages;
use longfred_80211::usb_enum::Function;
use longfred_app::brief::Brief;
use longfred_app::storage::ab::NorFlash;
use longfred_app::usb_port::{BringUp, PortDemand};
use longfred_rtl8852b::channel::Chan;
use longfred_rtl8852b::chip;
use longfred_rtl8852b::efuse::PHY_SIZE;
use longfred_rtl8852b::fwdl::{FRAME_MAX, H2C_BULKOUT, H2cOut};
use longfred_rtl8852b::hci::{self, RegIo};
use longfred_rtl8852b::probe::{self, ChipInfo, ProbeError};
use longfred_rtl8852b::runtime::{self, BulkIn, BulkOut, Shared};
use longfred_rtl8852b::trx::{self, DESC_LEN, dma};

use super::dongle::{ADDRESS, LfabFiles, NET};
use super::overlay::Phase;
use super::usb1_host::{EpType, Pipe, Usb1Host, UsbError};

/// Register I/O over the control endpoint (1, 2 or 4 bytes).
pub struct UsbRegs {
    ep0: Pipe,
}

impl RegIo for UsbRegs {
    type Error = UsbError;

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), UsbError> {
        let len = u16::try_from(buf.len()).map_err(|_| UsbError::TooLarge)?;
        let n = with_timeout(
            Duration::from_millis(500),
            self.ep0.control(hci::setup(true, addr, len), buf),
        )
        .await
        .unwrap_or(Err(UsbError::Transfer))?;
        if n == buf.len() {
            Ok(())
        } else {
            Err(UsbError::Transfer)
        }
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), UsbError> {
        let mut b = [0u8; 4];
        let d = b.get_mut(..data.len()).ok_or(UsbError::TooLarge)?;
        d.copy_from_slice(data);
        let len = u16::try_from(data.len()).map_err(|_| UsbError::TooLarge)?;
        with_timeout(
            Duration::from_millis(500),
            self.ep0.control(hci::setup(false, addr, len), d),
        )
        .await
        .unwrap_or(Err(UsbError::Transfer))?;
        Ok(())
    }

    async fn delay_us(&mut self, us: u32) {
        Timer::after(Duration::from_micros(u64::from(us))).await;
    }
}

/// The H2C bulk-OUT endpoint (CH12) during the probe and the start.
pub struct H2cPipe(Pipe);

impl H2cOut for H2cPipe {
    type Error = UsbError;

    async fn send(&mut self, frame: &[u8]) -> Result<(), UsbError> {
        // No zero-length packet: rtw89 pads transfers of 512·n bytes.
        with_timeout(Duration::from_millis(500), self.0.bulk_out(frame, false))
            .await
            .unwrap_or(Err(UsbError::Transfer))
    }
}

/// Radio of the station SME (Wi-Fi task) ↔ dongle task.
pub static AX: Shared = Shared::new();

/// Bulk IN of the dongle.
pub struct PipeIn(Pipe);

impl BulkIn for PipeIn {
    type Error = UsbError;

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, UsbError> {
        self.0.bulk_in(buf).await
    }
}

/// Bulk-OUT endpoints by index (`bulkout_id`): only those the station
/// uses are opened (USB SRAM).
pub struct PipesOut([Option<Pipe>; BULK_OUTS]);

/// Bulk-OUT endpoints of the RTL8852BU (indices 0–6).
const BULK_OUTS: usize = 7;

impl BulkOut for PipesOut {
    type Error = UsbError;

    async fn send(&mut self, ep: usize, data: &[u8]) -> Result<(), UsbError> {
        let p = self
            .0
            .get_mut(ep)
            .and_then(Option::as_mut)
            .ok_or(UsbError::TooLarge)?;
        // `URB_ZERO_PACKET` for frames; firmware commands are padded.
        let zlp = ep != H2C_BULKOUT;
        with_timeout(Duration::from_millis(500), p.bulk_out(data, zlp))
            .await
            .unwrap_or(Err(UsbError::Transfer))
    }
}

/// USB RX aggregation size in 4 KiB units (`rtw89_usb_rx_agg_cfg_v1`: 5);
/// the host has ~14.5 KiB of USB SRAM for all pipes [DO WERYFIKACJI:
/// aggregation and throughput on the board].
const RX_AGG_4K: u8 = 2;
/// Bulk-IN transfer = the aggregation buffer.
const RX_TRANSFER: usize = RX_AGG_4K as usize * 4096;

/// Bulk-IN buffer of the runtime, out of the dongle task's future (one
/// session at a time).
static RX_BUF: embassy_sync::mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    [u8; RX_TRANSFER],
> = embassy_sync::mutex::Mutex::new([0; RX_TRANSFER]);

/// A dongle that is up.
pub struct AxUp {
    io: UsbRegs,
    rx: PipeIn,
    out: PipesOut,
    radio: chip::Radio,
}

/// Runtime until the dongle goes away or Wi-Fi is no longer wanted
/// (or the battery is too low); the
/// firmware files (calibration tables of a join) from the `LFAB` container.
pub async fn run_session<F: NorFlash>(
    host: &Usb1Host,
    s: AxUp,
    flash: &mut F,
    wanted: &mut impl FnMut() -> PortDemand,
) {
    let AxUp {
        mut io,
        mut rx,
        mut out,
        mut radio,
    } = s;
    let mut files = LfabFiles::open(&mut *flash, longfred_app::usbcfg::blob::BLOB_BASE).await;
    let mut rx_buf = RX_BUF.lock().await;
    let watch = async {
        while host.connected() && wanted().keep() {
            Timer::after(Duration::from_millis(200)).await;
        }
        log::info!("ax: runtime stops (detached, not wanted or battery low)");
    };
    if let embassy_futures::select::Either::Second(e) = embassy_futures::select::select(
        watch,
        runtime::serve(
            &AX,
            &mut io,
            &mut files,
            &mut radio,
            &mut rx,
            &mut out,
            &mut rx_buf[..],
            &NET,
        ),
    )
    .await
    {
        log::warn!("ax: runtime ended ({e:?})", e = Brief(&e));
    }
}

/// What the probe found (log).
fn log_chip(info: &ChipInfo) {
    let e = &info.efuse;
    log::info!(
        "ax: cut {} / ACV {}, firmware {}.{}.{}.{}, MAC {:02x?}, RFE {}, crystal {:#04x}, \
         power K {}, NSS TX/RX {}/{}, antennas {}/{}",
        info.version.cv,
        info.version.acv,
        info.fw_version[0],
        info.fw_version[1],
        info.fw_version[2],
        info.fw_version[3],
        e.mac,
        e.rfe_type,
        e.xtal_cap,
        e.power_k_valid,
        info.phycap.tx_nss,
        info.phycap.rx_nss,
        info.phycap.tx_ant,
        info.phycap.rx_ant
    );
}

/// Probe (WX1), start, channel 1 and the station role (WX2), the pipes of
/// the runtime (WX3).
///
/// # Errors
/// The [`BringUp`] outcome for the port policy.
pub async fn bring_up<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
) -> Result<AxUp, BringUp> {
    let Function::Wlan {
        data_in, bulk_outs, ..
    } = *f
    else {
        return Err(BringUp::Failed);
    };
    // The probe and the start run from RAM (D36, D37): their phase of the
    // overlay first. No driver code of a previous session runs or is
    // suspended here.
    // Stage times of the bring-up (review S5): this image reads the most
    // from U2 (tables and firmware), over a bit-banged SPI.
    let mut st = Stages::new();
    overlay_phase(&mut *flash, Phase::Start).await?;
    let overlay_ms = st.lap();
    let ep0 = host
        .pipe(ADDRESS, 0, EpType::Control, 64, 64)
        .ok_or(BringUp::Failed)?;
    let Some(Some(h2c_ep)) = bulk_outs.get(H2C_BULKOUT).copied() else {
        log::error!("ax: no bulk OUT endpoint {H2C_BULKOUT} for H2C");
        return Err(BringUp::Failed);
    };
    let h2c = host
        .pipe(
            ADDRESS,
            h2c_ep.address & 0x0F,
            EpType::Bulk,
            h2c_ep.max_packet,
            FRAME_MAX,
        )
        .ok_or(BringUp::Failed)?;
    let mut files = LfabFiles::open(&mut *flash, longfred_app::usbcfg::blob::BLOB_BASE).await;
    if !files.present() {
        return Err(BringUp::NoFirmware);
    }
    let mut io = UsbRegs { ep0 };
    let mut out = H2cPipe(h2c);
    let mut phy = [0u8; PHY_SIZE];
    // Polled through `outlined`: the probe is a function of its own (not
    // inlined into this resident session), which `memory.x` links into the
    // "start" phase.
    let probed = outlined(probe::probe(&mut io, &mut out, &mut files, &mut phy)).await;
    let info = match probed {
        Ok(info) => info,
        Err(ProbeError::NoFirmware) => return Err(BringUp::NoFirmware),
        Err(ProbeError::SecureBoot) => {
            log::error!("ax: dongle wants a signed firmware download (secure boot): not supported");
            return Err(BringUp::Unsupported);
        }
        Err(e) => {
            log::error!("ax: probe failed: {e:?}", e = Brief(&e));
            return Err(BringUp::Failed);
        }
    };
    log_chip(&info);
    let probe_ms = st.lap();
    let radio = start(&mut io, &mut out, &mut files, info).await?;
    let start_ms = st.lap();
    let (u2_bytes, u2_ms) = files.io();
    log::info!(
        "ax: bring-up {} ms (overlay {} ms, probe {} ms, start {} ms; \
         U2 container {} B in {} ms)",
        st.total(),
        overlay_ms,
        probe_ms,
        start_ms,
        u2_bytes,
        u2_ms
    );
    // Pipes of the runtime: IN (aggregated), OUT for management (B0MG),
    // firmware commands, BE data (ACH0) and EAPOL (VO, ACH3).
    let mut outs: [Option<Pipe>; BULK_OUTS] = Default::default();
    outs[H2C_BULKOUT] = Some(out.0);
    let wanted = [
        (dma::B0MG, DESC_LEN + longfred_80211::sme::MGMT_MAX),
        (dma::ACH0, DESC_LEN + 1616),
        // EAPOL only: QoS header + LLC + `EapolFrame`
        (dma::ACH3, DESC_LEN + 34 + 512),
    ];
    for (ch, len) in wanted {
        let i = trx::bulkout_index(ch).ok_or(BringUp::Failed)?;
        let ep = bulk_outs.get(i).copied().flatten().ok_or_else(|| {
            log::error!("ax: pipes failed: no bulk OUT {i}");
            BringUp::Failed
        })?;
        let p = host
            .pipe(ADDRESS, ep.address & 0x0F, EpType::Bulk, ep.max_packet, len)
            .ok_or_else(|| fail_on("pipes", "USB SRAM"))?;
        if let Some(slot) = outs.get_mut(i) {
            *slot = Some(p);
        }
    }
    let rx = host
        .pipe(
            ADDRESS,
            data_in.address & 0x0F,
            EpType::Bulk,
            data_in.max_packet,
            RX_TRANSFER,
        )
        .ok_or_else(|| fail_on("pipes", "IN"))?;
    Ok(AxUp {
        io,
        rx: PipeIn(rx),
        out: PipesOut(outs),
        radio,
    })
}

/// `rtw89_core_start` (WX2; the "start" phase of the overlay), then channel
/// 1 and the station role (the "run" phase).
async fn start<F: NorFlash>(
    io: &mut UsbRegs,
    out: &mut H2cPipe,
    files: &mut LfabFiles<F>,
    info: ChipInfo,
) -> Result<chip::Radio, BringUp> {
    let mut st = Stages::new();
    let mut radio = chip::start(io, out, files, info, RX_AGG_4K)
        .await
        .map_err(|e| fail("start", &Brief(&e)))?;
    let chip_ms = st.lap();
    // The probe and `chip::start` have returned (their futures are gone): the
    // rest of the driver replaces the start phase. `radio` is plain data.
    overlay_phase(files.flash_mut(), Phase::Run).await?;
    let overlay_ms = st.lap();
    chip::set_channel::<_, H2cPipe, _>(io, files, &mut radio, Chan::ht20(1))
        .await
        .map_err(|e| fail("channel 1", &Brief(&e)))?;
    chip::add_station::<_, _, LfabFiles<F>>(io, out, &mut radio)
        .await
        .map_err(|e| fail("station role", &Brief(&e)))?;
    let station_ms = st.lap();
    log::info!(
        "ax: start {} ms (firmware+tables {} ms, overlay {} ms, channel+station {} ms)",
        st.total(),
        chip_ms,
        overlay_ms,
        station_ms
    );
    log::info!(
        "ax: MAC / BB / RF up on channel 1, station role in the firmware (DACK {}, TSSI {:?})",
        if radio.rfk.dack.done {
            "ok"
        } else {
            "incomplete"
        },
        radio.tssi.mode
    );
    Ok(radio)
}

/// [`super::overlay::ensure_phase`], failures logged.
async fn overlay_phase<F: NorFlash>(flash: &mut F, phase: Phase) -> Result<(), BringUp> {
    super::overlay::ensure_phase(flash, phase)
        .await
        .map_err(|e| {
            log::error!(
                "ax: driver overlay {e:?} (upload longfred-v1b-ax.ovl over USB or update)",
                e = Brief(&e)
            );
            BringUp::NoFirmware
        })
}

fn fail(step: &str, e: &dyn core::fmt::Debug) -> BringUp {
    log::error!("ax: {step} failed: {e:?}");
    BringUp::Failed
}

/// As [`fail`] with a plain reason (no `Debug` of `str` in the image).
fn fail_on(step: &str, why: &str) -> BringUp {
    log::error!("ax: {step} failed: {why}");
    BringUp::Failed
}
