//! BigFred protocol adapter: WiThrottle drive traffic plus pairing signals.

use crate::adapter::WireBuf;
use crate::command::ClientCommand;
use crate::events::ServerEvent;
use crate::model::ShortText;
use crate::withrottle::WtAdapter;

pub const PAIRING_SENTINEL_NAME: &str = "Pair with BigFred";

/// BigFred composes the regular WiThrottle adapter and recognises its pairing
/// signals. The pairing itself goes over HTTP ([`super::handset_api`]).
pub struct BigFredAdapter {
    inner: WtAdapter,
}

impl BigFredAdapter {
    #[must_use]
    pub fn new(
        name: &str,
        id: &str,
        hb_period: u32,
        send_leading_crlf: bool,
        dead_man_switch_on: bool,
    ) -> Self {
        Self {
            inner: WtAdapter::new(name, id, hb_period, send_leading_crlf, dead_man_switch_on),
        }
    }

    pub fn on_connect(&mut self, out: &mut WireBuf, emit: &mut dyn FnMut(ServerEvent)) {
        self.inner.on_connect(out, emit);
    }

    pub fn on_disconnect(&mut self, out: &mut WireBuf) {
        self.inner.on_disconnect(out);
    }

    pub fn on_unpair(&mut self, out: &mut WireBuf) {
        self.inner.on_unpair(out);
    }

    pub fn encode(
        &mut self,
        cmd: &ClientCommand,
        out: &mut WireBuf,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        self.inner.encode(cmd, out, emit);
    }

    pub fn decode(&mut self, data: &[u8], emit: &mut dyn FnMut(ServerEvent)) {
        self.inner.decode(data, &mut |event| match &event {
            ServerEvent::RosterEntry { name, .. } if name.as_str() == PAIRING_SENTINEL_NAME => {
                emit(event);
                emit(ServerEvent::PairingRequired);
            }
            ServerEvent::Message(message) if message.as_str().starts_with("Paired as ") => {
                let mut user = ShortText::new();
                let _ = user.push_str(message.as_str().trim_start_matches("Paired as "));
                emit(event);
                emit(ServerEvent::PairingSucceeded(user));
            }
            _ => emit(event),
        });
    }

    pub fn on_tick(&mut self, out: &mut WireBuf) -> bool {
        self.inner.on_tick(out)
    }

    #[must_use]
    pub fn tick_period_s(&self) -> u32 {
        self.inner.heartbeat_period
    }

    pub fn set_heartbeat_period(&mut self, seconds: u32) {
        self.inner.heartbeat_period = seconds.max(1);
    }
}

#[cfg(test)]
mod tests {
    use core::fmt::Write as _;

    use super::*;

    fn adapter() -> BigFredAdapter {
        BigFredAdapter::new("Handset", "4242", 10, false, true)
    }

    #[test]
    fn decode_does_not_truncate_multi_event_roster_line() {
        let mut adapter = adapter();
        let mut wire = heapless::String::<256>::new();
        let _ = wire.push_str("RL17");
        for address in 1..=17 {
            let _ = write!(wire, "]\\[A}}|{{{address}}}|{{S");
        }
        let _ = wire.push('\n');
        let mut events = 0usize;
        adapter.decode(wire.as_bytes(), &mut |_| events += 1);
        assert_eq!(events, 18);
    }

    #[test]
    fn sentinel_and_success_become_typed_events() {
        let mut adapter = adapter();
        let mut events = heapless::Vec::<ServerEvent, 8>::new();
        adapter.decode(
            b"RL1]\\[Pair with BigFred}|{3}|{S\r\nHmPaired as ops\r\n",
            &mut |e| {
                let _ = events.push(e);
            },
        );
        assert!(events.iter().any(|e| *e == ServerEvent::PairingRequired));
        assert!(
            events.iter().any(
                |e| matches!(e, ServerEvent::PairingSucceeded(user) if user.as_str() == "ops")
            )
        );
    }
}
