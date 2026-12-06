//! LongFred v1b board: descriptor, pin map and drivers (plan v1b §4).

#[cfg(feature = "wifi-aic8800")]
pub mod aic_dongle;
#[cfg(feature = "wifi-rtl8852b")]
pub mod ax_dongle;
pub mod controls;
pub mod display;
pub mod dongle;
pub mod eh;
pub mod fault;
pub mod flash;
pub mod i2c_bus;
pub mod image;
pub mod loconet;
pub mod ota;
pub mod overlay;
pub mod pins;
pub mod power;
#[cfg(feature = "wifi-rtl8821a")]
pub mod rtl_dongle;
pub mod storage;
pub mod trng;
pub mod usb0;
pub mod usb1_host;
pub mod usbcfg;
pub mod variants;
pub mod wifi;

pub use variants::DESCRIPTOR;
