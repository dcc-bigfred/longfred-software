//! Wi-Fi ↔ LocoNet link manager (plan v1b §7, D5–D8, D12, D21, D22).
//!
//! [`LinkFsm`] is I/O-free and host-tested; [`run`] drives it from the cable
//! detector ([`LN_CABLE`]), menu commands ([`LINK_CTRL`]) and a 100 ms tick,
//! and publishes [`LINK`]. Boards without a LocoNet port never spawn [`run`]:
//! [`LINK`] then stays at Wi-Fi.

use embassy_futures::select::{Either3, select3};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Instant, Timer};
use longfred_ui::{LinkMode, LinkView};

use crate::config;
use crate::net::{WIFI_CTRL, WifiCmd};

/// Active link (domain, sessions, UI).
pub static LINK: Watch<CriticalSectionRawMutex, LinkView, 4> = Watch::new_with(LinkView {
    mode: LinkMode::Wifi,
    cable_present: false,
});

/// Debounced LocoNet cable presence (LocoNet driver → link manager).
pub static LN_CABLE: Watch<CriticalSectionRawMutex, bool, 2> = Watch::new_with(false);

/// Requests to the link manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkCmd {
    /// Menu "Switch to WiFi" (accepted only with the cable unplugged, D6).
    SwitchToWifi,
    /// Domain finished the safe stop on Wi-Fi (§7.2 step 3).
    HandoverDone,
    /// The domain left the splash: the boot window ends now (ignored once it has).
    BootDone,
}

pub static LINK_CTRL: Channel<CriticalSectionRawMutex, LinkCmd, 4> = Channel::new();

/// Link manager → domain: stop every acquired loco on Wi-Fi, release them, then
/// answer [`LinkCmd::HandoverDone`] (D5).
pub static HANDOVER_REQUEST: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Longest wait for the domain's safe stop before Wi-Fi is cut anyway.
pub const HANDOVER_TIMEOUT_MS: u64 = 500;

/// Current link (cheap, for any task).
#[must_use]
pub fn current() -> LinkView {
    LINK.try_get().unwrap_or_default()
}

/// Side effects requested by [`LinkFsm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Ask the domain for the safe stop ([`HANDOVER_REQUEST`]).
    RequestSafeStop,
    /// Park the Wi-Fi radio ([`WifiCmd::Disable`]).
    DisableWifi,
    /// Wake Wi-Fi and rejoin ([`WifiCmd::Enable`]).
    EnableWifi,
    /// Publish a new [`LinkView`].
    Publish(LinkView),
}

/// Up to three actions per input.
pub type Actions = heapless::Vec<LinkAction, 3>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Splash window: the cable decides the start mode (D7).
    Booting {
        until_ms: u64,
    },
    Wifi,
    /// Safe stop running on Wi-Fi before switching (D5).
    Handover {
        deadline_ms: u64,
    },
    LocoNet,
}

/// Link state machine.
#[derive(Clone, Debug)]
pub struct LinkFsm {
    state: State,
    cable: bool,
}

impl LinkFsm {
    /// Start in the boot window ending `boot_window_ms` after `now_ms`.
    #[must_use]
    pub const fn new(now_ms: u64, boot_window_ms: u64) -> Self {
        Self {
            state: State::Booting {
                until_ms: now_ms + boot_window_ms,
            },
            cable: false,
        }
    }

    /// What screens and sessions see.
    #[must_use]
    pub const fn view(&self) -> LinkView {
        LinkView {
            mode: match self.state {
                State::LocoNet => LinkMode::LocoNet,
                State::Booting { .. } | State::Wifi | State::Handover { .. } => LinkMode::Wifi,
            },
            cable_present: self.cable,
        }
    }

    /// Debounced cable change.
    pub fn on_cable(&mut self, present: bool, now_ms: u64) -> Actions {
        self.cable = present;
        let mut out = Actions::new();
        match self.state {
            // D7: cable at boot → straight to LocoNet, Wi-Fi never starts.
            State::Booting { .. } if present => self.enter_loconet(&mut out),
            // D6: the cable always wins over Wi-Fi.
            State::Wifi if present => {
                self.state = State::Handover {
                    deadline_ms: now_ms + HANDOVER_TIMEOUT_MS,
                };
                let _ = out.push(LinkAction::RequestSafeStop);
            }
            // D12: plugging / unplugging in LocoNet mode only updates the view.
            State::LocoNet => {
                let _ = out.push(LinkAction::Publish(self.view()));
            }
            State::Booting { .. } | State::Wifi | State::Handover { .. } => {}
        }
        out
    }

    /// Menu / domain command.
    pub fn on_cmd(&mut self, cmd: LinkCmd) -> Actions {
        let mut out = Actions::new();
        match (cmd, self.state) {
            (LinkCmd::HandoverDone, State::Handover { .. }) => self.enter_loconet(&mut out),
            (LinkCmd::BootDone, State::Booting { .. }) => {
                self.state = State::Wifi;
                let _ = out.push(LinkAction::Publish(self.view()));
            }
            // D21: offered only with the cable unplugged.
            (LinkCmd::SwitchToWifi, State::LocoNet) if !self.cable => {
                self.state = State::Wifi;
                let _ = out.push(LinkAction::EnableWifi);
                let _ = out.push(LinkAction::Publish(self.view()));
            }
            _ => {}
        }
        out
    }

    /// Periodic tick: boot window end, handover timeout.
    pub fn on_tick(&mut self, now_ms: u64) -> Actions {
        let mut out = Actions::new();
        match self.state {
            State::Booting { until_ms } if now_ms >= until_ms => {
                self.state = State::Wifi;
                let _ = out.push(LinkAction::Publish(self.view()));
            }
            State::Handover { deadline_ms } if now_ms >= deadline_ms => {
                log::warn!("link: safe stop not confirmed in time, switching anyway");
                self.enter_loconet(&mut out);
            }
            _ => {}
        }
        out
    }

    fn enter_loconet(&mut self, out: &mut Actions) {
        self.state = State::LocoNet;
        let _ = out.push(LinkAction::DisableWifi);
        let _ = out.push(LinkAction::Publish(self.view()));
    }
}

fn apply(actions: Actions) {
    for a in actions {
        match a {
            LinkAction::RequestSafeStop => HANDOVER_REQUEST.signal(()),
            LinkAction::DisableWifi => {
                if WIFI_CTRL.try_send(WifiCmd::Disable).is_err() {
                    log::warn!("link: WIFI_CTRL full, Disable dropped");
                }
            }
            LinkAction::EnableWifi => {
                if WIFI_CTRL.try_send(WifiCmd::Enable).is_err() {
                    log::warn!("link: WIFI_CTRL full, Enable dropped");
                }
            }
            LinkAction::Publish(v) => {
                log::info!("link: {:?} cable={}", v.mode, v.cable_present);
                LINK.sender().send(v);
            }
        }
    }
}

/// Link manager task body (boards with a LocoNet port).
pub async fn run() -> ! {
    let mut fsm = LinkFsm::new(Instant::now().as_millis(), config::network::SPLASH_MS);
    let mut cable_rx = LN_CABLE.receiver();
    let ctrl_rx = LINK_CTRL.receiver();
    loop {
        let now = Instant::now().as_millis();
        let actions = match &mut cable_rx {
            Some(rx) => match select3(
                rx.changed(),
                ctrl_rx.receive(),
                Timer::after(Duration::from_millis(100)),
            )
            .await
            {
                Either3::First(present) => fsm.on_cable(present, now),
                Either3::Second(cmd) => fsm.on_cmd(cmd),
                Either3::Third(()) => fsm.on_tick(Instant::now().as_millis()),
            },
            None => match select3(
                core::future::pending::<()>(),
                ctrl_rx.receive(),
                Timer::after(Duration::from_millis(100)),
            )
            .await
            {
                Either3::First(()) | Either3::Third(()) => fsm.on_tick(Instant::now().as_millis()),
                Either3::Second(cmd) => fsm.on_cmd(cmd),
            },
        };
        apply(actions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes(a: &Actions) -> Option<LinkView> {
        a.iter().find_map(|x| match x {
            LinkAction::Publish(v) => Some(*v),
            _ => None,
        })
    }

    #[test]
    fn boot_with_cable_goes_straight_to_loconet() {
        let mut f = LinkFsm::new(0, 2_000);
        let a = f.on_cable(true, 300);
        assert_eq!(a[0], LinkAction::DisableWifi);
        assert_eq!(modes(&a).map(|v| v.mode), Some(LinkMode::LocoNet));
        assert!(
            !a.contains(&LinkAction::RequestSafeStop),
            "nothing to stop at boot"
        );
    }

    #[test]
    fn boot_without_cable_ends_in_wifi() {
        let mut f = LinkFsm::new(0, 2_000);
        assert!(f.on_tick(1_999).is_empty());
        let a = f.on_tick(2_000);
        assert_eq!(modes(&a).map(|v| v.mode), Some(LinkMode::Wifi));
        assert_eq!(f.view().mode, LinkMode::Wifi);
    }

    #[test]
    fn plugging_in_wifi_mode_runs_safe_stop_first() {
        let mut f = LinkFsm::new(0, 0);
        let _ = f.on_tick(0);
        let a = f.on_cable(true, 10_000);
        assert_eq!(a.as_slice(), &[LinkAction::RequestSafeStop]);
        assert_eq!(
            f.view().mode,
            LinkMode::Wifi,
            "Wi-Fi until the stop is done"
        );
        let a = f.on_cmd(LinkCmd::HandoverDone);
        assert_eq!(a[0], LinkAction::DisableWifi);
        assert_eq!(f.view().mode, LinkMode::LocoNet);
    }

    #[test]
    fn handover_times_out() {
        let mut f = LinkFsm::new(0, 0);
        let _ = f.on_tick(0);
        let _ = f.on_cable(true, 1_000);
        assert!(f.on_tick(1_499).is_empty());
        let a = f.on_tick(1_500);
        assert_eq!(a[0], LinkAction::DisableWifi);
        assert_eq!(f.view().mode, LinkMode::LocoNet);
    }

    #[test]
    fn replugging_in_loconet_only_updates_view() {
        let mut f = LinkFsm::new(0, 2_000);
        let _ = f.on_cable(true, 100);
        let a = f.on_cable(false, 5_000);
        assert_eq!(a.len(), 1);
        assert_eq!(
            modes(&a),
            Some(LinkView {
                mode: LinkMode::LocoNet,
                cable_present: false
            })
        );
        let a = f.on_cable(true, 9_000);
        assert_eq!(modes(&a).map(|v| v.cable_present), Some(true));
        assert!(!a.contains(&LinkAction::RequestSafeStop));
    }

    #[test]
    fn switch_to_wifi_only_without_cable() {
        let mut f = LinkFsm::new(0, 2_000);
        let _ = f.on_cable(true, 100);
        assert!(
            f.on_cmd(LinkCmd::SwitchToWifi).is_empty(),
            "cable in: refused (D6)"
        );
        let _ = f.on_cable(false, 1_000);
        let a = f.on_cmd(LinkCmd::SwitchToWifi);
        assert_eq!(a[0], LinkAction::EnableWifi);
        assert_eq!(f.view().mode, LinkMode::Wifi);
        // Plugging again goes through the safe stop.
        assert_eq!(
            f.on_cable(true, 2_000).as_slice(),
            &[LinkAction::RequestSafeStop]
        );
    }

    #[test]
    fn boot_done_then_cable_runs_safe_stop() {
        let mut f = LinkFsm::new(0, 2_000);
        let a = f.on_cmd(LinkCmd::BootDone);
        assert_eq!(modes(&a).map(|v| v.mode), Some(LinkMode::Wifi));
        assert_eq!(
            f.on_cable(true, 1_000).as_slice(),
            &[LinkAction::RequestSafeStop],
            "cable before the window ran out still stops safely"
        );
    }

    #[test]
    fn boot_done_is_ignored_outside_the_window() {
        let mut f = LinkFsm::new(0, 2_000);
        let _ = f.on_cable(true, 100);
        assert!(f.on_cmd(LinkCmd::BootDone).is_empty(), "LocoNet");
        assert_eq!(f.view().mode, LinkMode::LocoNet);
        let mut f = LinkFsm::new(0, 0);
        let _ = f.on_tick(0);
        assert!(f.on_cmd(LinkCmd::BootDone).is_empty(), "Wi-Fi");
    }

    #[test]
    fn stray_commands_are_ignored() {
        let mut f = LinkFsm::new(0, 0);
        let _ = f.on_tick(0);
        assert!(f.on_cmd(LinkCmd::HandoverDone).is_empty());
        assert!(f.on_cmd(LinkCmd::SwitchToWifi).is_empty());
    }
}
