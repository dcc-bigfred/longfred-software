//! LongFred v1b board: descriptor, pin map and drivers (plan v1b §4).

pub mod controls;
pub mod display;
pub mod dongle;
pub mod flash;
pub mod i2c_bus;
pub mod inputs;
pub mod loconet;
pub mod pins;
pub mod power;
pub mod storage;
pub mod trng;
pub mod usb0;
pub mod usb1_host;
pub mod usbcfg;
pub mod variants;

pub use variants::DESCRIPTOR;
