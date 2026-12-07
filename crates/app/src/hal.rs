//! Adapters between embedded-hal flavours.

use embedded_hal::i2c::I2c as BlockingI2cBus;
use embedded_hal_async::i2c::{ErrorType, I2c, Operation};

/// Blocking I²C device used through the async trait (ESP32-C6: one blocking
/// bus shared under a critical section, plan v1a D41). Every transaction
/// completes before the future first returns.
pub struct BlockingI2c<T>(pub T);

impl<T: ErrorType> ErrorType for BlockingI2c<T> {
    type Error = T::Error;
}

impl<T: BlockingI2cBus> I2c for BlockingI2c<T> {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        self.0.transaction(address, operations)
    }
}
