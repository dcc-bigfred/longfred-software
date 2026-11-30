//! Battery voltage, USB-C CC detection and charger input limit on LPC55S69
//! (plan v1b §6.6, §6.7).
//!
//! ADC0, 16 bit, VREFP = VDDA 3.3 V. `/VBAT_ADC` on `PIO0_31` (`ADC0_3`) behind
//! R7 442 k / R8 160 k; `/CC1_ADC` `PIO0_15` (`ADC0_2`), `/CC2_ADC` `PIO1_8`
//! (`ADC0_4`) without a divider.

use core::sync::atomic::{AtomicU16, Ordering};

use embassy_nxp::Peri;
use embassy_nxp::adc::{Adc, Averaging, Config, Resolution};
use embassy_nxp::peripherals::{PIO0_15, PIO0_31, PIO1_8};
use embassy_time::{Duration, Timer};
use longfred_app::power::charger::{CHARGER, IINDPM_DEFAULT_MA, cc_advert, iindpm_for};
use longfred_app::power::state::{BatteryCurve, report_sample};
use longfred_app::power::wifi_gate::{WIFI_POWER_OK, WifiBatteryGate};

/// ADC full scale in mV (VREFP).
const VREF_MV: f32 = 3300.0;
/// 16-bit full scale.
const FULL_SCALE: f32 = 65535.0;
/// CC re-check period (charger follows within its 1 s poll).
const CC_PERIOD: Duration = Duration::from_secs(1);
/// Battery sample every this many CC periods (10 s, `BATTERY_POLL_S`).
const BATTERY_EVERY: u32 = 10;
/// Gap between the confirmation samples of a low reading (§6.6).
const CONFIRM_GAP: Duration = Duration::from_millis(300);

/// Input current limit chosen from CC, read by the charger task.
pub static INPUT_LIMIT_MA: AtomicU16 = AtomicU16::new(IINDPM_DEFAULT_MA);

/// mV at the ADC pin per count.
#[must_use]
pub fn mv_per_count() -> f32 {
    VREF_MV / FULL_SCALE
}

/// Cell mV per ADC count (pin scale × divider) — the platform battery factor.
#[must_use]
pub fn battery_factor(divider: f32) -> f32 {
    mv_per_count() * divider
}

fn to_mv(raw: u16) -> u16 {
    // Bounded: 65535 counts × 0.0504 mV/count ≤ 3300 mV.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mv = (f32::from(raw) * mv_per_count()) as u16;
    mv
}

/// ADC pins of the power path.
pub struct PowerPins {
    pub vbat: Peri<'static, PIO0_31>,
    pub cc1: Peri<'static, PIO0_15>,
    pub cc2: Peri<'static, PIO1_8>,
}

/// ADC config: 16 bit, hardware averaging of 16 conversions (the 117 kΩ
/// source impedance of the battery divider is buffered by C13 100 nF).
#[must_use]
pub fn adc_config() -> Config {
    Config::new(Resolution::Bits16, Averaging::Samples16)
}

/// Cell voltage in mV from a raw reading.
fn cell_mv(raw: u16, factor: f32) -> u16 {
    let mv = f32::from(raw) * factor;
    if mv >= f32::from(u16::MAX) {
        u16::MAX
    } else if mv <= 0.0 {
        0
    } else {
        // In range: checked above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = mv as u16;
        v
    }
}

/// Power measurement task body.
pub async fn run(
    mut adc: Adc<'static, embassy_nxp::Async>,
    mut pins: PowerPins,
    divider: f32,
) -> ! {
    let factor = battery_factor(divider);
    let mut gate = WifiBatteryGate::new();
    let gate_tx = WIFI_POWER_OK.sender();
    let mut tick: u32 = 0;
    loop {
        let cc1 = to_mv(adc.read(&mut pins.cc1).await);
        let cc2 = to_mv(adc.read(&mut pins.cc2).await);
        let limit = iindpm_for(cc_advert(cc1, cc2));
        if INPUT_LIMIT_MA.swap(limit, Ordering::Relaxed) != limit {
            log::info!("power: CC {cc1}/{cc2} mV → input limit {limit} mA");
        }
        let charging = CHARGER.try_get().flatten().is_some_and(|s| s.usb_present());
        // On Wi-Fi the dongle may be loading the cell: check it every second
        // (§6.6); otherwise every `BATTERY_EVERY` ticks for the UI only.
        let on_wifi = !longfred_app::link::current().is_loconet();
        let ui_sample = tick.is_multiple_of(BATTERY_EVERY);
        if on_wifi || ui_sample {
            let raw = adc.read(&mut pins.vbat).await;
            if ui_sample {
                report_sample(raw, factor, BatteryCurve::LIPO_V1B, charging).await;
            }
            let mv = cell_mv(raw, factor);
            if on_wifi {
                let confirm = gate.wants_confirmation(mv);
                let mut ok = gate.on_sample(mv, charging);
                if confirm {
                    for _ in 0..2 {
                        Timer::after(CONFIRM_GAP).await;
                        let mv = cell_mv(adc.read(&mut pins.vbat).await, factor);
                        ok = gate.on_sample(mv, charging);
                    }
                }
                if gate_tx.try_get() != Some(ok) {
                    log::warn!(
                        "power: Wi-Fi battery gate {} ({mv} mV)",
                        if ok { "open" } else { "closed" }
                    );
                    gate_tx.send(ok);
                }
            }
        }
        tick = tick.wrapping_add(1);
        Timer::after(CC_PERIOD).await;
    }
}
