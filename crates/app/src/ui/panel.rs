//! SSD1306 / SSD1315 driver over a [`PanelBus`] (I²C or SPI, plan v1b §6.5).
//!
//! Rendering draws into [`longfred_ui::panel::Framebuffer`]; [`Ssd13xx::flush`]
//! sends only the dirty window.

use longfred_ui::panel::{Framebuffer, ssd13xx};

/// Byte transport to the panel controller.
#[allow(async_fn_in_trait)]
pub trait PanelBus {
    /// Transport error (logged only).
    type Error: core::fmt::Debug;

    /// Send command bytes (I²C control byte 0x00 / SPI D/C low).
    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Send GDDRAM data (I²C control byte 0x40 / SPI D/C high).
    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
}

/// SSD1306-compatible panel controller.
pub struct Ssd13xx<B> {
    bus: B,
    rotate_180: bool,
}

impl<B: PanelBus> Ssd13xx<B> {
    #[must_use]
    pub const fn new(bus: B, rotate_180: bool) -> Self {
        Self { bus, rotate_180 }
    }

    /// Program the controller for `fb`'s height and schedule a full redraw.
    ///
    /// # Errors
    /// Transport error.
    pub async fn init(&mut self, fb: &mut Framebuffer) -> Result<(), B::Error> {
        let seq = ssd13xx::init_sequence(fb.height(), self.rotate_180);
        self.bus.command(&seq).await?;
        fb.mark_all_dirty();
        Ok(())
    }

    /// Panel on / off (RAM content is kept).
    ///
    /// # Errors
    /// Transport error.
    pub async fn set_display_on(&mut self, on: bool) -> Result<(), B::Error> {
        self.bus.command(&[ssd13xx::display_on(on)]).await
    }

    /// Send the dirty window of `fb`.
    ///
    /// # Errors
    /// Transport error (the window is lost; call [`Framebuffer::mark_all_dirty`]
    /// to resend everything).
    pub async fn flush(&mut self, fb: &mut Framebuffer) -> Result<(), B::Error> {
        let Some(w) = fb.take_dirty() else {
            return Ok(());
        };
        self.bus.command(&ssd13xx::window(w)).await?;
        for page in w.page0..=w.page1 {
            self.bus.data(fb.page_bytes(page, w.col0, w.col1)).await?;
        }
        Ok(())
    }

    /// Access the transport (e.g. to reconfigure pins).
    pub fn bus_mut(&mut self) -> &mut B {
        &mut self.bus
    }
}
