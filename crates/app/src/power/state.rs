//! Battery and sleep state shared by all boards (no HAL).
//!
//! Chip crates feed ADC samples into [`report_sample`] and run the actual sleep
//! entry after [`SLEEP_CTRL`] fires; the domain and UI only see this module.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Instant, Timer};
use longfred_proto::command::ClientCommand;
use longfred_proto::fmt::Fixed;

use crate::config::{power, sizes};
use crate::net::{self, PROTO_COMMANDS};
use crate::ui::i18n;
use crate::ui::view::{GridView, UiView};

/// Latest ADC sample published for the throttle icon and Diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatterySample {
    pub percent: u8,
    pub millivolts: u16,
    pub raw: u16,
    /// USB / VBUS present (charge in progress or at least plugged in).
    pub charging: bool,
}

pub static BATTERY: Watch<CriticalSectionRawMutex, Option<BatterySample>, 2> = Watch::new();

/// USB power seen by the board's power source in its last battery sample.
static USB_POWER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Record USB presence from the board's power source.
pub fn set_usb_power(present: bool) {
    let was = USB_POWER.swap(present, core::sync::atomic::Ordering::Relaxed);
    if was != present {
        log::info!("power: USB {}", if present { "present" } else { "removed" });
    }
}

/// USB-C cable plugged in: the last battery sample saw USB power, or the
/// charger / CC lines report it now ([`super::charger::usb_present`]).
/// Deep sleep is not entered while this holds.
#[must_use]
pub fn usb_power() -> bool {
    USB_POWER.load(core::sync::atomic::Ordering::Relaxed) || super::charger::usb_present()
}

/// Linear charge estimate between `empty_mv` (0 %) and `full_mv` (100 %).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryCurve {
    pub empty_mv: u16,
    pub full_mv: u16,
}

impl BatteryCurve {
    /// Li-Po on a stand-alone 4.2 V charger (MarkWTech TinyC6): 3.2 V … 4.2 V.
    pub const LIPO_3V2_4V2: Self = Self {
        empty_mv: 3200,
        full_mv: 4200,
    };

    /// Li-Po charged by the SGM41511 to 4.112 V (VREG) on LongFred v1a / v1b;
    /// 0 % at 3.35 V, the LDO dropout and the Wi-Fi cut-off (plan v1b §6.6:
    /// `(V − 3.35) / 0.76`).
    pub const LIPO_VREG_4V112: Self = Self {
        empty_mv: 3350,
        full_mv: 4110,
    };

    /// 3×AAA (NiMH or alkaline) on LongFred v1a (plan v1a D52): full at
    /// 4.2 V (3 × 1.4 V), empty at 3.55 V, above the 3.0 V cut-off of U8.
    /// [DO WERYFIKACJI pomiarem, V8.]
    pub const AAA3: Self = Self {
        empty_mv: 3550,
        full_mv: 4200,
    };

    /// Percent `0..=100` for `millivolts`.
    #[must_use]
    pub fn percent(self, millivolts: u16) -> u8 {
        if millivolts >= self.full_mv {
            return 100;
        }
        if millivolts <= self.empty_mv {
            return 0;
        }
        let span = u32::from(self.full_mv - self.empty_mv);
        let above = u32::from(millivolts - self.empty_mv);
        u8::try_from(above * 100 / span).unwrap_or(100)
    }
}

/// Publish one averaged ADC reading; EStop and sleep on a flat battery.
///
/// `factor` converts raw counts to millivolts (`raw * factor`).
pub async fn report_sample(raw: u16, factor: f32, curve: BatteryCurve, charging: bool) {
    set_usb_power(charging);
    let charging = charging || usb_power();
    let mv_f = f32::from(raw) * factor;
    let millivolts = if mv_f >= f32::from(u16::MAX) {
        u16::MAX
    } else if mv_f <= 0.0 {
        0
    } else {
        mv_f as u16
    };
    let percent = curve.percent(millivolts);
    // Suggested factor makes `raw * factor == curve.full_mv` on a full cell.
    let suggested = if raw > 0 {
        f32::from(curve.full_mv) / f32::from(raw)
    } else {
        0.0
    };
    log::info!(
        "battery: raw={raw} mv={millivolts} percent={percent} charging={charging} suggested_factor={} (current={})",
        Fixed::new(suggested, 4),
        Fixed::new(factor, 4)
    );
    BATTERY.sender().send(Some(BatterySample {
        percent,
        millivolts,
        raw,
        charging,
    }));
    if power::USE_BATTERY_SLEEP_AT_PERCENT > 0
        && percent < power::USE_BATTERY_SLEEP_AT_PERCENT
        && !charging
    {
        estop_all_throttles().await;
        net::set_http_ota_enabled(false);
        begin_sleep(SleepReason::Battery);
    }
}

async fn estop_all_throttles() {
    let deadline = Instant::now() + Duration::from_millis(200);
    for throttle in 0..sizes::MAX_THROTTLES as u8 {
        let cmd = ClientCommand::EStop { throttle };
        loop {
            if PROTO_COMMANDS.try_send(cmd.clone()).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                log::warn!("battery: estop dropped, command channel full");
                break;
            }
            Timer::after(Duration::from_millis(10)).await;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SleepReason {
    Command,
    Inactivity,
    Battery,
}

pub static SLEEP_CTRL: Signal<CriticalSectionRawMutex, SleepReason> = Signal::new();

/// Turn the OLED panel back on (no-op for subscribers if already on).
pub fn unblank_display() {
    crate::ui::DISPLAY_ON.sender().send(true);
}

/// Show the sleep screen and enter deep sleep after the reason-specific delay.
/// Ignored while USB is plugged in ([`usb_power`]): the ESP32-C6 does not wake
/// on a cable, and without a cell the handset runs from USB only.
pub fn begin_sleep(reason: SleepReason) {
    unblank_display();
    if usb_power() {
        log::info!("sleep: {reason:?} ignored, USB present");
        return;
    }
    SLEEP_CTRL.signal(reason);
}

/// Sleep screen for `reason`.
#[must_use]
pub fn sleep_view(reason: SleepReason) -> UiView {
    let mut g = GridView::new();
    g.set(0, i18n::APP_NAME, false);
    match reason {
        SleepReason::Inactivity => g.set(2, i18n::tr().msg_auto_sleep, false),
        SleepReason::Battery => g.set(2, i18n::tr().msg_battery_sleep, false),
        SleepReason::Command => {}
    }
    g.set(3, i18n::tr().msg_start_sleep, false);
    UiView::Grid(g)
}

/// How long the sleep screen stays before the MCU powers down.
#[must_use]
pub const fn sleep_screen_delay(reason: SleepReason) -> Duration {
    match reason {
        SleepReason::Inactivity | SleepReason::Battery => Duration::from_millis(10_000),
        SleepReason::Command => Duration::from_millis(power::SLEEP_SCREEN_DELAY_MS),
    }
}

/// Longest wait for the renderer to switch the panel off before sleep.
const PANEL_OFF_TIMEOUT: Duration = Duration::from_millis(500);
/// Settle time after display-off before the supply may go (`v1a/oled.md` §5).
const PANEL_OFF_SETTLE: Duration = Duration::from_millis(100);

/// Wait for a sleep request, show the sleep screen, wait the delay and switch
/// the panel off (its charge pump would keep drawing mA in sleep, plan v1a
/// D48). The chip crate then enters its low-power mode.
///
/// USB plugged in before the request: the request is dropped. Plugged in
/// during the sleep screen: the MCU resets instead (the domain left its view
/// for the sleep screen, a fresh boot restores it).
pub async fn wait_for_sleep() -> SleepReason {
    let reason = loop {
        let reason = SLEEP_CTRL.wait().await;
        if usb_power() {
            log::info!("sleep: {reason:?} dropped, USB present");
            unblank_display();
            continue;
        }
        break reason;
    };
    unblank_display();
    crate::ui::UI_VIEW.sender().send(sleep_view(reason));
    Timer::after(sleep_screen_delay(reason)).await;
    if usb_power() {
        crate::system::reset(crate::system::ResetReason::UsbPower);
    }
    crate::ui::PANEL_OFF.reset();
    crate::ui::DISPLAY_ON.sender().send(false);
    if embassy_time::with_timeout(PANEL_OFF_TIMEOUT, crate::ui::PANEL_OFF.wait())
        .await
        .is_err()
    {
        log::warn!("sleep: panel did not confirm display off");
    }
    Timer::after(PANEL_OFF_SETTLE).await;
    reason
}
