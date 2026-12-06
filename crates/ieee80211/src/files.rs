//! Firmware files of a Wi-Fi dongle (the `LFAB` container in U2, plan v1b
//! D13/D31), looked up by name by either driver.

/// Files of the `LFAB` container (or any other store).
#[allow(async_fn_in_trait)]
pub trait FirmwareFiles {
    type Error: core::fmt::Debug;

    /// Size of `name`, `None` when absent.
    async fn size(&mut self, name: &str) -> Result<Option<u32>, Self::Error>;

    /// Read `buf.len()` bytes of `name` at `offset`.
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), Self::Error>;
}
