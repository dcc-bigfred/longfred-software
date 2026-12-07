//! SSD1306 / SSD1315 driver over a [`PanelBus`] (I²C or SPI, plan v1b §6.5).
//!
//! Rendering draws into [`longfred_ui::panel::Framebuffer`]; [`Ssd13xx::flush`]
//! sends only the dirty window.
//!
//! The transports are generic over embedded-hal, so every board uses the same
//! code: [`I2cPanel`] (MarkWTech, J10 with the I²C jumpers), [`SpiPanel`]
//! (J10 / J9 in 4-wire SPI) and [`AutoPanel`], the one [`probe_i2c`] picked
//! at start on the LongFred boards (`v1a/oled.md` §5).

use embassy_futures::yield_now;
use embassy_time::{Duration, Timer};
use embedded_hal::digital::OutputPin;
use embedded_hal::spi::SpiBus;
use embedded_hal_async::i2c::I2c;
use longfred_ui::panel::{Framebuffer, ssd13xx};

pub use longfred_ui::panel::ssd13xx::PanelProfile;

/// SSD1306 I²C address with SA0 (`/EPD_DC` on the LongFred boards) low.
pub const OLED_I2C_ADDR: u8 = 0x3C;
/// Reset low time and wake-up time after reset.
const RESET: Duration = Duration::from_millis(10);
/// Bytes per I²C write after the control byte.
const I2C_CHUNK: usize = 32;
/// Bytes per blocking SPI burst before yielding to other tasks
/// (~128 µs at 8 MHz).
const SPI_CHUNK: usize = 128;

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
    profile: PanelProfile,
}

impl<B: PanelBus> Ssd13xx<B> {
    #[must_use]
    pub const fn new(bus: B, rotate_180: bool, profile: PanelProfile) -> Self {
        Self {
            bus,
            rotate_180,
            profile,
        }
    }

    /// Program the controller for `fb`'s height and schedule a full redraw.
    ///
    /// # Errors
    /// Transport error.
    pub async fn init(&mut self, fb: &mut Framebuffer) -> Result<(), B::Error> {
        let seq = ssd13xx::init_sequence(fb.height(), self.rotate_180, self.profile);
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

/// SSD1306 at [`OLED_I2C_ADDR`] on an I²C bus.
pub struct I2cPanel<I> {
    i2c: I,
}

impl<I: I2c> I2cPanel<I> {
    #[must_use]
    pub const fn new(i2c: I) -> Self {
        Self { i2c }
    }

    async fn write(&mut self, control: u8, bytes: &[u8]) -> Result<(), I::Error> {
        let mut buf = [0u8; I2C_CHUNK + 1];
        buf[0] = control;
        for chunk in bytes.chunks(I2C_CHUNK) {
            buf[1..=chunk.len()].copy_from_slice(chunk);
            self.i2c.write(OLED_I2C_ADDR, &buf[..=chunk.len()]).await?;
        }
        Ok(())
    }
}

impl<I: I2c> PanelBus for I2cPanel<I> {
    type Error = I::Error;

    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(0x00, bytes).await
    }

    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(0x40, bytes).await
    }
}

/// SSD1306 / SSD1315 in 4-wire SPI (mode 0): GPIO chip select and D/C.
pub struct SpiPanel<S, CS, DC> {
    spi: S,
    cs: CS,
    dc: DC,
}

impl<S: SpiBus, CS: OutputPin, DC: OutputPin> SpiPanel<S, CS, DC> {
    /// `cs` should already be high (deselected).
    #[must_use]
    pub const fn new(spi: S, cs: CS, dc: DC) -> Self {
        Self { spi, cs, dc }
    }

    async fn write(&mut self, data_mode: bool, bytes: &[u8]) -> Result<(), S::Error> {
        // GPIO writes on these boards cannot fail (`Infallible`).
        let _ = self.dc.set_state(data_mode.into());
        for chunk in bytes.chunks(SPI_CHUNK) {
            let _ = self.cs.set_low();
            let r = match self.spi.write(chunk) {
                Ok(()) => self.spi.flush(),
                Err(e) => Err(e),
            };
            let _ = self.cs.set_high();
            r?;
            yield_now().await;
        }
        Ok(())
    }
}

impl<S: SpiBus, CS: OutputPin, DC: OutputPin> PanelBus for SpiPanel<S, CS, DC> {
    type Error = S::Error;

    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(false, bytes).await
    }

    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(true, bytes).await
    }
}

/// Transport errors of [`AutoPanel`].
#[derive(Debug)]
pub enum PanelError<EI, ES> {
    I2c(EI),
    Spi(ES),
}

/// The transport found by [`probe_i2c`].
pub enum AutoPanel<I, S, CS, DC> {
    /// The jumpers route the panel to I²C. CS and D/C (SA0) stay driven low.
    I2c {
        panel: I2cPanel<I>,
        cs: CS,
        dc: DC,
    },
    Spi(SpiPanel<S, CS, DC>),
}

impl<I: I2c, S: SpiBus, CS: OutputPin, DC: OutputPin> AutoPanel<I, S, CS, DC> {
    /// I²C transport; keeps `cs` and `dc` (low) so they stay driven.
    #[must_use]
    pub const fn i2c(i2c: I, cs: CS, dc: DC) -> Self {
        Self::I2c {
            panel: I2cPanel::new(i2c),
            cs,
            dc,
        }
    }

    /// SPI transport; `cs` is raised (deselected).
    pub fn spi(spi: S, mut cs: CS, dc: DC) -> Self {
        let _ = cs.set_high();
        Self::Spi(SpiPanel::new(spi, cs, dc))
    }

    /// Transport name for the log.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::I2c { .. } => "I2C",
            Self::Spi(_) => "SPI",
        }
    }
}

impl<I: I2c, S: SpiBus, CS: OutputPin, DC: OutputPin> PanelBus for AutoPanel<I, S, CS, DC> {
    type Error = PanelError<I::Error, S::Error>;

    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        match self {
            Self::I2c { panel, .. } => panel.command(bytes).await.map_err(PanelError::I2c),
            Self::Spi(p) => p.command(bytes).await.map_err(PanelError::Spi),
        }
    }

    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        match self {
            Self::I2c { panel, .. } => panel.data(bytes).await.map_err(PanelError::I2c),
            Self::Spi(p) => p.data(bytes).await.map_err(PanelError::Spi),
        }
    }
}

/// Reset the panel and probe I²C (`v1a/oled.md` §5): `true` = the panel
/// answered at [`OLED_I2C_ADDR`] (I²C jumpers), `false` = use SPI.
///
/// Before the call CS, D/C and SCK must be driven low and SCK must stay a
/// GPIO, so the probe produces no clock edge on an SPI panel.
pub async fn probe_i2c<I: I2c, R: OutputPin>(i2c: &mut I, rst: &mut R) -> bool {
    let _ = rst.set_low();
    Timer::after(RESET).await;
    let _ = rst.set_high();
    Timer::after(RESET).await;
    i2c.write(OLED_I2C_ADDR, &[0x00]).await.is_ok()
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::cell::RefCell;
    use core::convert::Infallible;
    use std::rc::Rc;
    use std::vec::Vec;

    use embedded_hal::digital::ErrorType as PinErrorType;
    use embedded_hal::spi::ErrorType as SpiErrorType;
    use embedded_hal_async::i2c::{ErrorKind, ErrorType as I2cErrorType, Operation};

    use super::*;

    /// Everything the mocks saw, in order.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Ev {
        Pin(&'static str, bool),
        I2c(u8, Vec<u8>),
        Spi(Vec<u8>),
    }

    type Log = Rc<RefCell<Vec<Ev>>>;

    struct Pin(&'static str, Log);
    impl PinErrorType for Pin {
        type Error = Infallible;
    }
    impl OutputPin for Pin {
        fn set_low(&mut self) -> Result<(), Infallible> {
            self.1.borrow_mut().push(Ev::Pin(self.0, false));
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            self.1.borrow_mut().push(Ev::Pin(self.0, true));
            Ok(())
        }
    }

    struct Bus {
        log: Log,
        ack: bool,
    }
    impl I2cErrorType for Bus {
        type Error = ErrorKind;
    }
    impl I2c for Bus {
        async fn transaction(
            &mut self,
            addr: u8,
            ops: &mut [Operation<'_>],
        ) -> Result<(), ErrorKind> {
            if !self.ack {
                return Err(ErrorKind::Other);
            }
            for op in ops {
                if let Operation::Write(b) = op {
                    self.log.borrow_mut().push(Ev::I2c(addr, b.to_vec()));
                }
            }
            Ok(())
        }
    }

    struct Spi(Log);
    impl SpiErrorType for Spi {
        type Error = Infallible;
    }
    impl SpiBus for Spi {
        fn read(&mut self, _: &mut [u8]) -> Result<(), Infallible> {
            Ok(())
        }
        fn write(&mut self, w: &[u8]) -> Result<(), Infallible> {
            self.0.borrow_mut().push(Ev::Spi(w.to_vec()));
            Ok(())
        }
        fn transfer(&mut self, _: &mut [u8], _: &[u8]) -> Result<(), Infallible> {
            Ok(())
        }
        fn transfer_in_place(&mut self, _: &mut [u8]) -> Result<(), Infallible> {
            Ok(())
        }
        fn flush(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
    }

    fn block_on<F: core::future::Future>(f: F) -> F::Output {
        embassy_futures::block_on(f)
    }

    #[test]
    fn probe_resets_then_writes_control_byte() {
        let log = Log::default();
        let mut bus = Bus {
            log: log.clone(),
            ack: true,
        };
        let mut rst = Pin("rst", log.clone());
        assert!(block_on(probe_i2c(&mut bus, &mut rst)));
        assert_eq!(
            *log.borrow(),
            [
                Ev::Pin("rst", false),
                Ev::Pin("rst", true),
                Ev::I2c(OLED_I2C_ADDR, std::vec![0x00]),
            ]
        );
        let mut nack = Bus { log, ack: false };
        assert!(!block_on(probe_i2c(&mut nack, &mut rst)));
    }

    #[test]
    fn i2c_control_bytes_and_chunks() {
        let log = Log::default();
        let mut p = I2cPanel::new(Bus {
            log: log.clone(),
            ack: true,
        });
        block_on(p.command(&[0xAE])).ok();
        block_on(p.data(&[7; 40])).ok();
        let l = log.borrow();
        assert_eq!(l[0], Ev::I2c(OLED_I2C_ADDR, std::vec![0x00, 0xAE]));
        let Ev::I2c(_, first) = &l[1] else {
            unreachable!()
        };
        assert_eq!((first[0], first.len()), (0x40, 33));
        let Ev::I2c(_, second) = &l[2] else {
            unreachable!()
        };
        assert_eq!((second[0], second.len()), (0x40, 9));
    }

    #[test]
    fn spi_dc_and_cs_framing() {
        let log = Log::default();
        let mut p: AutoPanel<Bus, Spi, Pin, Pin> = AutoPanel::spi(
            Spi(log.clone()),
            Pin("cs", log.clone()),
            Pin("dc", log.clone()),
        );
        assert_eq!(p.kind(), "SPI");
        log.borrow_mut().clear();
        block_on(p.command(&[0xAF])).ok();
        block_on(p.data(&[1; 130])).ok();
        let l = log.borrow();
        assert_eq!(
            l[..4],
            [
                Ev::Pin("dc", false),
                Ev::Pin("cs", false),
                Ev::Spi(std::vec![0xAF]),
                Ev::Pin("cs", true),
            ]
        );
        assert_eq!(l[4], Ev::Pin("dc", true));
        assert_eq!(l[6], Ev::Spi(std::vec![1; SPI_CHUNK]));
        assert_eq!(l[9], Ev::Spi(std::vec![1; 2]));
    }
}
