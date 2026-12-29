//! USB Wi-Fi dongle on the expansion port (plan v1b §9.1, D26–D27): port
//! power policy, enumeration, mass-storage eject, then the driver of the
//! dongle family — AIC8800DC/DW ([`super::aic_dongle`], cecha
//! `wifi-aic8800`), RTL8811AU/8821AU ([`super::rtl_dongle`], cecha
//! `wifi-rtl8821a`) or RTL8852BU/8832BU ([`super::ax_dongle`], cecha
//! `wifi-rtl8852b`). A family
//! not built into this image is rejected with its own message. The
//! embassy-net bridge [`NET`] and the active chip are shared by both.
//!
//! [DO WERYFIKACJI na płytce z TX1U / T2U Nano: całość.]

use core::sync::atomic::{AtomicU8, Ordering};

use embassy_nxp::gpio::Output;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use longfred_80211::files::FirmwareFiles;
use longfred_80211::net::NetBridge;
use longfred_80211::outline::outlined;
use longfred_80211::usb_enum::{self, Function};
use longfred_aic8800::ids::{self, Family};
use longfred_app::storage::ab::NorFlash;
use longfred_app::usb_port::{BringUp, PortDemand, PortFsm, USB_PORT, V1bImage};
use longfred_app::usbcfg::blob::{BLOB_DATA, BLOB_SIZE, stored_len};
use longfred_proto::aic_blob::{ENTRY_LEN, Entry, HEADER_LEN, Header};

use super::usb1_host::{EpType, Pipe, Usb1Host, UsbError};

/// embassy-net RX / TX queue depths (frames).
pub const NET_RX: usize = 4;
pub const NET_TX: usize = 4;

/// Bridge between the data path and embassy-net.
pub type Bridge = NetBridge<NET_RX, NET_TX>;
/// The embassy-net side of the dongle (either chip).
pub static NET: Bridge = Bridge::new();

/// Interface the dongle is opened with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Station,
    /// Programming mode (Soft-AP, W6).
    AccessPoint,
}

/// Chip of the dongle that is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Aic8800,
    Rtl8821a,
    Rtl8852b,
}

/// 0 = none, 1 = AIC8800, 2 = RTL8821A, 3 = RTL8852B.
static ACTIVE_CHIP: AtomicU8 = AtomicU8::new(0);

/// The chip of the dongle currently up (Wi-Fi tasks dispatch on it).
#[must_use]
pub fn active_chip() -> Option<Chip> {
    match ACTIVE_CHIP.load(Ordering::Acquire) {
        1 => Some(Chip::Aic8800),
        2 => Some(Chip::Rtl8821a),
        3 => Some(Chip::Rtl8852b),
        _ => None,
    }
}

/// Signalled when a dongle comes up ([`wait_for_chip`]).
static CHIP_UP: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn set_active(chip: Option<Chip>) {
    let v = match chip {
        None => 0,
        Some(Chip::Aic8800) => 1,
        Some(Chip::Rtl8821a) => 2,
        Some(Chip::Rtl8852b) => 3,
    };
    ACTIVE_CHIP.store(v, Ordering::Release);
    if chip.is_some() {
        CHIP_UP.signal(());
    }
}

/// The chip of the dongle, waiting up to `limit` for one to come up (the
/// dongle needs seconds after power-on: enumeration, firmware). One waiter
/// (the Wi-Fi connection task).
pub async fn wait_for_chip(limit: Duration) -> Option<Chip> {
    let end = Instant::now() + limit;
    loop {
        if let Some(c) = active_chip() {
            return Some(c);
        }
        let left = end.checked_duration_since(Instant::now())?;
        if with_timeout(left, CHIP_UP.wait()).await.is_err() {
            return active_chip();
        }
    }
}

/// Device address given to the dongle.
pub(crate) const ADDRESS: u8 = 1;

/// Firmware files of the `LFAB` container in U2.
pub struct LfabFiles<F> {
    flash: F,
    header: Option<Header>,
    len: u32,
    /// Bytes read from U2 (the container header counted as its own
    /// length) and the ticks spent reading them, for the bring-up timing
    /// of each dongle ([`LfabFiles::io`]).
    io_bytes: u32,
    io_ticks: u64,
}

#[derive(Debug)]
pub enum FilesError<E> {
    Flash(E),
    Missing,
}

impl<F: NorFlash> LfabFiles<F> {
    /// Open the stored container (`None` inside when nothing was uploaded).
    pub async fn open(mut flash: F, base: u32) -> Self {
        let t0 = Instant::now();
        let len = stored_len(&mut flash, base, BLOB_SIZE).await.unwrap_or(0);
        let mut head = [0u8; HEADER_LEN];
        let header = if len as usize >= HEADER_LEN && flash.read(BLOB_DATA, &mut head).await.is_ok()
        {
            Header::parse(&head).ok()
        } else {
            None
        };
        Self {
            flash,
            header,
            len,
            io_bytes: u32::try_from(HEADER_LEN).unwrap_or(0),
            io_ticks: t0.elapsed().as_ticks(),
        }
    }

    /// Bytes read from U2 and the milliseconds spent reading them (review
    /// S5: the bus is bit-banged, `board/flash.rs` puts it at the order of
    /// 0.5 Mbit/s, so it is the first suspect of a slow bring-up).
    #[must_use]
    pub fn io(&self) -> (u32, u64) {
        (
            self.io_bytes,
            Duration::from_ticks(self.io_ticks).as_millis(),
        )
    }

    /// A read from U2, counted into [`LfabFiles::io`].
    async fn timed_read(&mut self, at: u32, buf: &mut [u8]) -> Result<(), F::Error> {
        let t0 = Instant::now();
        let r = self.flash.read(at, buf).await;
        self.io_ticks = self.io_ticks.saturating_add(t0.elapsed().as_ticks());
        self.io_bytes = self
            .io_bytes
            .saturating_add(u32::try_from(buf.len()).unwrap_or(0));
        r
    }

    /// `true` when a container is stored.
    #[must_use]
    pub fn present(&self) -> bool {
        self.header.is_some()
    }

    /// The flash under the container (the AX session loads the next phase
    /// of the driver overlay through it, D37).
    pub fn flash_mut(&mut self) -> &mut F {
        &mut self.flash
    }

    async fn find(&mut self, name: &str) -> Result<Option<Entry>, FilesError<F::Error>> {
        let Some(h) = self.header else {
            return Ok(None);
        };
        for i in 0..h.count {
            let mut raw = [0u8; ENTRY_LEN];
            let at = BLOB_DATA + u32::try_from(HEADER_LEN + i * ENTRY_LEN).unwrap_or(u32::MAX);
            self.timed_read(at, &mut raw)
                .await
                .map_err(FilesError::Flash)?;
            if let Ok(e) = Entry::parse(&raw, h.table_end(), self.len as usize)
                && e.name() == name
            {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }
}

impl<F: NorFlash> FirmwareFiles for LfabFiles<F> {
    type Error = FilesError<F::Error>;

    async fn size(&mut self, name: &str) -> Result<Option<u32>, Self::Error> {
        Ok(self.find(name).await?.map(|e| e.len))
    }

    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), Self::Error> {
        let e = self.find(name).await?.ok_or(FilesError::Missing)?;
        self.timed_read(BLOB_DATA + e.offset + offset, buf)
            .await
            .map_err(FilesError::Flash)
    }
}

async fn control(ep0: &mut Pipe, setup: [u8; 8], buf: &mut [u8]) -> Result<usize, UsbError> {
    with_timeout(Duration::from_millis(500), ep0.control(setup, buf))
        .await
        .unwrap_or(Err(UsbError::Transfer))
}

/// Enumerate the attached device at address [`ADDRESS`].
async fn enumerate(host: &mut Usb1Host) -> Result<(u16, u16, usb_enum::Config), UsbError> {
    host.free_pipes();
    let mut ep0 = host
        .pipe(0, 0, EpType::Control, 64, 512)
        .ok_or(UsbError::TooLarge)?;
    let mut buf = [0u8; 512];
    control(
        &mut ep0,
        usb_enum::get_descriptor(usb_enum::DESC_DEVICE, 0, 8),
        &mut buf,
    )
    .await?;
    let mps0 = buf[7].max(8);
    ep0.retarget(0, u16::from(mps0));
    control(&mut ep0, usb_enum::set_address(ADDRESS), &mut []).await?;
    Timer::after(Duration::from_millis(5)).await;
    ep0.retarget(ADDRESS, u16::from(mps0));
    let n = control(
        &mut ep0,
        usb_enum::get_descriptor(usb_enum::DESC_DEVICE, 0, 18),
        &mut buf,
    )
    .await?;
    let dev = usb_enum::DeviceDesc::parse(&buf[..n]).ok_or(UsbError::Transfer)?;
    control(
        &mut ep0,
        usb_enum::get_descriptor(usb_enum::DESC_CONFIG, 0, 9),
        &mut buf,
    )
    .await?;
    let total = usb_enum::config_total_len(&buf[..9]).ok_or(UsbError::Transfer)?;
    let n = control(
        &mut ep0,
        usb_enum::get_descriptor(usb_enum::DESC_CONFIG, 0, total.min(512)),
        &mut buf,
    )
    .await?;
    let cfg = usb_enum::parse_config(&buf[..n]).ok_or(UsbError::Transfer)?;
    control(&mut ep0, usb_enum::set_configuration(cfg.value), &mut []).await?;
    Ok((dev.vid, dev.pid, cfg))
}

/// Eject the "driver CD" (the dongle then re-attaches as Wi-Fi).
async fn eject(
    host: &mut Usb1Host,
    bulk_in: usb_enum::BulkEp,
    bulk_out: usb_enum::BulkEp,
) -> Result<(), UsbError> {
    let mut out = host
        .pipe(
            ADDRESS,
            bulk_out.address & 0x0F,
            EpType::Bulk,
            bulk_out.max_packet,
            512,
        )
        .ok_or(UsbError::TooLarge)?;
    let mut inp = host
        .pipe(
            ADDRESS,
            bulk_in.address & 0x0F,
            EpType::Bulk,
            bulk_in.max_packet,
            512,
        )
        .ok_or(UsbError::TooLarge)?;
    out.bulk_out(&usb_enum::cbw_eject(1), false).await?;
    let mut csw = [0u8; 512];
    let n = with_timeout(Duration::from_secs(2), inp.bulk_in(&mut csw))
        .await
        .unwrap_or(Err(UsbError::Transfer))?;
    log::info!(
        "dongle: eject CSW status {:?}",
        usb_enum::csw_status(&csw[..n], 1)
    );
    Ok(())
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// What one powered session ended with.
#[allow(
    clippy::large_enum_variant,
    reason = "no heap; built once per bring-up and moved straight into the session"
)]
enum Session {
    /// Device gone / port to be restarted.
    Restart,
    Outcome(BringUp),
    #[cfg(feature = "wifi-aic8800")]
    Aic(super::aic_dongle::Up),
    #[cfg(feature = "wifi-rtl8821a")]
    Rtl(super::rtl_dongle::RtlUp),
    #[cfg(feature = "wifi-rtl8852b")]
    Ax(super::ax_dongle::AxUp),
}

#[cfg(feature = "wifi-aic8800")]
async fn aic_or_reject<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
    pid: u16,
    mode: Mode,
) -> Session {
    match super::aic_dongle::bring_up(host, f, flash, pid, mode).await {
        Ok(up) => Session::Aic(up),
        Err(r) => Session::Outcome(r),
    }
}

#[cfg(not(feature = "wifi-aic8800"))]
#[allow(clippy::unused_async)]
async fn aic_or_reject<F: NorFlash>(
    _host: &mut Usb1Host,
    _f: &Function,
    _flash: &mut F,
    _pid: u16,
    _mode: Mode,
) -> Session {
    log::warn!(
        "dongle: AIC8800 needs the firmware image {}",
        V1bImage::Base.name()
    );
    Session::Outcome(BringUp::OtherImage(V1bImage::Base))
}

/// RTL8852BU/8832BU (Wi-Fi 6, tor WX): recognised in every image; the
/// driver is in the `wifi-rtl8852b` image (D33).
#[cfg(feature = "wifi-rtl8852b")]
async fn rtl8852b_or_reject<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
    vid: u16,
    pid: u16,
) -> Session {
    log::info!("dongle: RTL8852BU/8832BU {vid:04x}:{pid:04x}");
    match super::ax_dongle::bring_up(host, f, flash).await {
        Ok(up) => Session::Ax(up),
        Err(r) => Session::Outcome(r),
    }
}

#[cfg(not(feature = "wifi-rtl8852b"))]
#[allow(clippy::unused_async)]
async fn rtl8852b_or_reject<F: NorFlash>(
    _host: &mut Usb1Host,
    _f: &Function,
    _flash: &mut F,
    vid: u16,
    pid: u16,
) -> Session {
    log::warn!(
        "dongle: RTL8852BU/8832BU {vid:04x}:{pid:04x} needs the firmware image {}",
        V1bImage::Ax.name()
    );
    Session::Outcome(BringUp::OtherImage(V1bImage::Ax))
}

#[cfg(feature = "wifi-rtl8821a")]
async fn rtl_or_reject<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
    vid: u16,
    pid: u16,
) -> Session {
    log::info!("dongle: RTL8811AU/8821AU {vid:04x}:{pid:04x}");
    match super::rtl_dongle::bring_up(host, f, flash).await {
        Ok(up) => Session::Rtl(up),
        Err(r) => Session::Outcome(r),
    }
}

#[cfg(not(feature = "wifi-rtl8821a"))]
#[allow(clippy::unused_async)]
async fn rtl_or_reject<F: NorFlash>(
    _host: &mut Usb1Host,
    _f: &Function,
    _flash: &mut F,
    vid: u16,
    pid: u16,
) -> Session {
    log::warn!(
        "dongle: RTL8811AU/8821AU {vid:04x}:{pid:04x} needs the firmware image {}",
        V1bImage::Rtl.name()
    );
    Session::Outcome(BringUp::OtherImage(V1bImage::Rtl))
}

async fn session<F: NorFlash>(
    host: &mut Usb1Host,
    fsm: &mut PortFsm,
    flash: &mut F,
    mode: Mode,
) -> Session {
    host.wait_connect().await;
    fsm.on_attach(true, now_ms());
    USB_PORT.sender().send(fsm.view(now_ms()));
    if host.reset_port().await.is_err() {
        return Session::Restart;
    }
    let Ok((vid, pid, cfg)) = enumerate(host).await else {
        return Session::Outcome(BringUp::Failed);
    };
    log::info!("dongle: {vid:04x}:{pid:04x}");
    match cfg.function {
        Some(Function::MassStorage {
            bulk_in, bulk_out, ..
        }) if ids::is_msc_mode(vid, pid) => {
            let _ = eject(host, bulk_in, bulk_out).await;
            // It detaches and comes back in Wi-Fi mode.
            fsm.on_attach(false, now_ms());
            Session::Restart
        }
        Some(f @ Function::Wlan { .. }) if ids::family(vid, pid) == Some(Family::DcDw) => {
            aic_or_reject(host, &f, flash, pid, mode).await
        }
        Some(f @ Function::Wlan { .. }) if longfred_rtl8821a::ids::is_rtl8821a(vid, pid) => {
            rtl_or_reject(host, &f, flash, vid, pid).await
        }
        Some(f @ Function::Wlan { .. }) if longfred_rtl8852b::ids::is_rtl8852b(vid, pid) => {
            rtl8852b_or_reject(host, &f, flash, vid, pid).await
        }
        _ => Session::Outcome(BringUp::Unsupported),
    }
}

/// Port policy + dongle task body. `wanted()` = Wi-Fi link active and what
/// the battery allows; `mode` = station or Soft-AP (programming mode).
pub async fn run<F: NorFlash>(
    mut host: Usb1Host,
    mut en: Output<'static>,
    mut flash: F,
    mode: Mode,
    mut wanted: impl FnMut() -> PortDemand,
) -> ! {
    let mut fsm = PortFsm::new();
    let tx = USB_PORT.sender();
    #[cfg(feature = "wifi-aic8800")]
    let mut aic = super::aic_dongle::AicRuntime::init();
    loop {
        let demand = wanted();
        let t = now_ms();
        fsm.set_wanted(demand.wifi, t);
        fsm.set_battery(demand.battery, t);
        if host.over_current() {
            fsm.on_over_current(t);
        }
        fsm.on_tick(t);
        if fsm.power() {
            en.set_high();
            // VBUS_valid is not read yet: assume the boost is up after 20 ms.
            Timer::after(Duration::from_millis(20)).await;
            fsm.on_vbus(true, now_ms());
        } else {
            en.set_low();
        }
        tx.send(fsm.view(now_ms()));
        if fsm.power() {
            // How long the dongle takes from power to ready (review S5:
            // the review could only estimate it from the code).
            let up_at = Instant::now();
            let ready = |chip: &str| {
                log::info!(
                    "dongle: {chip} up {} ms after power-on (enumeration and bring-up)",
                    up_at.elapsed().as_millis()
                );
            };
            // Bring-up and the session of each chip through `outlined`: in
            // one `poll` their temporaries added up (23–29 KiB of stack,
            // mem-optimizations.md S3).
            match with_timeout(
                Duration::from_secs(60),
                outlined(session(&mut host, &mut fsm, &mut flash, mode)),
            )
            .await
            {
                Ok(Session::Outcome(r)) => {
                    fsm.on_bring_up(r, now_ms());
                    tx.send(fsm.view(now_ms()));
                }
                #[cfg(feature = "wifi-aic8800")]
                Ok(Session::Aic(up)) => {
                    ready("AIC8800");
                    fsm.on_bring_up(BringUp::Ready, now_ms());
                    tx.send(fsm.view(now_ms()));
                    set_active(Some(Chip::Aic8800));
                    outlined(aic.run_session(&host, up, &mut wanted)).await;
                    set_active(None);
                    fsm.on_attach(false, now_ms());
                }
                #[cfg(feature = "wifi-rtl8821a")]
                Ok(Session::Rtl(up)) => {
                    ready("RTL8811AU");
                    fsm.on_bring_up(BringUp::Ready, now_ms());
                    tx.send(fsm.view(now_ms()));
                    set_active(Some(Chip::Rtl8821a));
                    outlined(super::rtl_dongle::run_session(&host, up, &mut wanted)).await;
                    set_active(None);
                    fsm.on_attach(false, now_ms());
                }
                #[cfg(feature = "wifi-rtl8852b")]
                Ok(Session::Ax(up)) => {
                    ready("RTL8852BU");
                    fsm.on_bring_up(BringUp::Ready, now_ms());
                    tx.send(fsm.view(now_ms()));
                    set_active(Some(Chip::Rtl8852b));
                    outlined(super::ax_dongle::run_session(
                        &host,
                        up,
                        &mut flash,
                        &mut wanted,
                    ))
                    .await;
                    set_active(None);
                    fsm.on_attach(false, now_ms());
                }
                Ok(Session::Restart) => {}
                Err(_) => fsm.on_tick(now_ms() + 60_000),
            }
        } else {
            Timer::after(Duration::from_millis(200)).await;
        }
    }
}
