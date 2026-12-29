//! Expansion port (USB1 host, USB-A) power policy of LongFred v1b
//! (plan v1b §9.1, 002 §4.1, §7, 004 §2.1).
//!
//! [`PortFsm`] is I/O-free and host-tested. The chip crate feeds it with the
//! port demand (Wi-Fi link active, not sleeping), the battery gate, the
//! over-current flag, `VBUS_valid` and the host stack results, and applies the
//! requested `USB_A_EN` level. [`USB_PORT`] carries the state to the UI
//! (Wi-Fi screen messages, Diagnostics).

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;

use crate::power::wifi_gate::PortBattery;

/// `VBUS_valid` must follow `USB_A_EN` within this time (boost start-up).
pub const VBUS_TIMEOUT_MS: u64 = 100;
/// No device after this long → "insert the Wi-Fi module" (port stays on).
pub const ATTACH_HINT_MS: u64 = 2_000;
/// Enumeration + mode switch + firmware load must finish within this time.
pub const BRING_UP_TIMEOUT_MS: u64 = 15_000;
/// Port off time on a restart.
pub const RESTART_OFF_MS: u64 = 200;
/// Port off time after an over-current.
pub const FAULT_OFF_MS: u64 = 5_000;
/// Over-currents / restarts before the port is disabled until reset.
pub const MAX_ATTEMPTS: u8 = 3;

/// What the UI shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsbPortState {
    /// Not needed (LocoNet, sleep) — boost off.
    #[default]
    Off,
    /// Needed but the battery is too low (§6.6).
    LowBattery,
    /// Powering up / waiting for a device.
    Starting,
    /// Powered, nothing plugged in for a while: "Insert the Wi-Fi module".
    NoDevice,
    /// Enumeration, mode switch, firmware load.
    BringUp,
    /// Dongle running.
    Ready,
    /// Over-current; retry pending.
    OverCurrent,
    /// Boost did not come up (no `VBUS_valid` without over-current).
    BoostFailed,
    /// Device is not a supported Wi-Fi dongle.
    Rejected,
    /// Supported dongle whose driver is in another firmware image (D33).
    OtherImage(V1bImage),
    /// The dongle firmware blob is missing in U2 (upload over USB0).
    NoFirmware,
    /// Too many failures; port stays off until reset.
    Disabled,
}

/// Firmware images of v1b, one per Wi-Fi driver set (plan v1b D33).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V1bImage {
    /// `longfred-v1b`: AIC8800.
    Base,
    /// `longfred-v1b-rtl`: RTL8811AU / RTL8821AU.
    Rtl,
    /// `longfred-v1b-ax`: RTL8852BU / RTL8832BU.
    Ax,
}

impl V1bImage {
    /// Release file name stem.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Base => "longfred-v1b",
            Self::Rtl => "longfred-v1b-rtl",
            Self::Ax => "longfred-v1b-ax",
        }
    }
}

/// Port state for the UI.
pub static USB_PORT: Watch<CriticalSectionRawMutex, UsbPortState, 2> =
    Watch::new_with(UsbPortState::Off);

/// Result of the host stack's bring-up of an attached device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BringUp {
    /// AIC8800 in Wi-Fi mode with firmware running.
    Ready,
    /// VID/PID not on the allow-list.
    Unsupported,
    /// Known dongle, driver in another image.
    OtherImage(V1bImage),
    /// No valid firmware container in U2.
    NoFirmware,
    /// Enumeration / firmware load failed (restart the port).
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Off,
    PowerOn {
        since: u64,
    },
    WaitAttach {
        since: u64,
    },
    BringUp {
        since: u64,
    },
    Ready,
    /// Off for a while, then power on again.
    Cooldown {
        until: u64,
        fault: bool,
    },
    Rejected,
    OtherImage(V1bImage),
    NoFirmware,
    Disabled,
}

/// What the port policy is fed with on every pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortDemand {
    /// Wi-Fi link active and not going to sleep.
    pub wifi: bool,
    /// What the cell allows.
    pub battery: PortBattery,
}

impl PortDemand {
    /// A running dongle session may go on.
    #[must_use]
    pub const fn keep(self) -> bool {
        self.wifi && self.battery.may_run()
    }
}

/// Port policy state machine.
#[derive(Clone, Debug)]
pub struct PortFsm {
    state: State,
    wanted: bool,
    battery: PortBattery,
    attempts: u8,
    boost_failed: bool,
}

impl Default for PortFsm {
    fn default() -> Self {
        Self::new()
    }
}

impl PortFsm {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Off,
            wanted: false,
            battery: PortBattery::Unknown,
            attempts: 0,
            boost_failed: false,
        }
    }

    /// Requested `USB_A_EN` level (also `PORTSC.PP`, 004 §3.5).
    #[must_use]
    pub const fn power(&self) -> bool {
        matches!(
            self.state,
            State::PowerOn { .. } | State::WaitAttach { .. } | State::BringUp { .. } | State::Ready
        )
    }

    #[must_use]
    pub fn view(&self, now_ms: u64) -> UsbPortState {
        match self.state {
            State::Off if self.wanted => match self.battery {
                PortBattery::Low | PortBattery::Hold => UsbPortState::LowBattery,
                PortBattery::Unknown | PortBattery::Good => UsbPortState::Starting,
            },
            State::Off => UsbPortState::Off,
            State::PowerOn { .. } => UsbPortState::Starting,
            State::WaitAttach { since } if now_ms.saturating_sub(since) >= ATTACH_HINT_MS => {
                UsbPortState::NoDevice
            }
            State::WaitAttach { .. } => UsbPortState::Starting,
            State::BringUp { .. } => UsbPortState::BringUp,
            State::Ready => UsbPortState::Ready,
            State::Cooldown { fault: true, .. } => UsbPortState::OverCurrent,
            State::Cooldown { .. } if self.boost_failed => UsbPortState::BoostFailed,
            State::Cooldown { .. } => UsbPortState::Starting,
            State::Rejected => UsbPortState::Rejected,
            State::OtherImage(i) => UsbPortState::OtherImage(i),
            State::NoFirmware => UsbPortState::NoFirmware,
            State::Disabled => UsbPortState::Disabled,
        }
    }

    /// The port may be switched on.
    fn start(&self) -> bool {
        self.wanted && self.battery.may_start()
    }

    /// The port may stay on.
    fn keep(&self) -> bool {
        PortDemand {
            wifi: self.wanted,
            battery: self.battery,
        }
        .keep()
    }

    fn reevaluate(&mut self, now_ms: u64) {
        let keep = self.keep();
        match self.state {
            State::Off if self.start() => self.state = State::PowerOn { since: now_ms },
            State::Disabled => {}
            State::Off => {}
            // Rejected / NoFirmware wait for the demand to drop (user swaps
            // the dongle, uploads the blob, switches link) before retrying.
            State::Rejected | State::OtherImage(_) | State::NoFirmware if !keep => {
                self.state = State::Off;
            }
            State::Rejected | State::OtherImage(_) | State::NoFirmware => {}
            _ if !keep => self.state = State::Off,
            _ => {}
        }
    }

    /// Port demand: Wi-Fi link active and not going to sleep.
    pub fn set_wanted(&mut self, wanted: bool, now_ms: u64) {
        self.wanted = wanted;
        if !wanted {
            self.attempts = 0;
        }
        self.reevaluate(now_ms);
    }

    /// Battery gate ([`crate::power::wifi_gate`]): switching on needs more
    /// than staying on, also after an over-current or a restart.
    pub fn set_battery(&mut self, battery: PortBattery, now_ms: u64) {
        self.battery = battery;
        self.reevaluate(now_ms);
    }

    fn fail(&mut self, now_ms: u64, fault: bool) {
        self.attempts = self.attempts.saturating_add(1);
        self.state = if self.attempts >= MAX_ATTEMPTS {
            State::Disabled
        } else {
            State::Cooldown {
                until: now_ms + if fault { FAULT_OFF_MS } else { RESTART_OFF_MS },
                fault,
            }
        };
    }

    /// `USB1_OVERCURRENTN` asserted: switch off at once.
    pub fn on_over_current(&mut self, now_ms: u64) {
        if self.power() {
            self.boost_failed = false;
            self.fail(now_ms, true);
        }
    }

    /// `VBUS_valid` reported by the USB1 PHY.
    pub fn on_vbus(&mut self, valid: bool, now_ms: u64) {
        match self.state {
            State::PowerOn { .. } if valid => {
                self.boost_failed = false;
                self.state = State::WaitAttach { since: now_ms };
            }
            State::WaitAttach { .. } | State::BringUp { .. } | State::Ready if !valid => {
                self.boost_failed = true;
                self.fail(now_ms, false);
            }
            _ => {}
        }
    }

    /// Device connect / disconnect on the root port.
    pub fn on_attach(&mut self, attached: bool, now_ms: u64) {
        match self.state {
            State::WaitAttach { .. } if attached => self.state = State::BringUp { since: now_ms },
            State::BringUp { .. } | State::Ready if !attached => {
                self.state = State::WaitAttach { since: now_ms };
            }
            _ => {}
        }
    }

    /// Host stack finished bringing the device up.
    pub fn on_bring_up(&mut self, result: BringUp, now_ms: u64) {
        if !matches!(self.state, State::BringUp { .. }) {
            return;
        }
        match result {
            BringUp::Ready => {
                self.attempts = 0;
                self.state = State::Ready;
            }
            BringUp::Unsupported => self.state = State::Rejected,
            BringUp::OtherImage(i) => self.state = State::OtherImage(i),
            BringUp::NoFirmware => self.state = State::NoFirmware,
            BringUp::Failed => self.fail(now_ms, false),
        }
    }

    /// Timeouts; call every ≤ 100 ms.
    pub fn on_tick(&mut self, now_ms: u64) {
        match self.state {
            State::PowerOn { since } if now_ms.saturating_sub(since) >= VBUS_TIMEOUT_MS => {
                self.boost_failed = true;
                self.fail(now_ms, false);
            }
            State::BringUp { since } if now_ms.saturating_sub(since) >= BRING_UP_TIMEOUT_MS => {
                self.fail(now_ms, false);
            }
            State::Cooldown { until, .. } if now_ms >= until => {
                self.state = if self.start() {
                    State::PowerOn { since: now_ms }
                } else {
                    State::Off
                };
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port on a charged cell.
    fn port() -> PortFsm {
        let mut f = PortFsm::new();
        f.set_battery(PortBattery::Good, 0);
        f
    }

    fn ready(f: &mut PortFsm, t: u64) {
        f.set_wanted(true, t);
        assert!(f.power());
        f.on_vbus(true, t + 10);
        f.on_attach(true, t + 500);
        f.on_bring_up(BringUp::Ready, t + 3_000);
        assert_eq!(f.view(t + 3_000), UsbPortState::Ready);
    }

    #[test]
    fn normal_bring_up_and_unplug_hint() {
        let mut f = port();
        assert!(!f.power());
        f.set_wanted(true, 0);
        f.on_vbus(true, 20);
        assert_eq!(f.view(1_000), UsbPortState::Starting);
        assert_eq!(f.view(2_100), UsbPortState::NoDevice);
        assert!(f.power(), "port stays on waiting for the dongle");
        f.on_attach(true, 3_000);
        f.on_bring_up(BringUp::Ready, 5_000);
        assert_eq!(f.view(5_000), UsbPortState::Ready);
        f.on_attach(false, 9_000);
        assert_eq!(f.view(9_100), UsbPortState::Starting);
    }

    #[test]
    fn over_current_cools_down_then_disables() {
        let mut f = port();
        ready(&mut f, 0);
        let mut t = 10_000;
        for i in 1..=MAX_ATTEMPTS {
            f.on_over_current(t);
            assert!(!f.power(), "EN off immediately");
            if i < MAX_ATTEMPTS {
                assert_eq!(f.view(t), UsbPortState::OverCurrent);
                f.on_tick(t + FAULT_OFF_MS - 1);
                assert!(!f.power());
                f.on_tick(t + FAULT_OFF_MS);
                assert!(f.power(), "retry after 5 s");
                t += FAULT_OFF_MS + 100;
            }
        }
        assert_eq!(f.view(t), UsbPortState::Disabled);
        f.set_wanted(false, t);
        f.set_wanted(true, t + 1);
        assert_eq!(f.view(t + 1), UsbPortState::Disabled, "until reset");
    }

    #[test]
    fn boost_failure_restarts_quickly() {
        let mut f = port();
        f.set_wanted(true, 0);
        f.on_tick(VBUS_TIMEOUT_MS);
        assert!(!f.power());
        assert_eq!(f.view(VBUS_TIMEOUT_MS), UsbPortState::BoostFailed);
        f.on_tick(VBUS_TIMEOUT_MS + RESTART_OFF_MS);
        assert!(f.power());
    }

    #[test]
    fn successful_bring_up_resets_attempts() {
        let mut f = port();
        f.set_wanted(true, 0);
        f.on_vbus(true, 10);
        f.on_attach(true, 20);
        f.on_bring_up(BringUp::Failed, 30);
        f.on_tick(30 + RESTART_OFF_MS);
        f.on_vbus(true, 300);
        f.on_attach(true, 310);
        f.on_bring_up(BringUp::Ready, 400);
        // Two more failures would disable if the counter had not been reset.
        f.on_over_current(500);
        f.on_tick(500 + FAULT_OFF_MS);
        f.on_over_current(6_000);
        assert_ne!(f.view(6_000), UsbPortState::Disabled);
    }

    #[test]
    fn low_battery_and_loconet_switch_off() {
        let mut f = port();
        ready(&mut f, 0);
        f.set_battery(PortBattery::Hold, 4_000);
        assert!(f.power(), "a running port stays on");
        f.set_battery(PortBattery::Low, 5_000);
        assert!(!f.power());
        assert_eq!(f.view(5_000), UsbPortState::LowBattery);
        f.set_battery(PortBattery::Hold, 5_500);
        assert!(!f.power(), "not enough to start");
        assert_eq!(f.view(5_500), UsbPortState::LowBattery);
        f.set_battery(PortBattery::Good, 6_000);
        assert!(f.power());
        f.set_wanted(false, 7_000);
        assert_eq!(f.view(7_000), UsbPortState::Off);
        assert!(!f.power());
    }

    #[test]
    fn rejected_and_missing_firmware_wait_for_demand_change() {
        let mut f = port();
        f.set_wanted(true, 0);
        f.on_vbus(true, 10);
        f.on_attach(true, 20);
        f.on_bring_up(BringUp::Unsupported, 30);
        assert_eq!(f.view(30), UsbPortState::Rejected);
        let mut g = f.clone();
        g.set_wanted(false, 31);
        g.set_wanted(true, 32);
        g.on_vbus(true, 40);
        g.on_attach(true, 50);
        g.on_bring_up(BringUp::OtherImage(V1bImage::Rtl), 60);
        assert_eq!(g.view(60), UsbPortState::OtherImage(V1bImage::Rtl));
        assert!(!g.power());
        assert_eq!(V1bImage::Rtl.name(), "longfred-v1b-rtl");
        assert!(!f.power());
        f.on_tick(60_000);
        assert_eq!(f.view(60_000), UsbPortState::Rejected);
        f.set_wanted(false, 60_001);
        f.set_wanted(true, 60_002);
        assert!(f.power());
        f.on_vbus(true, 60_010);
        f.on_attach(true, 60_020);
        f.on_bring_up(BringUp::NoFirmware, 60_030);
        assert_eq!(f.view(60_030), UsbPortState::NoFirmware);
    }

    #[test]
    fn stuck_bring_up_times_out() {
        let mut f = port();
        f.set_wanted(true, 0);
        f.on_vbus(true, 10);
        f.on_attach(true, 20);
        f.on_tick(20 + BRING_UP_TIMEOUT_MS);
        assert!(!f.power());
    }

    #[test]
    fn waits_for_the_first_battery_measurement() {
        let mut f = PortFsm::new();
        f.set_wanted(true, 0);
        assert!(!f.power());
        assert_eq!(f.view(0), UsbPortState::Starting);
        f.set_battery(PortBattery::Hold, 600);
        assert!(!f.power());
        assert_eq!(f.view(600), UsbPortState::LowBattery);
        f.set_battery(PortBattery::Good, 1_600);
        assert!(f.power());
    }

    #[test]
    fn no_restart_on_a_weak_cell() {
        let mut f = port();
        ready(&mut f, 0);
        f.set_battery(PortBattery::Hold, 9_000);
        f.on_over_current(10_000);
        f.on_tick(10_000 + FAULT_OFF_MS);
        assert!(!f.power());
        assert_eq!(f.view(10_000 + FAULT_OFF_MS), UsbPortState::LowBattery);
        f.set_battery(PortBattery::Good, 20_000);
        assert!(f.power());
    }
}
