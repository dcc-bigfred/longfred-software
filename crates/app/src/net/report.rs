//! When the handset reports its status to `BigFred`. No I/O.

use longfred_proto::bigfred::handset_api::{ReportAnswer, Token};

use super::ServerEndpoint;
use crate::config::network::HANDSET_REPORT_PERIOD_S;

const PERIOD_MS: u64 = HANDSET_REPORT_PERIOD_S * 1000;

/// What a registration gives the reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportSession {
    pub endpoint: ServerEndpoint,
    pub token: Token,
    /// IP settings from DHCP, not fixed ones.
    pub dhcp: bool,
}

/// Reports run from a registration until the server refuses one or the connection
/// ends. They never register by themselves: a handset that was unpaired in the web
/// UI would come back within a minute.
#[derive(Default)]
pub struct ReportSchedule {
    session: Option<ReportSession>,
    due_ms: u64,
}

impl ReportSchedule {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            session: None,
            due_ms: 0,
        }
    }

    /// Registered: the first report goes out at once. After a short break of the
    /// connection, when the server still has the last report, the period goes on.
    pub fn start(&mut self, session: ReportSession, new_pairing: bool, now_ms: u64) {
        let resumed = !new_pairing
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.endpoint == session.endpoint);
        if !resumed {
            self.due_ms = now_ms;
        }
        self.session = Some(session);
    }

    pub fn stop(&mut self) {
        self.session = None;
    }

    #[must_use]
    pub fn session(&self) -> Option<&ReportSession> {
        self.session.as_ref()
    }

    /// Time of the next report.
    #[must_use]
    pub fn due_ms(&self) -> Option<u64> {
        self.session.is_some().then_some(self.due_ms)
    }

    pub fn answered(&mut self, answer: ReportAnswer, now_ms: u64) {
        match answer {
            ReportAnswer::Stored | ReportAnswer::Failed => self.due_ms = now_ms + PERIOD_MS,
            ReportAnswer::Refused => self.stop(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use longfred_proto::command::Protocol;

    fn session(port: u16) -> ReportSession {
        ReportSession {
            endpoint: ServerEndpoint {
                ip: [10, 0, 0, 1],
                port,
                protocol: Protocol::BigFred,
            },
            token: Token::new(),
            dhcp: true,
        }
    }

    fn started(now_ms: u64) -> ReportSchedule {
        let mut s = ReportSchedule::new();
        s.start(session(12090), false, now_ms);
        s
    }

    #[test]
    fn a_reconnect_does_not_add_reports() {
        let mut s = started(0);
        s.answered(ReportAnswer::Stored, 0);
        s.start(session(12090), false, 20_000);
        assert_eq!(s.due_ms(), Some(PERIOD_MS));
        // Another station, or a session made anew, has no report yet.
        s.start(session(12091), false, 21_000);
        assert_eq!(s.due_ms(), Some(21_000));
        s.answered(ReportAnswer::Stored, 21_000);
        s.start(session(12091), true, 22_000);
        assert_eq!(s.due_ms(), Some(22_000));
    }

    #[test]
    fn the_first_report_is_immediate_then_one_per_period() {
        let mut s = ReportSchedule::new();
        assert_eq!(s.due_ms(), None);
        s = started(500);
        assert_eq!(s.due_ms(), Some(500));
        s.answered(ReportAnswer::Stored, 700);
        assert_eq!(s.due_ms(), Some(700 + PERIOD_MS));
    }

    #[test]
    fn trouble_does_not_speed_reports_up() {
        let mut s = started(0);
        s.answered(ReportAnswer::Failed, 9_000);
        assert_eq!(s.due_ms(), Some(9_000 + PERIOD_MS));
    }

    #[test]
    fn a_refusal_ends_the_reports_until_the_next_registration() {
        let mut s = started(0);
        s.answered(ReportAnswer::Refused, 10);
        assert_eq!(s.due_ms(), None);
        assert!(s.session().is_none());
    }
}
