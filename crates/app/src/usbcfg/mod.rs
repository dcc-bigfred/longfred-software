//! USB configuration link (plan v1b §11.2, D24): serves the Web Serial page
//! over any byte stream (USB0 CDC-ACM on v1b). Wire format:
//! [`longfred_proto::webserial`].
//!
//! Settings use the same JSON and the same storage path as the Soft-AP HTTP
//! server (`ReplaceRecord` + `STORAGE_ACK`), so both stay equivalent.

pub mod blob;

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
    firmware: &'static str,
    json: [u8; MAX_BODY],
}

fn current_record() -> Option<PersistRecord> {
    PERSIST_LOADED.try_get()
}

async fn replace_record(rec: PersistRecord) -> Status {
    if STORAGE_CTRL
        .try_send(StorageCmd::ReplaceRecord(rec))
        .is_err()
    {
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
                let (state, len, _) = self.blob.status();
                let info = Info {
                    protocol: webserial::PROTOCOL_VERSION,
                    variant: crate::board::platform::variant().id,
                    firmware: self.firmware,
                    device_id: rec.device.id,
                    blob: state.name(),
                    blob_len: len,
                    rotate_180: rec.display.rotate_180,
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
                    log::warn!("usbcfg: settings rejected: {e:?}");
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
            Request::BlobBegin { len, sha256, chip } => {
                (self.blob.begin(len, sha256, chip).await, 0, After::Nothing)
            }
            Request::BlobData { offset, data } => {
                (self.blob.data(offset, data).await, 0, After::Nothing)
            }
            Request::BlobCommit => {
                let s = self.blob.commit().await;
                log::info!("usbcfg: blob commit {s:?}");
                (s, 0, After::Nothing)
            }
            Request::BlobStatus => {
                let (state, len, received) = self.blob.status();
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

/// Task body: serve requests whenever a host has the port open.
pub async fn run<P: SerialPort, F: NorFlash>(
    mut port: P,
    mut blob: BlobWriter<F>,
    firmware: &'static str,
) -> ! {
    blob.load().await;
    let mut handler = Handler {
        blob: &mut blob,
        firmware,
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
