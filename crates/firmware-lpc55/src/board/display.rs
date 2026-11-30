//! J10 / J5 OLED on LongFred v1b: SPI/I²C autodetection and the two
//! [`PanelBus`] transports (plan v1b §6.5, `v1a/oled.md`).
//!
//! Lines: `/EPD_CS` `PIO0_4`, `/EPD_DC` `PIO1_27`, `/EPD_RST` `PIO1_31`,
//! `/EPD_SCK` `PIO0_6` (FC3 SCK), `/EPD_MOSI` `PIO0_3` (FC3 MOSI),
//! `/EPD_BUSY` `PIO0_19` (J5 only, floats without a module → pull-down).
//!
//! Detection: CS = DC = SCK = 0, reset pulse, probe I²C `0x3C`. ACK → the
//! jumpers route the panel to FC1 (I²C, CS/DC stay low: SA0 = 0). No ACK →
//! SPI mode 0 at 8 MHz on FC3.

use embassy_futures::yield_now;
use embassy_nxp::gpio::{Level, Output};
use embassy_nxp::pac;
use embassy_nxp::pac::iocon::vals::{PioDigimode, PioFunc, PioMode};
use embassy_nxp::peripherals::{PIO0_0, PIO0_3, PIO0_4, PIO0_6, PIO0_19, PIO1_27, PIO1_31, SPI3};
use embassy_nxp::spi::{self, Spi};
use embassy_nxp::{Blocking, Peri};
use embassy_time::{Duration, Timer};
use embedded_hal_async::i2c::I2c;
use longfred_app::ui::panel::{PanelBus, Ssd13xx};

/// SSD1306 I²C address with SA0 (`/EPD_DC`) low.
pub const OLED_I2C_ADDR: u8 = 0x3C;
/// SPI clock (SSD1306 `t_cycle` ≥ 100 ns → ≤ 10 MHz).
const SPI_HZ: u32 = 8_000_000;
/// Reset low time and wake-up time after reset.
const RESET_MS: u64 = 10;
/// Bytes per I²C write after the control byte.
const I2C_CHUNK: usize = 32;
/// Bytes per blocking SPI burst before yielding to other tasks (~128 µs).
const SPI_CHUNK: usize = 128;

/// Pins and FC3 for the display connector.
pub struct DisplayPins {
    pub spi: Peri<'static, SPI3>,
    pub cs: Peri<'static, PIO0_4>,
    pub dc: Peri<'static, PIO1_27>,
    pub rst: Peri<'static, PIO1_31>,
    pub sck: Peri<'static, PIO0_6>,
    pub mosi: Peri<'static, PIO0_3>,
    pub busy: Peri<'static, PIO0_19>,
    /// Free pin used to bring FC3 up (see [`SpiPanel::new`]).
    pub scratch_sck: Peri<'static, PIO0_0>,
}

/// Transport errors.
#[derive(Debug)]
pub enum PanelError<E> {
    I2c(E),
    Spi(spi::Error),
}

/// SSD1306 on the shared I²C bus.
pub struct I2cPanel<I> {
    i2c: I,
    _cs: Output<'static>,
    _dc: Output<'static>,
    _sck: Output<'static>,
}

impl<I: I2c> I2cPanel<I> {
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

/// SSD1306/SSD1315 on FC3 SPI (mode 0), GPIO CS and D/C.
pub struct SpiPanel {
    spi: Spi<'static, Blocking>,
    cs: Output<'static>,
    dc: Output<'static>,
}

impl SpiPanel {
    /// The `nxp-pac` metadata knows FC3 SCK only on `PIO0_0` (function 2), not on
    /// `PIO0_6` (function 1 in the `LPC55S6x` datasheet, table 3). FC3 is
    /// therefore brought up on the free `PIO0_0`, then IOCON routes SCK to
    /// `PIO0_6` and returns `PIO0_0` to a pulled-down GPIO input (same trick as
    /// the LocoNet TX). [DO WERYFIKACJI na płytce, B2.]
    fn new(
        fc3: Peri<'static, SPI3>,
        scratch_sck: Peri<'static, PIO0_0>,
        mosi: Peri<'static, PIO0_3>,
        cs: Output<'static>,
        dc: Output<'static>,
    ) -> Result<Self, spi::ConstructorError> {
        let mut cfg = spi::Config::default();
        cfg.frequency = SPI_HZ;
        let spi = Spi::new_blocking_txonly(fc3, scratch_sck, mosi, cfg)?;
        pac::IOCON.pio0(6).modify(|w| {
            w.set_mode(PioMode::Inactive);
            w.set_digimode(PioDigimode::Digital);
            w.set_func(PioFunc::Alt1);
        });
        pac::IOCON.pio0(0).modify(|w| {
            w.set_func(PioFunc::Alt0);
            w.set_mode(PioMode::PullDown);
        });
        Ok(Self { spi, cs, dc })
    }

    async fn write(&mut self, data_mode: bool, bytes: &[u8]) -> Result<(), spi::Error> {
        if data_mode {
            self.dc.set_high();
        } else {
            self.dc.set_low();
        }
        for chunk in bytes.chunks(SPI_CHUNK) {
            self.cs.set_low();
            let r = self
                .spi
                .blocking_write(chunk)
                .and_then(|()| self.spi.flush());
            self.cs.set_high();
            r?;
            yield_now().await;
        }
        Ok(())
    }
}

/// The transport found at start.
pub enum LpcPanel<I> {
    I2c(I2cPanel<I>),
    Spi(SpiPanel),
}

impl<I: I2c> PanelBus for LpcPanel<I> {
    type Error = PanelError<I::Error>;

    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        match self {
            Self::I2c(p) => p.write(0x00, bytes).await.map_err(PanelError::I2c),
            Self::Spi(p) => p.write(false, bytes).await.map_err(PanelError::Spi),
        }
    }

    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        match self {
            Self::I2c(p) => p.write(0x40, bytes).await.map_err(PanelError::I2c),
            Self::Spi(p) => p.write(true, bytes).await.map_err(PanelError::Spi),
        }
    }
}

fn digital_gpio(port: usize, pin: usize) {
    let iocon = if port == 0 {
        pac::IOCON.pio0(pin)
    } else {
        pac::IOCON.pio1(pin)
    };
    iocon.modify(|w| {
        w.set_func(PioFunc::Alt0);
        w.set_mode(PioMode::Inactive);
        w.set_digimode(PioDigimode::Digital);
    });
}

/// Reset the panel, probe I²C and build the matching transport.
///
/// # Errors
/// FC3 could not be configured (never expected at 8 MHz).
pub async fn detect<I: I2c>(
    mut i2c: I,
    pins: DisplayPins,
    rotate_180: bool,
) -> Result<Ssd13xx<LpcPanel<I>>, spi::ConstructorError> {
    for (port, pin) in [(0, 4), (1, 27), (1, 31), (0, 6)] {
        digital_gpio(port, pin);
    }
    let cs = Output::new(pins.cs, Level::Low);
    let dc = Output::new(pins.dc, Level::Low);
    let sck = Output::new(pins.sck, Level::Low);
    // `/EPD_BUSY` floats without a J5 module (§17 p. 4).
    pac::IOCON.pio0(19).modify(|w| {
        w.set_func(PioFunc::Alt0);
        w.set_mode(PioMode::PullDown);
        w.set_digimode(PioDigimode::Digital);
    });
    let _ = pins.busy;
    // R45 pulls RST high; drive the pulse and leave the pin driven high
    // (`Output` has no `Drop`, the GPIO keeps its state).
    let mut rst = Output::new(pins.rst, Level::Low);
    Timer::after(Duration::from_millis(RESET_MS)).await;
    rst.set_high();
    Timer::after(Duration::from_millis(RESET_MS)).await;

    let bus = if i2c.write(OLED_I2C_ADDR, &[0x00]).await.is_ok() {
        log::info!("oled: I2C at {OLED_I2C_ADDR:#04x}");
        LpcPanel::I2c(I2cPanel {
            i2c,
            _cs: cs,
            _dc: dc,
            _sck: sck,
        })
    } else {
        log::info!(
            "oled: no I2C ACK, using SPI (FC3, {} MHz)",
            SPI_HZ / 1_000_000
        );
        // `sck` (GPIO low) is handed to FC3 by IOCON in `SpiPanel::new`.
        let _ = sck;
        let mut cs = cs;
        cs.set_high();
        LpcPanel::Spi(SpiPanel::new(
            pins.spi,
            pins.scratch_sck,
            pins.mosi,
            cs,
            dc,
        )?)
    };
    Ok(Ssd13xx::new(bus, rotate_180))
}

/// `display.rotate_180` from NVS; waits up to 1 s for storage to load
/// (default orientation afterwards).
pub async fn persisted_rotation() -> bool {
    for _ in 0..50 {
        if let Some(rec) = longfred_app::storage::state::PERSIST_LOADED.try_get() {
            return rec.display.rotate_180;
        }
        Timer::after(Duration::from_millis(20)).await;
    }
    false
}
