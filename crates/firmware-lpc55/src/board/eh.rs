//! embedded-hal 1.0 adapters for the `embassy-nxp` GPIO and SPI drivers, so the
//! shared drivers of `longfred-app` (panel transports, debounced buttons)
//! run on LPC55S69 unchanged.

use core::convert::Infallible;

use embassy_nxp::Blocking;
use embassy_nxp::gpio::{Input, Level, Output};
use embassy_nxp::spi::Spi;
use embassy_time::{Duration, Timer};
use embedded_hal::digital::{ErrorType, InputPin, OutputPin};
use embedded_hal::spi::{self, SpiBus};
use embedded_hal_async::digital::Wait;

/// Poll period when no PINT channel is free (`wait_*` returns `None`).
const NO_PINT_POLL: Duration = Duration::from_millis(10);

/// GPIO input with PINT edge waits.
pub struct EhInput(pub Input<'static>);

/// GPIO output.
pub struct EhOutput(pub Output<'static>);

/// Transmit-only blocking SPI (FLEXCOMM).
pub struct EhSpi(pub Spi<'static, Blocking>);

impl ErrorType for EhInput {
    type Error = Infallible;
}

impl InputPin for EhInput {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.read() == Level::High)
    }

    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.read() == Level::Low)
    }
}

/// `None` from a PINT wait = no free channel: fall back to a short sleep, the
/// caller re-reads the level.
async fn pint(wait: Option<()>) -> Result<(), Infallible> {
    if wait.is_none() {
        Timer::after(NO_PINT_POLL).await;
    }
    Ok(())
}

impl Wait for EhInput {
    async fn wait_for_high(&mut self) -> Result<(), Infallible> {
        while self.0.read() == Level::Low {
            pint(self.0.wait_for_high().await).await?;
        }
        Ok(())
    }

    async fn wait_for_low(&mut self) -> Result<(), Infallible> {
        while self.0.read() == Level::High {
            pint(self.0.wait_for_low().await).await?;
        }
        Ok(())
    }

    async fn wait_for_rising_edge(&mut self) -> Result<(), Infallible> {
        pint(self.0.wait_for_rising_edge().await).await
    }

    async fn wait_for_falling_edge(&mut self) -> Result<(), Infallible> {
        pint(self.0.wait_for_falling_edge().await).await
    }

    async fn wait_for_any_edge(&mut self) -> Result<(), Infallible> {
        pint(self.0.wait_for_any_edge().await).await
    }
}

impl ErrorType for EhOutput {
    type Error = Infallible;
}

impl OutputPin for EhOutput {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.set_low();
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.set_high();
        Ok(())
    }
}

impl spi::ErrorType for EhSpi {
    type Error = spi::ErrorKind;
}

fn spi_err(_: embassy_nxp::spi::Error) -> spi::ErrorKind {
    spi::ErrorKind::Other
}

impl SpiBus for EhSpi {
    fn read(&mut self, words: &mut [u8]) -> Result<(), spi::ErrorKind> {
        self.0.blocking_read(words).map_err(spi_err)
    }

    fn write(&mut self, words: &[u8]) -> Result<(), spi::ErrorKind> {
        self.0.blocking_write(words).map_err(spi_err)
    }

    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), spi::ErrorKind> {
        self.0.blocking_transfer(read, write).map_err(spi_err)
    }

    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), spi::ErrorKind> {
        self.0.blocking_transfer_in_place(words).map_err(spi_err)
    }

    fn flush(&mut self) -> Result<(), spi::ErrorKind> {
        self.0.flush().map_err(spi_err)
    }
}
