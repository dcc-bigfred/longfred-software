//! Battery measurement on ESP32-C6 (ADC1). Publication: [`crate::power::state`].

pub use crate::power::state::{BATTERY, BatterySample};

use embassy_time::{Duration, Timer};
use esp_hal::analog::adc::{Adc, AdcCalBasic, AdcConfig, Attenuation};
use esp_hal::gpio::AnalogPin;
use esp_hal::peripherals::ADC1;

use crate::config::power;
use crate::power::state::{BatteryCurve, report_sample};

async fn run<PIN>(
    adc1: ADC1<'static>,
    battery_pin: PIN,
    charging_pin: Option<esp_hal::gpio::Input<'static>>,
) where
    PIN: AnalogPin + esp_hal::analog::adc::AdcChannel + 'static,
{
    if !power::USE_BATTERY_TEST {
        return;
    }

    let mut adc_config = AdcConfig::new();
    // Bias only (`AdcCalBasic`): without it the C6 clips before 12-bit truncation
    // and the reading sticks. Curve/line mapping returned 0 mV on TinyC6.
    // Result is raw counts, so `BATTERY_CONVERSION_FACTOR` is empirical.
    let mut pin = adc_config
        .enable_pin_with_cal::<PIN, AdcCalBasic<ADC1<'static>>>(battery_pin, Attenuation::_11dB);
    let mut adc = Adc::new(adc1, adc_config);
    log::info!(
        "battery: pack_mah={} charge_c={}",
        power::PACK_MAH,
        power::CHARGE_C
    );

    loop {
        let mut sum = 0u32;
        let mut count = 0u32;
        for _ in 0..power::ADC_READS {
            if let Ok(v) = nb::block!(adc.read_oneshot(&mut pin)) {
                if v == 0 {
                    continue;
                }
                sum += u32::from(v);
                count += 1;
            }
        }
        let charging = charging_pin.as_ref().is_some_and(|p| p.is_high());
        if count > 0 {
            let raw = u16::try_from(sum / count).unwrap_or(u16::MAX);
            report_sample(
                raw,
                power::BATTERY_CONVERSION_FACTOR,
                BatteryCurve::LIPO_3V2_4V2,
                charging,
            )
            .await;
        } else {
            log::info!("battery: no_nonzero_reads charging={charging}");
        }
        Timer::after(Duration::from_secs(power::BATTERY_POLL_S)).await;
    }
}

#[embassy_executor::task]
pub async fn task(
    adc1: ADC1<'static>,
    battery_pin: esp_hal::peripherals::GPIO4<'static>,
    vbus_pin: esp_hal::peripherals::GPIO10<'static>,
) {
    use esp_hal::gpio::{Input, InputConfig, Pull};
    let vbus = Input::new(vbus_pin, InputConfig::default().with_pull(Pull::Down));
    run(adc1, battery_pin, Some(vbus)).await;
}
