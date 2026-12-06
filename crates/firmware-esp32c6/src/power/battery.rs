//! Battery measurement on ADC1; the board's [`PowerSource`] gives the percent
//! curve and the USB flag. Publication: [`crate::power::state`].

pub use crate::power::state::{BATTERY, BatterySample};

use embassy_time::{Duration, Timer};
use esp_hal::Blocking;
use esp_hal::analog::adc::{Adc, AdcCalBasic, AdcChannel, AdcConfig, AdcPin, Attenuation};
use esp_hal::gpio::AnalogPin;
use esp_hal::peripherals::ADC1;
use longfred_app::power::source::PowerSource;

use crate::board::pins::BatteryAdcPin;
use crate::config::power;
use crate::power::state::report_sample;

/// ADC1 in one-shot mode (one owner: this task).
pub type Adc1 = Adc<'static, ADC1<'static>, Blocking>;
/// Bias calibration only (`AdcCalBasic`): without it the C6 clips before 12-bit
/// truncation and the reading sticks; the curve/line schemes returned 0 mV on
/// TinyC6. The result is raw counts, so `BATTERY_CONVERSION_FACTOR` is
/// empirical.
pub type Cal = AdcCalBasic<ADC1<'static>>;
/// A pin enabled on ADC1 at 11 dB.
pub type Pin<P> = AdcPin<P, ADC1<'static>, Cal>;

/// Enable `pin` on ADC1 at 11 dB (0 … ~3.1 V).
pub fn enable<P: AdcChannel + AnalogPin>(cfg: &mut AdcConfig<ADC1<'static>>, pin: P) -> Pin<P> {
    cfg.enable_pin_with_cal::<P, Cal>(pin, Attenuation::_11dB)
}

/// Average of [`power::ADC_READS`] non-zero conversions.
pub fn read_average<P: AdcChannel>(adc: &mut Adc1, pin: &mut Pin<P>) -> Option<u16> {
    let mut sum = 0u32;
    let mut count = 0u32;
    for _ in 0..power::ADC_READS {
        if let Ok(v) = nb::block!(adc.read_oneshot(pin))
            && v != 0
        {
            sum += u32::from(v);
            count += 1;
        }
    }
    (count > 0).then(|| u16::try_from(sum / count).unwrap_or(u16::MAX))
}

/// Battery task body. `between` runs for [`power::BATTERY_POLL_S`] between
/// two samples with the ADC (Li-Po: USB-C CC lines); `cfg` already holds
/// its pins.
#[allow(unsafe_code)]
pub async fn run<S: PowerSource>(
    source: S,
    mut cfg: AdcConfig<ADC1<'static>>,
    mut between: impl AsyncFnMut(&mut Adc1, Duration),
) -> ! {
    // SAFETY: the battery ADC pin is reserved for this task; single owner.
    let mut vbat = enable(&mut cfg, unsafe { BatteryAdcPin::steal() });
    // SAFETY: ADC1 is used by this task only.
    let mut adc = Adc::new(unsafe { ADC1::steal() }, cfg);
    // Board inputs (Li-Po: USB-C CC lines) once before the first sample.
    between(&mut adc, Duration::from_ticks(0)).await;
    loop {
        let charging = source.charging();
        match read_average(&mut adc, &mut vbat) {
            Some(raw) => {
                report_sample(raw, power::BATTERY_CONVERSION_FACTOR, S::CURVE, charging).await;
            }
            None => log::info!("battery: no_nonzero_reads charging={charging}"),
        }
        between(&mut adc, Duration::from_secs(power::BATTERY_POLL_S)).await;
    }
}

/// Plain wait between samples (no other ADC work).
pub async fn idle(_: &mut Adc1, period: Duration) {
    Timer::after(period).await;
}
