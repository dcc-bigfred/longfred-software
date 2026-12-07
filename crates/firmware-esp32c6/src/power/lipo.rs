//! Li-Po charged by the SGM41511 (plan v1a D44): the shared charger driver on
//! the I²C bus and the USB-C CC lines on ADC1, which set its input current
//! limit (`longfred_app::power::charger`).

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::analog::adc::AdcConfig;
use longfred_app::power::charger::on_cc_sample;
use longfred_app::power::source::ChargerLipo;

use super::battery::{self, Adc1, Pin};
use crate::board::pins::{Cc1AdcPin, Cc2AdcPin};
use crate::config::power;
use crate::input::i2c_bus::{AsyncI2c, SharedI2cBus, device};

/// CC re-check period (the charger follows within its 1 s poll).
const CC_PERIOD: Duration = Duration::from_secs(1);
/// ADC counts → mV at the pin (11 dB, raw counts like the battery; same
/// empirical scale as the battery factor without its divider).
/// [DO WERYFIKACJI, V3: an unclear CC level falls back to 500 mA.]
const CC_MV_PER_COUNT: f32 = power::BATTERY_CONVERSION_FACTOR / DIVIDER;
/// Battery divider R7 442 k / R8 160 k.
const DIVIDER: f32 = (442.0 + 160.0) / 160.0;

#[embassy_executor::task]
async fn charger_task(i2c: AsyncI2c) {
    longfred_app::power::charger::run(i2c, power::PACK_MAH, power::CHARGE_C).await;
}

#[embassy_executor::task]
#[allow(unsafe_code)]
async fn battery_task() {
    let mut cfg = AdcConfig::new();
    // SAFETY: the CC pins are reserved for this task; single owner.
    let mut cc1 = battery::enable(&mut cfg, unsafe { Cc1AdcPin::steal() });
    let mut cc2 = battery::enable(&mut cfg, unsafe { Cc2AdcPin::steal() });
    // At least one CC sample per call: `run` calls this with a zero period
    // before the first battery sample, so USB is known before a cell-less
    // ~0 % reading could put the handset to sleep.
    battery::run(ChargerLipo, cfg, async |adc: &mut Adc1, period| {
        let end = Instant::now() + period;
        loop {
            sample_cc(adc, &mut cc1, &mut cc2);
            if Instant::now() >= end {
                break;
            }
            Timer::after(CC_PERIOD).await;
        }
    })
    .await;
}

fn to_mv(raw: Option<u16>) -> u16 {
    let mv = f32::from(raw.unwrap_or(0)) * CC_MV_PER_COUNT;
    // Bounded by the 12-bit ADC: ≤ 4095 × 0.46 mV.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mv = mv as u16;
    mv
}

fn sample_cc(adc: &mut Adc1, cc1: &mut Pin<Cc1AdcPin>, cc2: &mut Pin<Cc2AdcPin>) {
    let mv1 = to_mv(battery::read_average(adc, cc1));
    let mv2 = to_mv(battery::read_average(adc, cc2));
    on_cc_sample(mv1, mv2);
}

/// Spawn the charger and the battery / CC measurement.
pub fn spawn(spawner: Spawner, i2c: &'static SharedI2cBus) {
    log::info!(
        "battery: Li-Po, pack_mah={} charge_c={}",
        power::PACK_MAH,
        longfred_proto::fmt::Fixed::new(power::CHARGE_C, 2)
    );
    crate::spawn_or_reset!(spawner, charger_task(device(i2c)), "charger");
    crate::spawn_or_reset!(spawner, battery_task(), "battery");
}
