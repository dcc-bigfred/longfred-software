//! Shared FC1 I²C bus with a 50 ms transaction timeout and bus recovery
//! (plan v1b §6.1, 002 §5.6).
//!
//! After a timeout or a bus error (not a plain NACK, which is normal when
//! probing the OLED) the lines are taken over as GPIO: while SDA is held low
//! by a slave stuck mid-byte, SCL is pulsed up to 9 times, then a STOP is
//! generated and the IOCON settings of the I²C pins are restored.

use embassy_embedded_hal::shared_bus::I2cDeviceError;
use embassy_embedded_hal::shared_bus::asynch::i2c::I2cDevice;
use embassy_nxp::Async;
use embassy_nxp::i2c::{self, I2c};
use embassy_nxp::pac;
use embassy_nxp::pac::iocon::vals::{PioDigimode, PioFunc};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, with_timeout};
use embedded_hal_async::i2c::{Error as _, ErrorKind, ErrorType, Operation};

/// FC1 I²C behind an async mutex (all users run on the thread executor).
pub type I2cBus = Mutex<NoopRawMutex, I2c<'static, Async>>;

/// Transaction timeout (§6.1).
const TIMEOUT: Duration = Duration::from_millis(50);
/// `PIO0_13` = SDA, `PIO0_14` = SCL (GPIO port 0).
const SDA: usize = 13;
const SCL: usize = 14;
/// Half bit time of the recovery clock (~10 kHz at any core clock ≤ 150 MHz).
const HALF_BIT_CYCLES: u32 = 7_500;

/// Bus errors seen by the drivers.
#[derive(Debug)]
pub enum BusError {
    I2c(I2cDeviceError<i2c::Error>),
    Timeout,
}

impl embedded_hal_async::i2c::Error for BusError {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::I2c(e) => e.kind(),
            Self::Timeout => ErrorKind::Bus,
        }
    }
}

/// One user's handle to the shared bus.
pub struct RecoveringI2c {
    dev: I2cDevice<'static, NoopRawMutex, I2c<'static, Async>>,
    bus: &'static I2cBus,
}

impl RecoveringI2c {
    #[must_use]
    pub fn new(bus: &'static I2cBus) -> Self {
        Self {
            dev: I2cDevice::new(bus),
            bus,
        }
    }

    async fn recover(&self) {
        let _guard = self.bus.lock().await;
        unstick();
    }
}

impl ErrorType for RecoveringI2c {
    type Error = BusError;
}

impl embedded_hal_async::i2c::I2c for RecoveringI2c {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        match with_timeout(TIMEOUT, self.dev.transaction(address, operations)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                if !matches!(e.kind(), ErrorKind::NoAcknowledge(_)) {
                    self.recover().await;
                }
                Err(BusError::I2c(e))
            }
            Err(_) => {
                log::warn!("i2c: transaction to {address:#04x} timed out");
                self.recover().await;
                Err(BusError::Timeout)
            }
        }
    }
}

fn sda_high() -> bool {
    pac::GPIO.pin(0).read().port() & (1 << SDA) != 0
}

/// Open-drain emulation: low = output 0, high = input (2.2 k pull-ups).
fn drive_low(bit: usize) {
    pac::GPIO.clr(0).write(|w| w.set_clrp(1 << bit));
    pac::GPIO.dirset(0).write(|w| w.set_dirsetp(1 << bit));
}

fn release(bit: usize) {
    pac::GPIO.dirclr(0).write(|w| w.set_dirclrp(1 << bit));
}

fn half_bit() {
    cortex_m::asm::delay(HALF_BIT_CYCLES);
}

/// Free a bus held low by a slave, then restore the FC1 pin functions.
fn unstick() {
    let saved_sda = pac::IOCON.pio0(SDA).read();
    let saved_scl = pac::IOCON.pio0(SCL).read();
    release(SDA);
    release(SCL);
    for pin in [SDA, SCL] {
        pac::IOCON.pio0(pin).modify(|w| {
            w.set_func(PioFunc::Alt0);
            w.set_digimode(PioDigimode::Digital);
        });
    }
    half_bit();
    let mut pulses = 0;
    while !sda_high() && pulses < 9 {
        drive_low(SCL);
        half_bit();
        release(SCL);
        half_bit();
        pulses += 1;
    }
    // STOP: SDA low → high while SCL is high.
    drive_low(SDA);
    half_bit();
    release(SCL);
    half_bit();
    release(SDA);
    half_bit();
    let freed = sda_high();
    pac::IOCON.pio0(SDA).write_value(saved_sda);
    pac::IOCON.pio0(SCL).write_value(saved_scl);
    if freed {
        log::warn!("i2c: bus recovered ({pulses} SCL pulses)");
    } else {
        log::error!("i2c: SDA still low after recovery");
    }
}
