//! Which v1b firmware image this build is (plan v1b D33): one image per
//! Wi-Fi driver set, chosen by Cargo features —
//!
//! - `longfred-v1b` (default features): AIC8800;
//! - `longfred-v1b-rtl` (`--no-default-features --features image-rtl`):
//!   RTL8811AU / RTL8821AU;
//! - `longfred-v1b-ax` (`--features image-ax`): RTL8852BU / RTL8832BU.
//!
//! Every image recognises the other dongles and names the image to flash
//! ([`longfred_app::usb_port::UsbPortState::OtherImage`]).

use longfred_app::usb_port::V1bImage;
use longfred_app::usbcfg::Image;

/// This image.
pub const THIS: V1bImage = if cfg!(feature = "wifi-rtl8852b") {
    V1bImage::Ax
} else if cfg!(feature = "wifi-rtl8821a") && !cfg!(feature = "wifi-aic8800") {
    V1bImage::Rtl
} else {
    V1bImage::Base
};

const fn drivers() -> &'static str {
    match (
        cfg!(feature = "wifi-aic8800"),
        cfg!(feature = "wifi-rtl8821a"),
        cfg!(feature = "wifi-rtl8852b"),
    ) {
        (true, false, false) => "aic8800",
        (false, true, false) => "rtl8821a",
        (false, false, true) => "rtl8852b",
        (true, true, false) => "aic8800,rtl8821a",
        (false, true, true) => "rtl8821a,rtl8852b",
        (false, false, false) => "",
        _ => "aic8800,rtl8821a,rtl8852b",
    }
}

/// Reported over USB0 (`Hello`).
pub const IMAGE: Image = Image {
    name: THIS.name(),
    drivers: drivers(),
};
