//! OLED panel of the board; drawing lives in [`longfred_app::ui::render`].
//!
//! With `display-autodetect` the panel is probed on I²C first and driven on
//! SPI2 otherwise (`v1a/oled.md` §5); without it the panel is on the shared
//! I²C bus.

use embassy_executor::Spawner;
use longfred_app::ui::panel::Ssd13xx;

use crate::board::pins::PANEL_PROFILE;
use crate::input::i2c_bus::{SharedI2cBus, device};

/// Spawn the display task; `rotate_180` from the stored settings.
pub fn spawn(spawner: Spawner, i2c: &'static SharedI2cBus, rotate_180: bool) {
    crate::spawn_or_reset!(spawner, task(i2c, rotate_180), "display");
}

#[cfg(not(feature = "display-autodetect"))]
#[embassy_executor::task]
async fn task(i2c: &'static SharedI2cBus, rotate_180: bool) {
    use longfred_app::ui::panel::I2cPanel;
    let panel = Ssd13xx::new(I2cPanel::new(device(i2c)), rotate_180, PANEL_PROFILE);
    longfred_app::ui::render::run(panel).await;
}

#[cfg(feature = "display-autodetect")]
#[embassy_executor::task]
async fn task(i2c: &'static SharedI2cBus, rotate_180: bool) {
    match autodetect::panel(device(i2c)).await {
        Some(bus) => {
            log::info!("oled: {}", bus.kind());
            longfred_app::ui::render::run(Ssd13xx::new(bus, rotate_180, PANEL_PROFILE)).await;
        }
        None => log::error!("oled: SPI2 setup failed"),
    }
}

#[cfg(feature = "display-autodetect")]
mod autodetect {
    use esp_hal::Blocking;
    use esp_hal::gpio::{AnyPin, Input, InputConfig, Level, Output, OutputConfig, Pull};
    use esp_hal::spi::Mode;
    use esp_hal::spi::master::{Config, Spi};
    use esp_hal::time::Rate;
    use longfred_app::ui::panel::{AutoPanel, probe_i2c};

    use crate::board::pins;
    use crate::input::i2c_bus::AsyncI2c;

    /// SPI clock (SSD1306 `t_cycle` ≥ 100 ns → ≤ 10 MHz).
    const SPI_KHZ: u32 = 8_000;

    pub type Panel = AutoPanel<AsyncI2c, Spi<'static, Blocking>, Output<'static>, Output<'static>>;

    #[allow(unsafe_code)]
    fn output(gpio: u8, level: Level) -> Output<'static> {
        // SAFETY: display lines are reserved for this driver; single owner.
        Output::new(
            unsafe { AnyPin::steal(gpio) },
            level,
            OutputConfig::default(),
        )
    }

    /// Reset and probe the panel; `None` when SPI2 cannot be configured.
    #[allow(unsafe_code)]
    pub async fn panel(mut i2c: AsyncI2c) -> Option<Panel> {
        let cs = output(pins::DISPLAY_CS, Level::Low);
        let dc = output(pins::DISPLAY_DC, Level::Low);
        // SCK stays a low GPIO during the probe: no clock edge on an SPI panel.
        let sck = output(pins::DISPLAY_SCK, Level::Low);
        let mut rst = output(pins::DISPLAY_RST, Level::High);
        // BUSY (J5 e-ink only) floats without a module. The GPIO drivers
        // have no `Drop`: the pins keep their configuration (pull-down here,
        // RST driven high, SCK driven low in I²C mode).
        // SAFETY: as above.
        let _busy = Input::new(
            unsafe { AnyPin::steal(pins::DISPLAY_BUSY) },
            InputConfig::default().with_pull(Pull::Down),
        );
        if probe_i2c(&mut i2c, &mut rst).await {
            return Some(AutoPanel::i2c(i2c, cs, dc));
        }
        // SCK goes to SPI2 below.
        let _ = sck;
        let cfg = Config::default()
            .with_frequency(Rate::from_khz(SPI_KHZ))
            .with_mode(Mode::_0);
        // SAFETY: SPI2 and the display lines belong to this driver only.
        let spi = Spi::new(unsafe { esp_hal::peripherals::SPI2::steal() }, cfg)
            .ok()?
            .with_sck(unsafe { AnyPin::steal(pins::DISPLAY_SCK) })
            .with_mosi(unsafe { AnyPin::steal(pins::DISPLAY_MOSI) });
        Some(AutoPanel::spi(spi, cs, dc))
    }
}
