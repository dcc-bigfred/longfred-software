//! USB Wi-Fi dongle on the expansion port (plan v1b §9.1–§9.3, W1–W3):
//! port power policy, enumeration, mass-storage eject, AIC8800DC/DW
//! bring-up from the firmware files stored in U2, station interface.
//! The runtime (scan/connect, data path, embassy-net) follows in W4.
//!
//! [DO WERYFIKACJI na płytce z TX1U: całość.]

use embassy_nxp::gpio::Output;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use longfred_aic8800::dongle::FirmwareFiles;
use longfred_aic8800::dw::{self, Variant};
use longfred_aic8800::ids::{self, Family};
use longfred_aic8800::link::{IndicationSink, MsgLink, MsgPipes};
use longfred_aic8800::sta;
use longfred_aic8800::usb_enum::{self, Function};
use longfred_app::storage::ab::NorFlash;
use longfred_app::usb_port::{BringUp, PortFsm, USB_PORT};
use longfred_app::usbcfg::blob::{BLOB_DATA, BLOB_SIZE, stored_len};
use longfred_proto::aic_blob::{ENTRY_LEN, Entry, HEADER_LEN, Header};

use super::usb1_host::{EpType, Pipe, Usb1Host, UsbError};

/// Device address given to the dongle.
const ADDRESS: u8 = 1;
/// `RWNX_80211_CMD_TIMEOUT_MS`.
const CMD_TIMEOUT: Duration = Duration::from_secs(4);

/// Firmware files of the `LFAB` container in U2.
pub struct LfabFiles<F> {
    flash: F,
    header: Option<Header>,
    len: u32,
}

#[derive(Debug)]
pub enum FilesError<E> {
    Flash(E),
    Missing,
}

impl<F: NorFlash> LfabFiles<F> {
    /// Open the stored container (`None` inside when nothing was uploaded).
    pub async fn open(mut flash: F, base: u32) -> Self {
        let len = stored_len(&mut flash, base, BLOB_SIZE).await.unwrap_or(0);
        let mut head = [0u8; HEADER_LEN];
        let header = if len as usize >= HEADER_LEN && flash.read(BLOB_DATA, &mut head).await.is_ok()
        {
            Header::parse(&head).ok()
        } else {
            None
        };
        Self { flash, header, len }
    }

    /// `true` when a container is stored.
    #[must_use]
    pub fn present(&self) -> bool {
        self.header.is_some()
    }

    async fn find(&mut self, name: &str) -> Result<Option<Entry>, FilesError<F::Error>> {
        let Some(h) = self.header else {
            return Ok(None);
        };
        for i in 0..h.count {
            let mut raw = [0u8; ENTRY_LEN];
            let at = BLOB_DATA + u32::try_from(HEADER_LEN + i * ENTRY_LEN).unwrap_or(u32::MAX);
            self.flash
                .read(at, &mut raw)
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
        self.flash
            .read(BLOB_DATA + e.offset + offset, buf)
            .await
            .map_err(FilesError::Flash)
    }
}

/// Message pipes for [`MsgLink`] (falls back to the data pipes when the
/// dongle has no separate message endpoints).
pub struct HostMsgPipes<'a> {
    out: &'a mut Pipe,
    inp: &'a mut Pipe,
}

impl MsgPipes for HostMsgPipes<'_> {
    type Error = UsbError;

    async fn send(&mut self, frame: &[u8]) -> Result<(), UsbError> {
        self.out.bulk_out(frame, true).await
    }

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, UsbError> {
        self.inp.bulk_in(buf).await
    }
}

/// Bring-up indications are only logged.
pub struct LogSink;

impl IndicationSink for LogSink {
    fn indication(&mut self, id: u16, params: &[u8]) {
        log::debug!("aic: indication {id:#06x} ({} B)", params.len());
    }
}

/// Endpoints of an enumerated Wi-Fi dongle.
pub struct WlanPipes {
    pub data_in: Pipe,
    pub data_out: Pipe,
    pub msg_in: Pipe,
    pub msg_out: Pipe,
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

fn open_wlan_pipes(host: &mut Usb1Host, f: &Function) -> Option<WlanPipes> {
    let Function::Wlan {
        data_in,
        data_out,
        msg_in,
        msg_out,
        ..
    } = *f
    else {
        return None;
    };
    let msg_in = msg_in.unwrap_or(data_in);
    let msg_out = msg_out.unwrap_or(data_out);
    Some(WlanPipes {
        data_in: host.pipe(
            ADDRESS,
            data_in.address & 0x0F,
            EpType::Bulk,
            data_in.max_packet,
            2048,
        )?,
        data_out: host.pipe(
            ADDRESS,
            data_out.address & 0x0F,
            EpType::Bulk,
            data_out.max_packet,
            2048,
        )?,
        msg_in: host.pipe(
            ADDRESS,
            msg_in.address & 0x0F,
            EpType::Bulk,
            msg_in.max_packet,
            2048,
        )?,
        msg_out: host.pipe(
            ADDRESS,
            msg_out.address & 0x0F,
            EpType::Bulk,
            msg_out.max_packet,
            1536,
        )?,
    })
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// What one powered session ended with.
enum Session {
    /// Device gone / port to be restarted.
    Restart,
    Outcome(BringUp),
}

async fn session<F: NorFlash>(host: &mut Usb1Host, fsm: &mut PortFsm, flash: &mut F) -> Session {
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
            let mut files =
                LfabFiles::open(&mut *flash, longfred_app::usbcfg::blob::BLOB_BASE).await;
            if !files.present() {
                return Session::Outcome(BringUp::NoFirmware);
            }
            let Some(mut p) = open_wlan_pipes(host, &f) else {
                return Session::Outcome(BringUp::Failed);
            };
            let pipes = HostMsgPipes {
                out: &mut p.msg_out,
                inp: &mut p.msg_in,
            };
            let mut link = MsgLink::new(pipes, LogSink);
            let variant = if pid == 0x88DC {
                Variant::Dc
            } else {
                Variant::Dw
            };
            match with_timeout(
                Duration::from_secs(30),
                dw::bring_up(&mut link, &mut files, variant),
            )
            .await
            {
                Ok(Ok(info)) => {
                    log::info!(
                        "aic: chip {:#x}/{} fw {} mac {:02x?}",
                        info.chip_id,
                        info.sub_id,
                        info.fw_version.as_str(),
                        info.mac
                    );
                    match with_timeout(CMD_TIMEOUT, sta::open_sta(&mut link, &info.mac)).await {
                        Ok(Ok(vif)) => {
                            log::info!("aic: station interface {vif}");
                            Session::Outcome(BringUp::Ready)
                        }
                        other => {
                            log::error!("aic: open_sta failed: {other:?}");
                            Session::Outcome(BringUp::Failed)
                        }
                    }
                }
                Ok(Err(e)) => {
                    log::error!("aic: bring-up failed: {e:?}");
                    Session::Outcome(BringUp::Failed)
                }
                Err(_) => Session::Outcome(BringUp::Failed),
            }
        }
        _ => Session::Outcome(BringUp::Unsupported),
    }
}

/// Port policy + dongle task body. `wanted()` = Wi-Fi link active and the
/// battery gate open.
pub async fn run<F: NorFlash>(
    mut host: Usb1Host,
    mut en: Output<'static>,
    mut flash: F,
    mut wanted: impl FnMut() -> (bool, bool),
) -> ! {
    let mut fsm = PortFsm::new();
    let tx = USB_PORT.sender();
    loop {
        let (want, battery_ok) = wanted();
        let t = now_ms();
        fsm.set_wanted(want, t);
        fsm.set_battery_ok(battery_ok, t);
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
            match with_timeout(
                Duration::from_secs(60),
                session(&mut host, &mut fsm, &mut flash),
            )
            .await
            {
                Ok(Session::Outcome(r)) => {
                    fsm.on_bring_up(r, now_ms());
                    tx.send(fsm.view(now_ms()));
                    if r == BringUp::Ready {
                        // W4: runtime starts here. Until then hold the dongle
                        // until it is unplugged or no longer wanted.
                        while host.connected() && wanted().0 {
                            Timer::after(Duration::from_millis(200)).await;
                        }
                        fsm.on_attach(false, now_ms());
                    }
                }
                Ok(Session::Restart) => {}
                Err(_) => fsm.on_tick(now_ms() + 60_000),
            }
        } else {
            Timer::after(Duration::from_millis(200)).await;
        }
    }
}
