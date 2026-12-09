//! `webserial` settings/reboot link over USB-Serial-JTAG (service app plan
//! F3; wire format: [`longfred_proto::webserial`], same as v1b's USB0
//! CDC-ACM link in `longfred_app::usbcfg`).
//!
//! Only `Hello` / `GetSettings` / `PutSettings` / `RegenerateApPsk` /
//! `SetDisplay` / `Reboot` are implemented: the `Blob*` commands exist to upload a Wi-Fi
//! driver image into external NOR flash on v1b, which has no counterpart
//! here (the ESP32-C6's Wi-Fi is on-chip, nothing to upload), and
//! `EnterIsp` is v1b's ROM API call to re-enter its own bootloader, not the
//! ESP32-C6 ROM download mode (the host already knows how to reset into
//! that over DTR/RTS; the service app falls back to it when `EnterIsp`
//! answers `Unsupported`). Both answer [`Status::Unsupported`], same as an
//! unimplemented command on any other board.
//!
//! Not spawned on `print-jtag` boards: see the `usb-webserial` capability
//! feature doc in `Cargo.toml`.

use embassy_time::{Duration, Timer};
use embedded_io_async::Read as _;
use esp_hal::peripherals::USB_DEVICE;
use esp_hal::usb_serial_jtag::UsbSerialJtag;
use log::{info, warn};
use longfred_app::brief::Brief;
use longfred_proto::network::provisioning::{
    apply_settings_put, deserialize_settings_put, serialize_settings_from_record,
};
use longfred_proto::webserial::{self, Info, MAX_BODY, MAX_ENCODED, Request, Status};

use crate::storage::{PERSIST_LOADED, STORAGE_ACK, STORAGE_CTRL, StorageCmd, try_replace_record};
use crate::system::{ResetReason, reset};

/// Handle one request; the response payload (after the status byte) is
/// written into `json` and its length returned.
async fn handle(req: Request<'_>, json: &mut [u8; MAX_BODY]) -> (Status, usize) {
    match req {
        Request::Hello => {
            let rec = PERSIST_LOADED.try_get().unwrap_or_default();
            let uuid = rec.device.uuid.to_text();
            let info = Info {
                protocol: webserial::PROTOCOL_VERSION,
                variant: crate::board::active_variant().id,
                firmware: longfred_app::ui::i18n::FW_VERSION,
                // No image/driver selection on this chip: Wi-Fi is on-chip, there is
                // nothing comparable to v1b's dongle firmware blob or driver overlay.
                image: "",
                drivers: "",
                uuid: uuid.as_str(),
                blob: "empty",
                blob_len: 0,
                rotate_180: rec.display.rotate_180,
                overlay: "none",
            };
            match webserial::serialize_info(json, &info) {
                Ok(n) => (Status::Ok, n),
                Err(_) => (Status::BadRequest, 0),
            }
        }
        Request::GetSettings => {
            let Some(rec) = PERSIST_LOADED.try_get() else {
                return (Status::Busy, 0);
            };
            match serialize_settings_from_record(json, &rec, longfred_app::ui::i18n::FW_VERSION) {
                Ok(n) => (Status::Ok, n),
                Err(_) => (Status::BadRequest, 0),
            }
        }
        Request::PutSettings(body) => {
            let Ok(put) = deserialize_settings_put(body) else {
                return (Status::BadRequest, 0);
            };
            let Some(mut rec) = PERSIST_LOADED.try_get() else {
                return (Status::Busy, 0);
            };
            if let Err(e) = apply_settings_put(&mut rec, &put) {
                warn!("usbcfg: settings rejected: {e:?}", e = Brief(&e));
                return (Status::Invalid, 0);
            }
            if !try_replace_record(rec) {
                return (Status::Busy, 0);
            }
            if STORAGE_ACK.wait().await {
                (Status::Ok, 0)
            } else {
                (Status::StorageFailed, 0)
            }
        }
        Request::RegenerateApPsk => {
            if STORAGE_CTRL.try_send(StorageCmd::RegenerateApPsk).is_ok() {
                (Status::Ok, 0)
            } else {
                (Status::Busy, 0)
            }
        }
        Request::SetDisplay { rotate_180 } => {
            let Some(mut rec) = PERSIST_LOADED.try_get() else {
                return (Status::Busy, 0);
            };
            rec.display.rotate_180 = rotate_180;
            if !try_replace_record(rec) {
                return (Status::Busy, 0);
            }
            if STORAGE_ACK.wait().await {
                (Status::Ok, 0)
            } else {
                (Status::StorageFailed, 0)
            }
        }
        Request::Reboot => (Status::Ok, 0),
        Request::BlobBegin { .. }
        | Request::BlobData { .. }
        | Request::BlobCommit
        | Request::BlobStatus
        | Request::EnterIsp => (Status::Unsupported, 0),
    }
}

/// Task body: serve `webserial` requests for as long as the board is up.
///
/// Every response is written inside a global critical section (the same
/// one `esp_println`'s "auto" logger takes for each log line once a host
/// has connected and it starts sharing this very peripheral): on this
/// single-core chip that is enough to stop a log line from landing in the
/// middle of a response frame, without needing a lock shared with
/// `esp_println` itself (it has none to share).
#[embassy_executor::task]
pub async fn task(usb_device: USB_DEVICE<'static>) -> ! {
    info!("usbcfg: webserial link up (USB-Serial-JTAG)");
    let usb = UsbSerialJtag::new(usb_device).into_async();
    let (mut rx, mut tx) = usb.split();

    let mut decoder = webserial::FrameDecoder::new();
    let mut rx_buf = [0u8; 64];
    let mut json = [0u8; MAX_BODY];
    let mut tx_buf = [0u8; MAX_ENCODED];

    loop {
        // `UsbSerialJtagRx::read`'s error is `Infallible`: this can never be `Err`.
        let n = match rx.read(&mut rx_buf).await {
            Ok(n) => n,
            Err(e) => match e {},
        };
        for &b in &rx_buf[..n] {
            let Some(frame) = decoder.push(b) else {
                continue;
            };
            let (kind, seq) = (frame.kind, frame.seq);
            let (status, len) = match Request::parse(kind, frame.body) {
                Ok(req) => handle(req, &mut json).await,
                Err(s) => (s, 0),
            };
            if let Some(m) =
                webserial::encode_response(kind, seq, status, &json[..len], &mut tx_buf)
            {
                critical_section::with(|_| {
                    let _ = tx.write(&tx_buf[..m]);
                });
            }
            if kind == webserial::kind::REBOOT && status == Status::Ok {
                Timer::after(Duration::from_millis(100)).await;
                reset(ResetReason::Requested);
            }
        }
    }
}
