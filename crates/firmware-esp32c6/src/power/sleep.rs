//! Deep sleep with GPIO wake (LP pin).

use esp_hal::gpio::RtcPinWithResistors;
use esp_hal::rtc_cntl::Rtc;
use esp_hal::rtc_cntl::sleep::{Ext1WakeupSource, WakeupLevel};

pub use crate::power::state::{SLEEP_CTRL, SleepReason, begin_sleep, unblank_display};

#[embassy_executor::task]
pub async fn task(
    lpwr: esp_hal::peripherals::LPWR<'static>,
    mut wake_gpio: esp_hal::peripherals::GPIO0<'static>,
) {
    loop {
        // Shows the sleep screen and switches the panel off (plan v1a D48).
        let _reason = crate::power::state::wait_for_sleep().await;

        // `Ext1WakeupSource` only holds the pad: the RTC pull-up keeps the
        // wake line high in sleep (LongFred v1a has no external pull-up).
        wake_gpio.rtcio_pullup(true);
        let pin_slot: (&mut dyn RtcPinWithResistors, WakeupLevel) =
            (&mut wake_gpio, WakeupLevel::Low);
        let mut pins = [pin_slot];
        let wake = Ext1WakeupSource::new(&mut pins);
        let mut rtc = Rtc::new(lpwr);
        rtc.sleep_deep(&[&wake]);
    }
}
