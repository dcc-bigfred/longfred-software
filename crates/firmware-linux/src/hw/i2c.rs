//! The I²C bus as the drivers see it.

use embedded_hal_async::i2c::{ErrorKind, ErrorType, I2c, NoAcknowledgeSource, Operation};

use super::Hw;

/// Handle on the bus; copies share the one board.
#[derive(Clone, Copy)]
pub struct FakeI2c(&'static Hw);

impl FakeI2c {
    pub const fn new(hw: &'static Hw) -> Self {
        Self(hw)
    }
}

impl ErrorType for FakeI2c {
    type Error = ErrorKind;
}

impl I2c for FakeI2c {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        if self.0.i2c(address, operations) {
            Ok(())
        } else {
            Err(ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address))
        }
    }
}
