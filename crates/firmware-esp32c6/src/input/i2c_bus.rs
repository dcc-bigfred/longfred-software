//! Shared blocking I²C bus: OLED (I²C mode), TCA9555 expanders, SGM41511.
//!
//! Blocking (not async) on purpose, under a critical-section mutex; the shared
//! async drivers of `longfred-app` use it through
//! [`longfred_app::hal::BlockingI2c`] (plan v1a D41). `SoftwareTimeout` bounds
//! NACKs so a missing device cannot stall the bus.

use core::cell::RefCell;

use embassy_embedded_hal::shared_bus::blocking::i2c::I2cDevice;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use esp_hal::Blocking;
use esp_hal::gpio::AnyPin;
use esp_hal::i2c::master::{Config, I2c, Instance, SoftwareTimeout};
use esp_hal::time::{Duration, Rate};
use longfred_app::hal::BlockingI2c;
use static_cell::StaticCell;

use crate::config::board;

pub type SharedI2cBus = Mutex<CriticalSectionRawMutex, RefCell<I2c<'static, Blocking>>>;
pub type SharedI2cDevice = I2cDevice<'static, CriticalSectionRawMutex, I2c<'static, Blocking>>;
/// A device on the shared bus behind the async I²C trait.
pub type AsyncI2c = BlockingI2c<SharedI2cDevice>;

static I2C_BUS: StaticCell<SharedI2cBus> = StaticCell::new();

/// Builds blocking I²C on `I2C0` and stores it in a static mutex.
///
/// # Safety
///
/// Steals `I2C_SDA` / `I2C_SCL`. Call once from `main` before the I²C tasks start.
///
/// # Panics
///
/// The I²C configuration is rejected (constant, valid at 400 kHz).
#[allow(clippy::unwrap_used, unsafe_code)]
pub fn init(i2c: impl Instance + 'static) -> &'static SharedI2cBus {
    let cfg = Config::default()
        .with_frequency(Rate::from_khz(board::I2C_FREQ_KHZ))
        .with_software_timeout(SoftwareTimeout::Transaction(Duration::from_millis(50)));
    let bus = I2c::new(i2c, cfg)
        .unwrap()
        // SAFETY: I2C pins are reserved for this shared bus; single init from `main`.
        .with_sda(unsafe { AnyPin::steal(crate::board::pins::I2C_SDA) })
        .with_scl(unsafe { AnyPin::steal(crate::board::pins::I2C_SCL) });
    I2C_BUS.init(Mutex::new(RefCell::new(bus)))
}

/// A device handle on the shared bus for an async driver.
#[must_use]
pub fn device(bus: &'static SharedI2cBus) -> AsyncI2c {
    BlockingI2c(I2cDevice::new(bus))
}
