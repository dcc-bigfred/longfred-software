//! Firmware update over Wi-Fi (W9): `POST /api/v1/firmware` streams the
//! `.app.bin` into the embassy-boot DFU partition in U2
//! ([`longfred_app::ota`]); the bootloader swaps it in at the next reset and
//! reverts it unless [`confirm_boot`] runs.

use embassy_net::tcp::TcpSocket;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use longfred_app::brief::Brief;
use longfred_app::net::provisioning::http::FirmwareSink;
use longfred_app::ota::{self, BootState, OtaWriter, OverlaySink};
use longfred_app::overlay::{self as app_overlay, LoadError};
use longfred_app::storage::ab::{NorFlash, SharedNor};
use longfred_proto::image::ImageError;
use longfred_proto::network::net_status::ConnState;

use super::image::IMAGE;

/// Firmware upload into U2.
pub struct Lpc55Ota<F: NorFlash + 'static> {
    u2: &'static Mutex<NoopRawMutex, F>,
}

impl<F: NorFlash + 'static> Lpc55Ota<F> {
    #[must_use]
    pub const fn new(u2: &'static Mutex<NoopRawMutex, F>) -> Self {
        Self { u2 }
    }
}

impl<F: NorFlash + 'static> FirmwareSink for Lpc55Ota<F> {
    async fn flash_from_socket(
        &mut self,
        sock: &mut TcpSocket<'_>,
        already: &[u8],
        content_len: usize,
    ) -> Result<(), &'static str> {
        let mut aligned: ota::Aligned = [0];
        // Overlay slots only in an image with an overlay (D36).
        let ovl = super::overlay::digest().map(|d| OverlaySink {
            flash: SharedNor::new(self.u2),
            running: Some(d),
        });
        let mut w = OtaWriter::new(
            SharedNor::new(self.u2),
            SharedNor::new(self.u2),
            ovl,
            &mut aligned,
            content_len,
        )
        .map_err(ImageError::message)?;
        if already.len() > content_len {
            return Err("bad body framing");
        }
        w.push(already).await?;
        let mut got = already.len();
        let mut buf = [0u8; 1024];
        while got < content_len {
            let want = (content_len - got).min(buf.len());
            match sock.read(&mut buf[..want]).await {
                Ok(0) => return Err("eof body"),
                Ok(k) => {
                    w.push(&buf[..k]).await?;
                    got += k;
                }
                Err(_) => return Err("read body"),
            }
        }
        let footer = w.finish(IMAGE.name).await?;
        log::info!(
            "ota: {} {} ({} B) ready, swap at the next reset",
            footer.name,
            footer.version,
            footer.image_len
        );
        Ok(())
    }
}

/// First start after an update: confirm it once a server session is up or
/// after a minute of running (the watchdog resets a hung image before; the
/// bootloader then reverts it). A revert is confirmed at once.
///
/// An image with a driver overlay (AX) is confirmed only when its overlay is
/// stored intact in U2 (`mem-optimizations.md` N2): without it Wi-Fi never
/// comes up, so the update stays on trial and the next reset returns to the
/// previous image (whose overlay N1 kept). Checked in U2 rather than as
/// "loaded", which needs a dongle plugged in.
pub async fn confirm_boot<F: NorFlash + 'static>(u2: &'static Mutex<NoopRawMutex, F>) {
    match ota::boot_state(SharedNor::new(u2)).await {
        BootState::Normal => return,
        BootState::Unknown => {
            log::warn!("ota: bootloader state not readable");
            return;
        }
        BootState::Reverted => log::warn!("ota: the update failed, previous firmware restored"),
        BootState::Trial => {
            log::info!("ota: new firmware on trial");
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(60)
                && longfred_app::net::CONN.try_get() != Some(ConnState::Connected)
            {
                Timer::after_secs(1).await;
            }
            if let Some(d) = super::overlay::digest()
                && let Err(e) = overlay_ok(u2, &d).await
            {
                log::error!(
                    "ota: driver overlay of the new firmware {e:?}: not confirmed, \
                     the next reset returns to the previous firmware",
                    e = Brief(&e)
                );
                return;
            }
        }
    }
    match ota::mark_booted(SharedNor::new(u2)).await {
        Ok(()) => log::info!("ota: firmware confirmed"),
        Err(()) => log::error!("ota: could not confirm the firmware (STATE)"),
    }
}

/// The overlay with `digest` is intact in U2 (three tries: U2 is shared).
async fn overlay_ok<F: NorFlash + 'static>(
    u2: &'static Mutex<NoopRawMutex, F>,
    digest: &[u8; 32],
) -> Result<(), LoadError> {
    let mut r = Err(LoadError::Flash);
    for _ in 0..3 {
        r = app_overlay::verify(&mut SharedNor::new(u2), digest).await;
        if r != Err(LoadError::Flash) {
            break;
        }
        Timer::after_secs(1).await;
    }
    r
}
