//! J10 / J5 OLED on LongFred v1b: pins and the LPC55 side of the SPI/I²C
//! autodetection (plan v1b §6.5, `v1a/oled.md`). The transports and the probe
//! are shared (`longfred_app::ui::panel`).
//!
//! Lines: `/EPD_CS` `PIO0_4`, `/EPD_DC` `PIO1_27`, `/EPD_RST` `PIO1_31`,
//! `/EPD_SCK` `PIO0_6` (FC3 SCK), `/EPD_MOSI` `PIO0_3` (FC3 MOSI),
//! `/EPD_BUSY` `PIO0_19` (J5 only, floats without a module → pull-down).

use embassy_nxp::Peri;
use embassy_nxp::gpio::{Level, Output};
use embassy_nxp::pac;
use embassy_nxp::pac::iocon::vals::{PioDigimode, PioFunc, PioMode};
use embassy_nxp::peripherals::{PIO0_0, PIO0_3, PIO0_4, PIO0_6, PIO0_19, PIO1_27, PIO1_31, SPI3};
use embassy_nxp::spi::{self, Spi};
use embassy_time::{Duration, Timer};
use embedded_hal_async::i2c::I2c;
use longfred_app::ui::panel::{AutoPanel, PanelProfile, Ssd13xx, probe_i2c};

use super::eh::{EhOutput, EhSpi};

/// SPI clock (SSD1306 `t_cycle` ≥ 100 ns → ≤ 10 MHz).
const SPI_HZ: u32 = 8_000_000;

/// Pins and FC3 for the display connector.
pub struct DisplayPins {
    pub spi: Peri<'static, SPI3>,
    pub cs: Peri<'static, PIO0_4>,
    pub dc: Peri<'static, PIO1_27>,
    pub rst: Peri<'static, PIO1_31>,
    pub sck: Peri<'static, PIO0_6>,
    pub mosi: Peri<'static, PIO0_3>,
    pub busy: Peri<'static, PIO0_19>,
    /// Free pin used to bring FC3 up (see [`fc3_spi`]).
    pub scratch_sck: Peri<'static, PIO0_0>,
}

/// Panel transport of v1b.
pub type LpcPanel<I> = AutoPanel<I, EhSpi, EhOutput, EhOutput>;

/// The `nxp-pac` metadata knows FC3 SCK only on `PIO0_0` (function 2), not on
/// `PIO0_6` (function 1 in the `LPC55S6x` datasheet, table 3). FC3 is
/// therefore brought up on the free `PIO0_0`, then IOCON routes SCK to
/// `PIO0_6` and returns `PIO0_0` to a pulled-down GPIO input (same trick as
/// the LocoNet TX). [DO WERYFIKACJI na płytce, B2.]
fn fc3_spi(
    fc3: Peri<'static, SPI3>,
    scratch_sck: Peri<'static, PIO0_0>,
    mosi: Peri<'static, PIO0_3>,
) -> Result<EhSpi, spi::ConstructorError> {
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
    Ok(EhSpi(spi))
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
    let cs = EhOutput(Output::new(pins.cs, Level::Low));
    let dc = EhOutput(Output::new(pins.dc, Level::Low));
    // SCK stays a low GPIO during the probe; `Output` has no `Drop`, so the
    // pin keeps its state until IOCON hands it to FC3.
    let _sck = Output::new(pins.sck, Level::Low);
    // `/EPD_BUSY` floats without a J5 module (§17 p. 4).
    pac::IOCON.pio0(19).modify(|w| {
        w.set_func(PioFunc::Alt0);
        w.set_mode(PioMode::PullDown);
        w.set_digimode(PioDigimode::Digital);
    });
    let _ = pins.busy;
    // R45 pulls RST high; the pin stays driven high after the pulse.
    let mut rst = EhOutput(Output::new(pins.rst, Level::High));

    let bus = if probe_i2c(&mut i2c, &mut rst).await {
        LpcPanel::i2c(i2c, cs, dc)
    } else {
        LpcPanel::spi(fc3_spi(pins.spi, pins.scratch_sck, pins.mosi)?, cs, dc)
    };
    log::info!("oled: {}", bus.kind());
    Ok(Ssd13xx::new(bus, rotate_180, PanelProfile::InternalPump))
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
