//! SSD1306 over the shared I²C bus; drawing lives in
//! [`longfred_app::ui::render`].

use embedded_hal::i2c::I2c;
use longfred_app::ui::panel::{PanelBus, Ssd13xx};

use crate::config::board;
use crate::input::i2c_bus::SharedI2cDevice;

/// SSD1306 on the shared I²C bus (address from [`board::OLED_I2C_ADDRESS`]).
pub struct I2cPanel {
    i2c: SharedI2cDevice,
    addr: u8,
}

/// Bytes per I²C write after the control byte.
const I2C_CHUNK: usize = 32;

impl I2cPanel {
    fn write(
        &mut self,
        control: u8,
        bytes: &[u8],
    ) -> Result<(), <SharedI2cDevice as embedded_hal::i2c::ErrorType>::Error> {
        let mut buf = [0u8; I2C_CHUNK + 1];
        buf[0] = control;
        for chunk in bytes.chunks(I2C_CHUNK) {
            buf[1..=chunk.len()].copy_from_slice(chunk);
            self.i2c.write(self.addr, &buf[..=chunk.len()])?;
        }
        Ok(())
    }
}

impl PanelBus for I2cPanel {
    type Error = <SharedI2cDevice as embedded_hal::i2c::ErrorType>::Error;

    async fn command(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(0x00, bytes)
    }

    async fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write(0x40, bytes)
    }
}

#[embassy_executor::task]
pub async fn task(i2c: SharedI2cDevice) {
    let panel = Ssd13xx::new(
        I2cPanel {
            i2c,
            addr: board::OLED_I2C_ADDRESS,
        },
        false,
    );
    longfred_app::ui::render::run(panel).await;
}
