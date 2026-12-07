//! Battery, USB and sleep: what the ADC and the LP wake pin do on the handset.

use embassy_time::{Duration, Timer};
use longfred_app::power::charger::on_cc_sample;
use longfred_app::power::source::{ChargerLipo, PowerSource};
use longfred_app::power::state::{BatteryCurve, report_sample};
use longfred_build_support::{CHARGE_C_DEFAULT, PACK_MAH_DEFAULT};

use crate::hw::Hw;
use crate::hw::i2c::FakeI2c;
use crate::hw::pin::Line;

/// Period of the battery samples, as in the firmware.
const SAMPLE_PERIOD: Duration = Duration::from_secs(longfred_app::config::power::BATTERY_POLL_S);
/// Period of the USB-C CC samples.
const CC_PERIOD: Duration = Duration::from_secs(1);
/// CC voltage of a default-power USB source behind Rd 5.1 kΩ.
const CC_DEFAULT_MV: u16 = 400;

/// ADC counts are millivolts in the emulator.
pub const BATTERY_FACTOR: f32 = 1.0;

/// Cell voltage for a charge level, on the curve the firmware reads it with.
fn millivolts(percent: u8, curve: BatteryCurve) -> u16 {
    let span = u32::from(curve.full_mv - curve.empty_mv);
    let above = span * u32::from(percent.min(100)) / 100;
    curve.empty_mv + u16::try_from(above).unwrap_or(0)
}

#[embassy_executor::task]
pub async fn charger_task(i2c: FakeI2c) {
    longfred_app::power::charger::run(i2c, PACK_MAH_DEFAULT, CHARGE_C_DEFAULT).await;
}

/// The TinyC6 charger of MarkWTech: USB shows on a pin, the cell is on its
/// own 3.2 V to 4.2 V curve.
struct VbusLipo {
    usb: bool,
}

impl PowerSource for VbusLipo {
    const CURVE: BatteryCurve = BatteryCurve::LIPO_3V2_4V2;

    fn charging(&self) -> bool {
        self.usb
    }
}

/// The cell divider, sampled like the ADC task does, and USB: from the CC
/// lines with the SGM41511 (`charger_chip`), from the VBUS pin without.
#[embassy_executor::task]
pub async fn battery_task(hw: &'static Hw, charger_chip: bool) {
    let mut since_sample = SAMPLE_PERIOD;
    loop {
        if charger_chip {
            // CC first, so USB is known before a sample could trigger sleep.
            on_cc_sample(if hw.usb() { CC_DEFAULT_MV } else { 0 }, 0);
        }
        if since_sample >= SAMPLE_PERIOD {
            since_sample = Duration::from_ticks(0);
            if charger_chip {
                report_sample(
                    millivolts(hw.battery(), ChargerLipo::CURVE),
                    BATTERY_FACTOR,
                    ChargerLipo::CURVE,
                    ChargerLipo.charging(),
                )
                .await;
            } else {
                report_sample(
                    millivolts(hw.battery(), VbusLipo::CURVE),
                    BATTERY_FACTOR,
                    VbusLipo::CURVE,
                    VbusLipo { usb: hw.usb() }.charging(),
                )
                .await;
            }
        }
        Timer::after(CC_PERIOD).await;
        since_sample += CC_PERIOD;
    }
}

/// Deep sleep: the panel goes dark and the MCU stops, tasks and timers
/// included, until the encoder button wakes it. A wake is a fresh boot.
#[embassy_executor::task]
pub async fn sleep_task(wake: &'static Line) {
    let reason = longfred_app::power::state::wait_for_sleep().await;
    log::info!("sleep: {reason:?}, panel off, MCU stopped until the encoder button");
    // Deliberately blocks the executor thread: nothing else may run.
    wake.block_until_low();
    log::info!("sleep: woken by the encoder button");
    crate::reset::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_round_trips_through_the_curve() {
        for p in [0u8, 5, 50, 100] {
            assert_eq!(
                ChargerLipo::CURVE.percent(millivolts(p, ChargerLipo::CURVE)),
                p,
                "{p}"
            );
        }
    }
}
