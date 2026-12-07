//! Start-up sequence: splash, background connect and the first screen
//! (plan `common/fast-boot.md` §3.1).
//!
//! [`Boot`] is I/O-free and host-tested, like `LinkFsm`: time comes in as
//! milliseconds, the inputs are the current Wi-Fi / server state, and the
//! answer is a list of [`Action`]s that `domain::task` carries out. Decisions
//! use the current values, never the history of transitions, because the
//! domain polls the state `Watch`es and may miss a short intermediate state.

use longfred_proto::network::NetStatus;

use crate::config::network::{
    SERVER_CONNECTION_TIMEOUT_MS, SPLASH_MIN_MS, SPLASH_MS, SSID_CONNECTION_TIMEOUT_MS,
    WIFI_FAIL_MSG_MS,
};

/// Where the start-up currently is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Splash screen; Wi-Fi and the server are joined in the background.
    Splash,
    /// Waiting for the operator to pick a language.
    Language,
    /// Joining the saved network on the "connecting" screen.
    WifiConnect,
    /// "Wi-Fi failed" shown for a moment.
    WifiFailed,
    /// Server selected, waiting for the session.
    ServerConnect,
    /// Start-up over; the operator drives the screens.
    Done,
}

/// What the task has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Language list; the first boot continues after the choice.
    ShowLanguage,
    /// Throttle screen.
    ShowThrottle,
    /// "Connecting" screen only: the join is already running.
    ShowConnecting,
    /// "Wi-Fi failed" screen.
    ShowWifiFailed,
    /// Server list (the screen asks for mDNS).
    ShowServerList,
    /// Network scan screen.
    ShowScanning,
    /// Join the saved network (a fresh `Connect`), or open the scan when none is saved.
    BeginWifi,
    /// Publish the saved server; the screen stays as it is.
    SelectSavedServer,
    /// The server is slow to answer: tell the operator.
    ServerSlow,
    /// The splash is over (for the log and the link manager).
    SplashDone {
        /// Time on the splash.
        ms: u64,
        /// Why it ended.
        why: &'static str,
    },
}

/// Up to four actions per input.
pub type Actions = heapless::Vec<Action, 4>;

/// Current facts the decisions are based on.
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    /// Wi-Fi / IP state.
    pub net: NetStatus,
    /// The LocoNet link is the active one.
    pub loconet: bool,
    /// The operator has chosen a language before.
    pub language_chosen: bool,
    /// A Wi-Fi network is saved.
    pub has_network: bool,
    /// A server is saved.
    pub has_server: bool,
}

/// Start-up state machine.
#[derive(Clone, Debug)]
pub struct Boot {
    phase: Phase,
    start_ms: u64,
    until_ms: Option<u64>,
    saw_connecting: bool,
    /// The saved server was published during the splash.
    server_sent: bool,
}

impl Boot {
    /// Start on the splash.
    #[must_use]
    pub const fn new(now_ms: u64) -> Self {
        Self {
            phase: Phase::Splash,
            start_ms: now_ms,
            until_ms: None,
            saw_connecting: false,
            server_sent: false,
        }
    }

    /// Boards without a panel have no splash: join the network at once, or
    /// finish when there is none to join.
    #[must_use]
    pub const fn without_splash(now_ms: u64, joining: bool) -> Self {
        let mut b = Self::new(now_ms);
        if joining {
            b.phase = Phase::WifiConnect;
            b.until_ms = Some(now_ms + SSID_CONNECTION_TIMEOUT_MS);
        } else {
            b.phase = Phase::Done;
        }
        b
    }

    /// Current phase.
    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// The splash is showing.
    #[must_use]
    pub const fn on_splash(&self) -> bool {
        matches!(self.phase, Phase::Splash)
    }

    /// Start-up is over.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    /// Network and server events wait: the splash lasts at least
    /// `SPLASH_MIN_MS` (STOP window), and a first boot shows it in full.
    #[must_use]
    pub const fn holds_events(&self, now_ms: u64, language_chosen: bool) -> bool {
        let e = now_ms.saturating_sub(self.start_ms);
        self.on_splash() && (e < SPLASH_MIN_MS || !language_chosen)
    }

    /// Wi-Fi / IP is ready on a wizard screen after start-up: the boot
    /// sequence does not own that case.
    #[must_use]
    pub const fn leaves_ready_to_wizard(&self) -> bool {
        matches!(self.phase, Phase::Done | Phase::ServerConnect)
    }

    /// Periodic step, after the state was refreshed.
    pub fn poll(&mut self, now_ms: u64, f: Inputs) -> Actions {
        let mut out = Actions::new();
        let timed_out = self.until_ms.is_some_and(|t| now_ms >= t);
        match self.phase {
            Phase::Splash => self.poll_splash(now_ms, f, &mut out),
            Phase::Language | Phase::Done => {}
            Phase::WifiConnect | Phase::WifiFailed | Phase::ServerConnect if f.loconet => {
                self.finish();
                let _ = out.push(Action::ShowThrottle);
            }
            Phase::WifiConnect => {
                self.saw_connecting |= f.net == NetStatus::Connecting;
                if f.net == NetStatus::Ready {
                    self.ready(now_ms, f.has_server, false, &mut out);
                } else if (f.net == NetStatus::Disconnected && self.saw_connecting) || timed_out {
                    let _ = out.push(Action::ShowWifiFailed);
                    self.phase = Phase::WifiFailed;
                    self.until_ms = Some(now_ms + WIFI_FAIL_MSG_MS);
                }
            }
            Phase::WifiFailed => {
                if f.net == NetStatus::Ready {
                    self.ready(now_ms, f.has_server, false, &mut out);
                } else if timed_out {
                    let _ = out.push(Action::ShowScanning);
                    self.finish();
                }
            }
            Phase::ServerConnect => {
                if timed_out {
                    let _ = out.push(Action::ServerSlow);
                    self.until_ms = None;
                }
            }
        }
        out
    }

    fn poll_splash(&mut self, now_ms: u64, f: Inputs, out: &mut Actions) {
        let e = now_ms.saturating_sub(self.start_ms);
        if !f.language_chosen {
            if e >= SPLASH_MS {
                let _ = out.push(Action::ShowLanguage);
                let _ = out.push(Action::SplashDone {
                    ms: e,
                    why: "language",
                });
                self.phase = Phase::Language;
            }
            return;
        }
        if e < SPLASH_MIN_MS {
            return;
        }
        if e < SPLASH_MS {
            // Ready early: pick the saved server now, the screen stays.
            if f.net == NetStatus::Ready && f.has_server && !self.server_sent && !f.loconet {
                let _ = out.push(Action::SelectSavedServer);
                self.server_sent = true;
            }
            return;
        }
        let why = if f.loconet {
            let _ = out.push(Action::ShowThrottle);
            self.finish();
            "LocoNet"
        } else if !f.has_network {
            let _ = out.push(Action::BeginWifi);
            self.finish();
            "no saved network"
        } else {
            match f.net {
                NetStatus::Ready => {
                    self.ready(now_ms, f.has_server, self.server_sent, out);
                    "Wi-Fi ready"
                }
                NetStatus::Connecting | NetStatus::WifiConnected => {
                    let _ = out.push(Action::ShowConnecting);
                    self.join(now_ms, f.net == NetStatus::Connecting);
                    "joining Wi-Fi"
                }
                NetStatus::Disconnected => {
                    // The first try failed (or never started): try again at once.
                    let _ = out.push(Action::BeginWifi);
                    self.join(now_ms, false);
                    "Wi-Fi retry"
                }
            }
        };
        let _ = out.push(Action::SplashDone { ms: e, why });
    }

    /// The session came up (`CONN` went to connected).
    pub fn connected(&mut self, now_ms: u64) -> Actions {
        let mut out = Actions::new();
        match self.phase {
            // The operator is still choosing a language.
            Phase::Language => {}
            Phase::Splash => {
                let _ = out.push(Action::SplashDone {
                    ms: now_ms.saturating_sub(self.start_ms),
                    why: "connected",
                });
                self.finish();
            }
            _ => self.finish(),
        }
        out
    }

    /// Wi-Fi is ready while the operator walks the Wi-Fi wizard (after the
    /// start-up, or while waiting for the server).
    pub fn wizard_ready(&mut self, now_ms: u64, has_server: bool) -> Actions {
        let mut out = Actions::new();
        self.ready(now_ms, has_server, false, &mut out);
        out
    }

    /// The language was chosen on the first boot.
    pub fn language_chosen(&mut self, now_ms: u64, loconet: bool, has_network: bool) -> Actions {
        let mut out = Actions::new();
        if loconet {
            let _ = out.push(Action::ShowThrottle);
            self.finish();
        } else {
            let _ = out.push(Action::BeginWifi);
            if has_network {
                self.join(now_ms, false);
            } else {
                self.finish();
            }
        }
        out
    }

    /// The operator reached the server list by hand.
    pub fn server_list_shown(&mut self) {
        if self.phase != Phase::ServerConnect {
            self.finish();
        }
    }

    fn ready(&mut self, now_ms: u64, has_server: bool, selected: bool, out: &mut Actions) {
        if has_server {
            if !selected {
                let _ = out.push(Action::SelectSavedServer);
            }
            let _ = out.push(Action::ShowConnecting);
            self.phase = Phase::ServerConnect;
            self.until_ms = Some(now_ms + SERVER_CONNECTION_TIMEOUT_MS);
        } else {
            let _ = out.push(Action::ShowServerList);
            self.finish();
        }
    }

    fn join(&mut self, now_ms: u64, connecting: bool) {
        self.phase = Phase::WifiConnect;
        self.saw_connecting = connecting;
        self.until_ms = Some(now_ms + SSID_CONNECTION_TIMEOUT_MS);
    }

    fn finish(&mut self) {
        self.phase = Phase::Done;
        self.until_ms = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(net: NetStatus) -> Inputs {
        Inputs {
            net,
            loconet: false,
            language_chosen: true,
            has_network: true,
            has_server: true,
        }
    }

    fn done_why(a: &Actions) -> Option<&'static str> {
        a.iter().find_map(|x| match x {
            Action::SplashDone { why, .. } => Some(*why),
            _ => None,
        })
    }

    /// Run the splash to its end and return the actions then.
    fn at_end(f: Inputs) -> (Boot, Actions) {
        let mut b = Boot::new(0);
        let a = b.poll(SPLASH_MS, f);
        (b, a)
    }

    #[test]
    fn nothing_happens_before_the_minimum() {
        let mut b = Boot::new(100);
        let mut f = inputs(NetStatus::Ready);
        assert!(b.holds_events(100 + SPLASH_MIN_MS - 1, true));
        assert!(b.poll(100 + SPLASH_MIN_MS - 1, f).is_empty());
        assert!(!b.holds_events(100 + SPLASH_MIN_MS, true));
        f.net = NetStatus::Connecting;
        assert!(b.poll(100 + SPLASH_MIN_MS, f).is_empty());
        assert!(b.on_splash());
    }

    #[test]
    fn ready_before_the_minimum_selects_nothing() {
        let mut b = Boot::new(0);
        let a = b.poll(SPLASH_MIN_MS - 1, inputs(NetStatus::Ready));
        assert!(a.is_empty());
        let a = b.poll(SPLASH_MIN_MS, inputs(NetStatus::Ready));
        assert_eq!(a.as_slice(), &[Action::SelectSavedServer]);
    }

    #[test]
    fn ready_after_the_minimum_selects_the_saved_server_once() {
        let mut b = Boot::new(0);
        let f = inputs(NetStatus::Ready);
        assert_eq!(b.poll(1_500, f).as_slice(), &[Action::SelectSavedServer]);
        assert!(b.poll(1_550, f).is_empty());
        assert!(b.on_splash());
        // The server is already selected at the end of the splash.
        let a = b.poll(SPLASH_MS, f);
        assert_eq!(a[0], Action::ShowConnecting);
        assert!(!a.contains(&Action::SelectSavedServer));
        assert_eq!(done_why(&a), Some("Wi-Fi ready"));
        assert_eq!(b.phase(), Phase::ServerConnect);
    }

    #[test]
    fn ready_without_a_saved_server_shows_the_list_at_the_end() {
        let mut f = inputs(NetStatus::Ready);
        f.has_server = false;
        let mut b = Boot::new(0);
        assert!(b.poll(1_500, f).is_empty());
        let a = b.poll(SPLASH_MS, f);
        assert_eq!(a[0], Action::ShowServerList);
        assert!(b.is_done());
    }

    #[test]
    fn joining_at_the_end_waits_without_a_second_connect() {
        for net in [NetStatus::Connecting, NetStatus::WifiConnected] {
            let (b, a) = at_end(inputs(net));
            assert_eq!(a[0], Action::ShowConnecting);
            assert!(!a.contains(&Action::BeginWifi));
            assert_eq!(done_why(&a), Some("joining Wi-Fi"));
            assert_eq!(b.phase(), Phase::WifiConnect);
        }
        // New limit counted from the end of the splash.
        let (mut b, _) = at_end(inputs(NetStatus::Connecting));
        assert!(
            b.poll(
                SPLASH_MS + SSID_CONNECTION_TIMEOUT_MS - 1,
                inputs(NetStatus::Connecting)
            )
            .is_empty()
        );
        let a = b.poll(
            SPLASH_MS + SSID_CONNECTION_TIMEOUT_MS,
            inputs(NetStatus::Connecting),
        );
        assert_eq!(a[0], Action::ShowWifiFailed);
        assert_eq!(b.phase(), Phase::WifiFailed);
    }

    #[test]
    fn disconnected_at_the_end_connects_again() {
        let (b, a) = at_end(inputs(NetStatus::Disconnected));
        assert_eq!(a[0], Action::BeginWifi);
        assert_eq!(done_why(&a), Some("Wi-Fi retry"));
        assert_eq!(b.phase(), Phase::WifiConnect);
    }

    #[test]
    fn the_second_try_failing_shows_the_error_then_the_scan() {
        let (mut b, _) = at_end(inputs(NetStatus::Disconnected));
        // The initial Disconnected is not a failed attempt.
        assert!(
            b.poll(SPLASH_MS + 50, inputs(NetStatus::Disconnected))
                .is_empty()
        );
        assert!(
            b.poll(SPLASH_MS + 100, inputs(NetStatus::Connecting))
                .is_empty()
        );
        let t = SPLASH_MS + 200;
        let a = b.poll(t, inputs(NetStatus::Disconnected));
        assert_eq!(a.as_slice(), &[Action::ShowWifiFailed]);
        assert!(
            b.poll(t + WIFI_FAIL_MSG_MS - 1, inputs(NetStatus::Disconnected))
                .is_empty()
        );
        let a = b.poll(t + WIFI_FAIL_MSG_MS, inputs(NetStatus::Disconnected));
        assert_eq!(a.as_slice(), &[Action::ShowScanning]);
        assert!(b.is_done());
    }

    #[test]
    fn the_second_try_timing_out_fails_too() {
        let (mut b, _) = at_end(inputs(NetStatus::Disconnected));
        let a = b.poll(
            SPLASH_MS + SSID_CONNECTION_TIMEOUT_MS,
            inputs(NetStatus::Disconnected),
        );
        assert_eq!(a.as_slice(), &[Action::ShowWifiFailed]);
    }

    #[test]
    fn losing_wifi_on_the_splash_is_a_retry_at_the_end() {
        let mut b = Boot::new(0);
        assert!(b.poll(1_200, inputs(NetStatus::Connecting)).is_empty());
        assert!(b.poll(1_600, inputs(NetStatus::Disconnected)).is_empty());
        assert!(b.on_splash(), "no error screen, no early exit");
        let a = b.poll(SPLASH_MS, inputs(NetStatus::Disconnected));
        assert_eq!(a[0], Action::BeginWifi);
    }

    #[test]
    fn joining_succeeds_after_the_splash() {
        let (mut b, _) = at_end(inputs(NetStatus::Connecting));
        let a = b.poll(2_400, inputs(NetStatus::Ready));
        assert_eq!(
            a.as_slice(),
            &[Action::SelectSavedServer, Action::ShowConnecting]
        );
        assert_eq!(b.phase(), Phase::ServerConnect);
        let a = b.poll(
            2_400 + SERVER_CONNECTION_TIMEOUT_MS,
            inputs(NetStatus::Ready),
        );
        assert_eq!(a.as_slice(), &[Action::ServerSlow]);
        assert!(b.poll(20_000, inputs(NetStatus::Ready)).is_empty());
    }

    #[test]
    fn loconet_goes_to_the_throttle() {
        let mut f = inputs(NetStatus::Disconnected);
        f.loconet = true;
        let (b, a) = at_end(f);
        assert_eq!(a[0], Action::ShowThrottle);
        assert_eq!(done_why(&a), Some("LocoNet"));
        assert!(b.is_done());
        // And from the Wi-Fi wizard states.
        let (mut b, _) = at_end(inputs(NetStatus::Connecting));
        assert_eq!(b.poll(2_100, f).as_slice(), &[Action::ShowThrottle]);
        assert!(b.is_done());
    }

    #[test]
    fn no_saved_network_opens_the_scan() {
        let mut f = inputs(NetStatus::Disconnected);
        f.has_network = false;
        let (b, a) = at_end(f);
        assert_eq!(a[0], Action::BeginWifi);
        assert_eq!(done_why(&a), Some("no saved network"));
        assert!(b.is_done());
    }

    #[test]
    fn unchosen_language_shows_the_full_splash() {
        let mut f = inputs(NetStatus::Ready);
        f.language_chosen = false;
        let mut b = Boot::new(0);
        assert!(b.holds_events(SPLASH_MS - 1, false));
        assert!(b.poll(SPLASH_MS - 1, f).is_empty());
        let a = b.poll(SPLASH_MS, f);
        assert_eq!(a[0], Action::ShowLanguage);
        assert_eq!(done_why(&a), Some("language"));
        assert_eq!(b.phase(), Phase::Language);
        // A connection meanwhile does not end the language screen.
        assert!(b.connected(3_000).is_empty());
        assert_eq!(b.phase(), Phase::Language);
    }

    #[test]
    fn language_chosen_continues_with_wifi_or_loconet() {
        let mut b = Boot::new(0);
        let mut f = inputs(NetStatus::Disconnected);
        f.language_chosen = false;
        let _ = b.poll(SPLASH_MS, f);
        let a = b.clone().language_chosen(5_000, true, true);
        assert_eq!(a.as_slice(), &[Action::ShowThrottle]);
        let a = b.clone().language_chosen(5_000, false, false);
        assert_eq!(a.as_slice(), &[Action::BeginWifi]);
        let a = b.language_chosen(5_000, false, true);
        assert_eq!(a.as_slice(), &[Action::BeginWifi]);
        assert_eq!(b.phase(), Phase::WifiConnect);
    }

    #[test]
    fn connecting_ends_the_splash_after_the_minimum() {
        let mut b = Boot::new(0);
        let a = b.connected(1_480);
        assert_eq!(done_why(&a), Some("connected"));
        assert_eq!(
            a[0],
            Action::SplashDone {
                ms: 1_480,
                why: "connected"
            }
        );
        assert!(b.is_done());
        // Later sessions do not log a splash again.
        assert!(b.connected(9_000).is_empty());
    }

    #[test]
    fn connecting_ends_every_wizard_phase() {
        let (mut b, _) = at_end(inputs(NetStatus::Connecting));
        assert!(b.connected(2_500).is_empty());
        assert!(b.is_done());
    }

    #[test]
    fn a_board_without_a_panel_joins_at_once() {
        let mut b = Boot::without_splash(0, true);
        assert_eq!(b.phase(), Phase::WifiConnect);
        let a = b.poll(100, inputs(NetStatus::Connecting));
        assert!(a.is_empty());
        let a = b.poll(300, inputs(NetStatus::Disconnected));
        assert_eq!(a.as_slice(), &[Action::ShowWifiFailed]);
        assert!(Boot::without_splash(0, false).is_done());
    }

    #[test]
    fn wizard_ready_selects_the_server_again() {
        let mut b = Boot::without_splash(0, false);
        let a = b.wizard_ready(1_000, true);
        assert_eq!(
            a.as_slice(),
            &[Action::SelectSavedServer, Action::ShowConnecting]
        );
        assert_eq!(b.phase(), Phase::ServerConnect);
        let a = Boot::without_splash(0, false).wizard_ready(1_000, false);
        assert_eq!(a.as_slice(), &[Action::ShowServerList]);
    }

    #[test]
    fn server_list_by_hand_ends_start_up_unless_waiting_for_the_server() {
        let mut b = Boot::without_splash(0, true);
        b.server_list_shown();
        assert!(b.is_done());
        let mut b = Boot::without_splash(0, false);
        let _ = b.wizard_ready(0, true);
        b.server_list_shown();
        assert_eq!(b.phase(), Phase::ServerConnect);
    }
}
