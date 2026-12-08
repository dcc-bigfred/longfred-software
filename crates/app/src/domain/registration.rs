//! When the handset pairs with `BigFred`, and with what. No I/O: the domain task
//! asks [`Registration::poll`] what to do and passes the answers back.
//!
//! The server counts failures per account, and all handsets of a user share that
//! count. So there is one request at a time, with growing pauses, and data that was
//! refused is not sent again.

use longfred_proto::bigfred::handset_api::PairingAnswer;
use longfred_proto::persist::MAX_BIGFRED_PAIRING_CODE_LEN;

/// Six-digit code from the web UI.
pub type PairingCode = heapless::String<MAX_BIGFRED_PAIRING_CODE_LEN>;

const RETRY_MIN_MS: u64 = 5_000;
const RETRY_MAX_MS: u64 = 60_000;
/// A new pairing reaches the command station through `BigFred`; until then it
/// refuses to drive.
const CONFIRM_MS: u64 = 5_000;

/// What a pairing request proves itself with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    /// Saved login and PIN.
    Account,
    /// Saved code.
    SavedCode,
    /// Code the operator has just entered.
    TypedCode,
}

/// Credentials in the settings.
#[derive(Clone, Copy, Debug)]
pub struct Saved<'a> {
    pub account: bool,
    pub code: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Nothing,
    /// Register with the account, or pair with the code.
    Send {
        proof: Proof,
        code: PairingCode,
    },
    /// Open the code screen.
    AskCode,
}

/// What an answer means for the operator and the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Paired, and the command station knows: drive.
    Ready,
    /// Paired; wait for [`Registration::confirmed`].
    AwaitStation,
    WrongAccount,
    AccountDisabled,
    WrongCode,
    ServerTooOld,
    /// Will be tried again.
    NoAnswer,
}

pub struct Registration {
    connected: bool,
    /// This connection still needs an answer from the server.
    wanted: bool,
    /// The command station refuses to drive until we are paired.
    required: bool,
    in_flight: Option<Proof>,
    confirm_by: Option<u64>,
    typed: PairingCode,
    asked: bool,
    account_refused: bool,
    /// Already paired on this connection.
    paired: bool,
    /// The station confirmed the request in flight before its answer came.
    confirmed: bool,
    server_too_old: bool,
    /// The server did not answer last time; the operator knows.
    silent: bool,
    retry_at: u64,
    pause_ms: u64,
}

impl Registration {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            connected: false,
            wanted: false,
            required: false,
            in_flight: None,
            confirm_by: None,
            typed: PairingCode::new(),
            asked: false,
            account_refused: false,
            paired: false,
            confirmed: false,
            server_too_old: false,
            silent: false,
            retry_at: 0,
            pause_ms: RETRY_MIN_MS,
        }
    }

    /// Connected to a server that pairs handsets. Pauses and refusals stay: the
    /// connection may come and go by itself. The roster may have arrived already.
    pub fn connected(&mut self) {
        self.connected = true;
        self.wanted = true;
    }

    pub fn disconnected(&mut self) {
        self.connected = false;
        self.wanted = false;
        self.required = false;
        self.in_flight = None;
        self.confirm_by = None;
        self.asked = false;
        self.paired = false;
        self.server_too_old = false;
    }

    /// The command station sent the roster for handsets that are not paired. After a
    /// pairing this means that somebody unpaired the handset in the web UI. It stays
    /// so until the operator drives and the station answers with [`Self::not_paired`].
    pub fn unpaired_roster(&mut self) {
        if !self.paired {
            self.not_paired();
        }
    }

    /// The command station refused a command because this handset is not paired.
    pub fn not_paired(&mut self) {
        if self.connected && self.in_flight.is_none() && self.confirm_by.is_none() {
            self.wanted = true;
        }
        self.required = true;
    }

    /// The command station says this handset is paired.
    pub fn confirmed(&mut self) {
        self.wanted = false;
        self.required = false;
        self.confirm_by = None;
        self.paired = true;
        self.confirmed = true;
        self.start_over();
    }

    /// The operator reconnects, or the account in the settings changed.
    pub fn start_over(&mut self) {
        self.account_refused = false;
        self.server_too_old = false;
        self.silent = false;
        self.retry_at = 0;
        self.pause_ms = RETRY_MIN_MS;
    }

    /// The operator entered a code. `false` without a server to send it to.
    pub fn enter_code(&mut self, code: PairingCode) -> bool {
        if self.connected {
            self.typed = code;
        }
        self.connected
    }

    /// A request or its confirmation is on its way.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        !self.typed.is_empty() || self.in_flight.is_some() || self.confirm_by.is_some()
    }

    /// Whether to tell the operator that pairing is going on. A handset that is
    /// paired already checks in silently on every connection.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        (self.required && !self.silent) || self.in_flight == Some(Proof::TypedCode)
    }

    pub fn poll(&mut self, now_ms: u64, saved: Saved<'_>) -> Next {
        if !self.connected || self.in_flight.is_some() {
            return Next::Nothing;
        }
        if !self.typed.is_empty() {
            let code = core::mem::take(&mut self.typed);
            return self.send(Proof::TypedCode, code);
        }
        if let Some(t) = self.confirm_by {
            if now_ms < t {
                return Next::Nothing;
            }
            // The message got lost. Asking again makes the server repeat it.
            self.confirm_by = None;
            self.wanted = true;
        }
        if !self.wanted || self.server_too_old || now_ms < self.retry_at {
            return Next::Nothing;
        }
        if saved.account {
            if self.account_refused {
                return Next::Nothing;
            }
            return self.send(Proof::Account, PairingCode::new());
        }
        if let Ok(code) = PairingCode::try_from(saved.code)
            && !code.is_empty()
        {
            return self.send(Proof::SavedCode, code);
        }
        if self.required && !self.asked {
            self.asked = true;
            return Next::AskCode;
        }
        Next::Nothing
    }

    fn send(&mut self, proof: Proof, code: PairingCode) -> Next {
        self.in_flight = Some(proof);
        self.confirmed = false;
        Next::Send { proof, code }
    }

    /// The request was not sent, or its answer came from another server.
    pub fn lost(&mut self, now_ms: u64) {
        self.in_flight = None;
        self.pause(now_ms);
    }

    /// `None` for an answer nobody waits for any more.
    pub fn answered(
        &mut self,
        now_ms: u64,
        proof: Proof,
        answer: &PairingAnswer,
    ) -> Option<Outcome> {
        if self.in_flight != Some(proof) {
            return None;
        }
        self.in_flight = None;
        Some(match answer {
            PairingAnswer::Paired { created, .. } => {
                let await_station = *created && !self.confirmed;
                self.account_refused = false;
                self.paired = true;
                self.silent = false;
                self.wanted = false;
                self.confirm_by = await_station.then_some(now_ms + CONFIRM_MS);
                // When the station refuses us although the server does not, the
                // pauses go on growing.
                if *created || !self.required {
                    self.pause_ms = RETRY_MIN_MS;
                }
                self.pause(now_ms);
                if await_station {
                    Outcome::AwaitStation
                } else {
                    Outcome::Ready
                }
            }
            PairingAnswer::Rejected if proof == Proof::Account => {
                self.account_refused = true;
                Outcome::WrongAccount
            }
            // The caller drops the code, so it is not sent again.
            PairingAnswer::Rejected => Outcome::WrongCode,
            PairingAnswer::AccountDisabled => {
                self.account_refused = true;
                Outcome::AccountDisabled
            }
            PairingAnswer::TooOld => {
                self.server_too_old = true;
                Outcome::ServerTooOld
            }
            PairingAnswer::Failed => {
                self.silent = true;
                self.pause(now_ms);
                Outcome::NoAnswer
            }
        })
    }

    fn pause(&mut self, now_ms: u64) {
        self.retry_at = now_ms + self.pause_ms;
        self.pause_ms = (self.pause_ms * 2).min(RETRY_MAX_MS);
    }
}

impl Default for Registration {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use longfred_proto::bigfred::handset_api::Token;

    const ACCOUNT: Saved<'static> = Saved {
        account: true,
        code: "",
    };
    const CODE: Saved<'static> = Saved {
        account: false,
        code: "120945",
    };
    const NOTHING: Saved<'static> = Saved {
        account: false,
        code: "",
    };

    fn paired(created: bool) -> PairingAnswer {
        PairingAnswer::Paired {
            token: Token::new(),
            created,
        }
    }

    fn code(s: &str) -> PairingCode {
        PairingCode::try_from(s).unwrap()
    }

    fn connected() -> Registration {
        let mut r = Registration::new();
        r.connected();
        r
    }

    fn sent(next: &Next) -> Option<Proof> {
        match next {
            Next::Send { proof, .. } => Some(*proof),
            _ => None,
        }
    }

    #[test]
    fn the_account_goes_before_the_code() {
        let both = Saved {
            account: true,
            code: "120945",
        };
        assert_eq!(sent(&connected().poll(0, both)), Some(Proof::Account));
        assert_eq!(
            connected().poll(0, CODE),
            Next::Send {
                proof: Proof::SavedCode,
                code: code("120945")
            }
        );
    }

    #[test]
    fn a_paired_handset_checks_in_once_and_silently() {
        let mut r = connected();
        assert!(sent(&r.poll(0, ACCOUNT)).is_some());
        assert!(!r.is_visible());
        assert_eq!(r.poll(10, ACCOUNT), Next::Nothing, "one at a time");
        assert_eq!(
            r.answered(20, Proof::Account, &paired(false)),
            Some(Outcome::Ready)
        );
        assert_eq!(r.poll(1_000_000, ACCOUNT), Next::Nothing);
    }

    #[test]
    fn a_new_pairing_waits_for_the_station() {
        let mut r = connected();
        r.not_paired();
        let _ = r.poll(0, ACCOUNT);
        assert!(r.is_visible());
        assert_eq!(
            r.answered(100, Proof::Account, &paired(true)),
            Some(Outcome::AwaitStation)
        );
        // Still on its way: no reason to ask again.
        r.not_paired();
        assert_eq!(r.poll(4_000, ACCOUNT), Next::Nothing);
        r.confirmed();
        assert!(!r.is_visible());
        assert_eq!(r.poll(60_000, ACCOUNT), Next::Nothing);
    }

    #[test]
    fn the_confirmation_may_overtake_the_answer() {
        let mut r = connected();
        r.not_paired();
        let _ = r.poll(0, ACCOUNT);
        r.confirmed();
        assert_eq!(
            r.answered(10, Proof::Account, &paired(true)),
            Some(Outcome::Ready)
        );
        assert!(!r.is_busy());
        assert_eq!(r.poll(60_000, ACCOUNT), Next::Nothing);
    }

    #[test]
    fn a_lost_confirmation_is_asked_for_again() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        let _ = r.answered(0, Proof::Account, &paired(true));
        assert_eq!(r.poll(CONFIRM_MS - 1, ACCOUNT), Next::Nothing);
        assert_eq!(sent(&r.poll(CONFIRM_MS, ACCOUNT)), Some(Proof::Account));
        assert_eq!(
            r.answered(CONFIRM_MS, Proof::Account, &paired(false)),
            Some(Outcome::Ready)
        );
    }

    #[test]
    fn every_lever_move_of_an_unpaired_handset_does_not_ask_the_server() {
        let mut r = connected();
        let mut requests = 0;
        for now in (0..120_000u64).step_by(50) {
            r.not_paired();
            if sent(&r.poll(now, ACCOUNT)).is_some() {
                requests += 1;
                let _ = r.answered(now, Proof::Account, &PairingAnswer::Failed);
            }
        }
        // 0, 5, 15, 35, 75 s.
        assert_eq!(requests, 5);
    }

    #[test]
    fn pauses_survive_a_flapping_connection() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        let _ = r.answered(0, Proof::Account, &PairingAnswer::Failed);
        r.disconnected();
        r.connected();
        assert_eq!(r.poll(4_999, ACCOUNT), Next::Nothing);
        assert!(sent(&r.poll(5_000, ACCOUNT)).is_some());
    }

    #[test]
    fn a_refused_account_is_not_sent_again() {
        for (answer, outcome) in [
            (PairingAnswer::Rejected, Outcome::WrongAccount),
            (PairingAnswer::AccountDisabled, Outcome::AccountDisabled),
        ] {
            let mut r = connected();
            let _ = r.poll(0, ACCOUNT);
            assert_eq!(r.answered(0, Proof::Account, &answer), Some(outcome));
            r.disconnected();
            r.connected();
            r.not_paired();
            assert_eq!(r.poll(1_000_000, ACCOUNT), Next::Nothing);
            // A code still works, and so does trying on purpose.
            assert!(r.enter_code(code("120945")));
            assert_eq!(sent(&r.poll(1_000_000, ACCOUNT)), Some(Proof::TypedCode));
            let _ = r.answered(1_000_000, Proof::TypedCode, &PairingAnswer::Rejected);
            r.start_over();
            assert_eq!(sent(&r.poll(1_000_000, ACCOUNT)), Some(Proof::Account));
        }
    }

    #[test]
    fn the_code_screen_opens_only_when_the_station_wants_a_pairing() {
        let mut r = connected();
        assert_eq!(r.poll(0, NOTHING), Next::Nothing);
        r.not_paired();
        assert_eq!(r.poll(0, NOTHING), Next::AskCode);
        // Closed by the operator: not again on this connection.
        r.not_paired();
        assert_eq!(r.poll(1_000_000, NOTHING), Next::Nothing);
        r.disconnected();
        // The roster may overtake the news about the connection.
        r.unpaired_roster();
        r.connected();
        assert_eq!(r.poll(1_000_000, NOTHING), Next::AskCode);
    }

    #[test]
    fn a_stale_saved_code_leads_to_the_code_screen() {
        let mut r = connected();
        r.not_paired();
        let _ = r.poll(0, CODE);
        assert_eq!(
            r.answered(0, Proof::SavedCode, &PairingAnswer::Rejected),
            Some(Outcome::WrongCode)
        );
        // The domain has cleared the code by now.
        assert_eq!(r.poll(0, NOTHING), Next::AskCode);
    }

    #[test]
    fn a_typed_code_does_not_wait() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        let _ = r.answered(0, Proof::Account, &PairingAnswer::Failed);
        assert!(r.enter_code(code("120945")));
        assert_eq!(
            r.poll(1, ACCOUNT),
            Next::Send {
                proof: Proof::TypedCode,
                code: code("120945")
            }
        );
        assert!(r.is_visible());
    }

    #[test]
    fn an_older_server_is_not_asked_again_on_this_connection() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        assert_eq!(
            r.answered(0, Proof::Account, &PairingAnswer::TooOld),
            Some(Outcome::ServerTooOld)
        );
        r.not_paired();
        assert_eq!(r.poll(1_000_000, ACCOUNT), Next::Nothing);
    }

    #[test]
    fn answers_of_an_earlier_connection_are_ignored() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        r.disconnected();
        r.connected();
        assert_eq!(r.answered(0, Proof::Account, &paired(false)), None);
        // And one for something else than what is in flight.
        assert!(r.enter_code(code("120945")));
        let _ = r.poll(0, ACCOUNT);
        assert_eq!(r.answered(0, Proof::Account, &paired(false)), None);
    }

    #[test]
    fn without_a_connection_nothing_is_sent() {
        let mut r = Registration::new();
        r.not_paired();
        assert!(!r.enter_code(code("120945")));
        assert!(!r.is_busy());
        assert_eq!(r.poll(0, ACCOUNT), Next::Nothing);
    }

    #[test]
    fn a_station_that_disagrees_with_the_server_does_not_cause_a_flood() {
        let mut r = connected();
        let mut requests = 0;
        for now in (0..120_000u64).step_by(50) {
            r.not_paired();
            if sent(&r.poll(now, ACCOUNT)).is_some() {
                requests += 1;
                let _ = r.answered(now, Proof::Account, &paired(false));
            }
        }
        assert_eq!(requests, 5);
    }

    #[test]
    fn unpairing_in_the_web_ui_lasts_until_the_operator_drives() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        let _ = r.answered(0, Proof::Account, &paired(false));
        r.unpaired_roster();
        assert_eq!(r.poll(60_000, ACCOUNT), Next::Nothing);
        r.not_paired();
        assert_eq!(sent(&r.poll(60_000, ACCOUNT)), Some(Proof::Account));
    }

    #[test]
    fn the_roster_of_an_unpaired_handset_asks_for_a_pairing() {
        let mut r = connected();
        r.unpaired_roster();
        assert_eq!(r.poll(0, NOTHING), Next::AskCode);
    }

    #[test]
    fn a_silent_server_is_mentioned_once() {
        let mut r = connected();
        r.not_paired();
        let _ = r.poll(0, ACCOUNT);
        assert!(r.is_visible());
        let _ = r.answered(0, Proof::Account, &PairingAnswer::Failed);
        let _ = r.poll(5_000, ACCOUNT);
        assert!(!r.is_visible());
    }

    #[test]
    fn a_lost_request_is_repeated() {
        let mut r = connected();
        let _ = r.poll(0, ACCOUNT);
        r.lost(0);
        assert_eq!(sent(&r.poll(5_000, ACCOUNT)), Some(Proof::Account));
    }
}
