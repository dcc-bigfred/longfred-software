//! USB configuration link (plan v1b §11.2, D24): serves the Web Serial page
//! over any byte stream (USB0 CDC-ACM on v1b). Wire format:
//! [`longfred_proto::webserial`].
//!
//! Settings use the same JSON and the same storage path as the Soft-AP HTTP
//! server (`ReplaceRecord` + `STORAGE_ACK`), so both stay equivalent.

pub mod blob;

use crate::brief::Brief;
use embassy_time::{Duration, Timer};
use longfred_proto::network::provisioning::{
    apply_settings_put, deserialize_settings_put, serialize_settings_from_record,
};
use longfred_proto::persist::PersistRecord;
use longfred_proto::webserial::{
    self, FrameDecoder, Info, MAX_BODY, MAX_ENCODED, Request, Status, encode_response,
};

use crate::storage::ab::NorFlash;
use crate::storage::{PERSIST_LOADED, STORAGE_ACK, STORAGE_CTRL, StorageCmd};
pub use blob::BlobWriter;

/// Byte stream to the host (USB CDC-ACM).
#[allow(async_fn_in_trait)]
pub trait SerialPort {
    type Error: core::fmt::Debug;
    /// Wait until a host opens the port (DTR on CDC-ACM).
    async fn wait_connected(&mut self);
    /// Read some bytes (≥ 1). An error means the host went away.
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error>;
    /// Write all bytes.
    async fn write_all(&mut self, data: &[u8]) -> Result<(), Self::Error>;
}

/// What happens after the response was sent.
enum After {
    Nothing,
    Reboot,
    Isp,
}

struct Handler<'a, F> {
    blob: &'a mut BlobWriter<F>,
    /// Driver overlay slots and the running image's overlay digest (D36).
    overlay: Option<(BlobWriter<F>, [u8; 32])>,
    /// The last `BlobBegin` went to the overlay.
    to_overlay: bool,
    firmware: &'static str,
    image: Image,
    json: [u8; MAX_BODY],
}

fn current_record() -> Option<PersistRecord> {
    PERSIST_LOADED.try_get()
}

async fn replace_record(rec: PersistRecord) -> Status {
    if !crate::storage::state::try_replace_record(rec) {
        return Status::Busy;
    }
    if STORAGE_ACK.wait().await {
        Status::Ok
    } else {
        Status::StorageFailed
    }
}

impl<F: NorFlash> Handler<'_, F> {
    /// Handle one request; the response payload (after the status byte) is
    /// written into `self.json` and its length returned.
    async fn handle(&mut self, req: Request<'_>) -> (Status, usize, After) {
        match req {
            Request::Hello => {
                let rec = current_record().unwrap_or_default();
                let overlay = match &mut self.overlay {
                    None => "none",
                    Some((w, digest)) => {
                        if crate::overlay::find(w.flash_mut(), digest).await.is_some() {
                            "valid"
                        } else {
                            "missing"
                        }
                    }
                };
                let (state, len, _) = self.blob.status();
                let uuid = rec.device.uuid.to_text();
                let info = Info {
                    protocol: webserial::PROTOCOL_VERSION,
                    variant: crate::board::platform::variant().id,
                    firmware: self.firmware,
                    image: self.image.name,
                    drivers: self.image.drivers,
                    uuid: uuid.as_str(),
                    blob: state.name(),
                    blob_len: len,
                    rotate_180: rec.display.rotate_180,
                    overlay,
                };
                match webserial::serialize_info(&mut self.json, &info) {
                    Ok(n) => (Status::Ok, n, After::Nothing),
                    Err(_) => (Status::BadRequest, 0, After::Nothing),
                }
            }
            Request::GetSettings => {
                let Some(rec) = current_record() else {
                    return (Status::Busy, 0, After::Nothing);
                };
                match serialize_settings_from_record(&mut self.json, &rec, self.firmware) {
                    Ok(n) => (Status::Ok, n, After::Nothing),
                    Err(_) => (Status::BadRequest, 0, After::Nothing),
                }
            }
            Request::PutSettings(body) => {
                let Ok(put) = deserialize_settings_put(body) else {
                    return (Status::BadRequest, 0, After::Nothing);
                };
                let Some(mut rec) = current_record() else {
                    return (Status::Busy, 0, After::Nothing);
                };
                if let Err(e) = apply_settings_put(&mut rec, &put) {
                    log::warn!("usbcfg: settings rejected: {e:?}", e = Brief(&e));
                    return (Status::Invalid, 0, After::Nothing);
                }
                (replace_record(rec).await, 0, After::Nothing)
            }
            Request::RegenerateApPsk => {
                let s = if STORAGE_CTRL.try_send(StorageCmd::RegenerateApPsk).is_ok() {
                    Status::Ok
                } else {
                    Status::Busy
                };
                (s, 0, After::Nothing)
            }
            Request::SetDisplay { rotate_180 } => {
                let Some(mut rec) = current_record() else {
                    return (Status::Busy, 0, After::Nothing);
                };
                rec.display.rotate_180 = rotate_180;
                (replace_record(rec).await, 0, After::Nothing)
            }
            Request::BlobBegin { len, sha256, chip } if chip == crate::overlay::OVERLAY_CHIP => {
                let Some((w, running)) = &mut self.overlay else {
                    return (Status::Unsupported, 0, After::Nothing);
                };
                // Never over the running image's overlay (rollback).
                let Some(base) = crate::overlay::spare_slot(w.flash_mut(), Some(running)).await
                else {
                    // An update is pending / on trial (N1).
                    return (Status::Busy, 0, After::Nothing);
                };
                w.retarget(base, longfred_proto::image::lpc55::OVERLAY_SLOT_SIZE);
                self.to_overlay = true;
                (w.begin(len, sha256, chip).await, 0, After::Nothing)
            }
            Request::BlobBegin { len, sha256, chip } => {
                self.to_overlay = false;
                (self.blob.begin(len, sha256, chip).await, 0, After::Nothing)
            }
            Request::BlobData { offset, data } => {
                (self.target().data(offset, data).await, 0, After::Nothing)
            }
            Request::BlobCommit => {
                let s = self.target().commit().await;
                log::info!(
                    "usbcfg: {} commit {s:?}",
                    if self.to_overlay { "overlay" } else { "blob" }
                );
                (s, 0, After::Nothing)
            }
            Request::BlobStatus => {
                let (state, len, received) = self.target().status();
                self.json[0] = state as u8;
                self.json[1..5].copy_from_slice(&len.to_le_bytes());
                self.json[5..9].copy_from_slice(&received.to_le_bytes());
                (Status::Ok, 9, After::Nothing)
            }
            Request::EnterIsp => {
                if crate::system::has_isp() {
                    (Status::Ok, 0, After::Isp)
                } else {
                    (Status::Unsupported, 0, After::Nothing)
                }
            }
            Request::Reboot => (Status::Ok, 0, After::Reboot),
        }
    }
}

impl<F: NorFlash> Handler<'_, F> {
    /// Writer of the upload in progress.
    fn target(&mut self) -> &mut BlobWriter<F> {
        match &mut self.overlay {
            Some((w, _)) if self.to_overlay => w,
            _ => self.blob,
        }
    }
}

/// Which firmware image this is (plan v1b D33), reported by `Hello`.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    /// Image name, e.g. `longfred-v1b-rtl`.
    pub name: &'static str,
    /// Wi-Fi drivers in it, comma-separated (`aic8800`, `rtl8821a`, …).
    pub drivers: &'static str,
}

/// Task body: serve requests whenever a host has the port open. `overlay`:
/// U2 for the driver overlay slots and the digest of this image's overlay
/// (D36), `None` for an image without one.
pub async fn run<P: SerialPort, F: NorFlash>(
    mut port: P,
    mut blob: BlobWriter<F>,
    overlay: Option<(F, [u8; 32])>,
    firmware: &'static str,
    image: Image,
) -> ! {
    blob.load().await;
    let overlay = overlay.map(|(f, digest)| {
        (
            BlobWriter::new(
                f,
                longfred_proto::image::lpc55::OVERLAY_SLOTS[0],
                longfred_proto::image::lpc55::OVERLAY_SLOT_SIZE,
            ),
            digest,
        )
    });
    let mut handler = Handler {
        blob: &mut blob,
        overlay,
        to_overlay: false,
        firmware,
        image,
        json: [0; MAX_BODY],
    };
    let mut decoder = FrameDecoder::new();
    let mut rx = [0u8; 64];
    let mut tx = [0u8; MAX_ENCODED];
    loop {
        port.wait_connected().await;
        log::info!("usbcfg: host connected");
        decoder.reset();
        'session: loop {
            let n = match port.read(&mut rx).await {
                Ok(n) => n,
                Err(e) => {
                    log::info!("usbcfg: host gone ({e:?})");
                    break 'session;
                }
            };
            for &b in &rx[..n] {
                let Some(frame) = decoder.push(b) else {
                    continue;
                };
                let (kind, seq) = (frame.kind, frame.seq);
                let (status, len, after) = match Request::parse(kind, frame.body) {
                    Ok(req) => handler.handle(req).await,
                    Err(s) => (s, 0, After::Nothing),
                };
                let Some(m) = encode_response(kind, seq, status, &handler.json[..len], &mut tx)
                else {
                    continue;
                };
                if port.write_all(&tx[..m]).await.is_err() {
                    break 'session;
                }
                match after {
                    After::Nothing => {}
                    After::Reboot => {
                        Timer::after(Duration::from_millis(100)).await;
                        crate::system::reset(crate::system::ResetReason::Requested);
                    }
                    After::Isp => {
                        Timer::after(Duration::from_millis(100)).await;
                        crate::system::enter_isp();
                    }
                }
            }
        }
    }
}
