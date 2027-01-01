//! LocoNet adapter against a simulated Digitrax command station.
//!
//! Plan: `docs/plans/v1b/software.md` §8.2–§8.3, §7.4.

use longfred_proto::adapter::WireBuf;
use longfred_proto::command::{ClientCommand, LocoId, Protocol};
use longfred_proto::events::ServerEvent;
use longfred_proto::loconet::msg::{ImmPacket, LnMsg, opc};
use longfred_proto::loconet::slot::{SlotData, SlotStatus, SpeedSteps};
use longfred_proto::loconet::{LnAdapter, split_messages};
use longfred_proto::model::{Direction, ShortText};

const OUR_ID: u16 = 0x1234;

/// Minimal command station: 8 loco slots (1..=8), LACK on writes and IMM.
struct Station {
    slots: Vec<SlotData>,
    trk_on: bool,
    /// Every IMM packet accepted.
    imm: Vec<ImmPacket>,
    /// Refuse this many IMM packets with LACK "busy" first.
    imm_busy: u32,
    /// Do not answer at all (dead command station).
    mute: bool,
    received: Vec<LnMsg>,
}

impl Station {
    fn new() -> Self {
        let slots = (1..=8u8)
            .map(|slot| SlotData {
                slot,
                status: SlotStatus::Free,
                steps: SpeedSteps::S28,
                stat1_extra: 0,
                addr: 0,
                spd: 0,
                dirf: 0,
                trk: 0,
                ss2: 0,
                snd: 0,
                id: 0,
            })
            .collect();
        Self {
            slots,
            trk_on: true,
            imm: Vec::new(),
            imm_busy: 0,
            mute: false,
            received: Vec::new(),
        }
    }

    fn slot_mut(&mut self, slot: u8) -> &mut SlotData {
        self.slots.iter_mut().find(|s| s.slot == slot).unwrap()
    }

    fn by_addr(&self, addr: u16) -> Option<SlotData> {
        self.slots
            .iter()
            .find(|s| s.addr == addr && s.status != SlotStatus::Free)
            .copied()
    }

    fn rd(&self, slot: u8) -> LnMsg {
        let mut s = *self.slots.iter().find(|s| s.slot == slot).unwrap();
        s.trk = u8::from(self.trk_on);
        LnMsg::SlRdData(s)
    }

    /// Process one message from the bus; return the replies.
    fn handle(&mut self, msg: LnMsg) -> Vec<LnMsg> {
        self.received.push(msg.clone());
        if self.mute {
            return vec![];
        }
        match msg {
            LnMsg::LocoAdr { addr } => {
                if let Some(s) = self.by_addr(addr) {
                    return vec![self.rd(s.slot)];
                }
                if let Some(s) = self.slots.iter_mut().find(|s| s.status == SlotStatus::Free) {
                    s.addr = addr;
                    s.spd = 0;
                    s.dirf = 0;
                    s.snd = 0;
                    s.id = 0;
                    let slot = s.slot;
                    return vec![self.rd(slot)];
                }
                vec![LnMsg::LongAck {
                    lopc: opc::LOCO_ADR & 0x7F,
                    ack1: 0,
                }]
            }
            LnMsg::MoveSlots { src, dst } if src == dst => {
                self.slot_mut(src).status = SlotStatus::InUse;
                vec![self.rd(src)]
            }
            LnMsg::RqSlData { slot } => vec![self.rd(slot)],
            LnMsg::WrSlData(w) => {
                let s = self.slot_mut(w.slot);
                *s = w;
                vec![LnMsg::LongAck {
                    lopc: opc::WR_SL_DATA & 0x7F,
                    ack1: 0x7F,
                }]
            }
            LnMsg::LocoSpd { slot, spd } => {
                self.slot_mut(slot).spd = spd;
                vec![]
            }
            LnMsg::LocoDirf { slot, dirf } => {
                self.slot_mut(slot).dirf = dirf;
                vec![]
            }
            LnMsg::LocoSnd { slot, snd } => {
                self.slot_mut(slot).snd = snd;
                vec![]
            }
            LnMsg::SlotStat1 { slot, stat1 } => {
                let s = self.slot_mut(slot);
                s.status = SlotStatus::from_stat1(stat1);
                s.steps = SpeedSteps::from_stat1(stat1);
                vec![]
            }
            LnMsg::GpOn => {
                self.trk_on = true;
                vec![]
            }
            LnMsg::GpOff => {
                self.trk_on = false;
                vec![]
            }
            LnMsg::ImmPacket(p) => {
                if self.imm_busy > 0 {
                    self.imm_busy -= 1;
                    return vec![LnMsg::LongAck {
                        lopc: opc::IMM_PACKET & 0x7F,
                        ack1: 0,
                    }];
                }
                self.imm.push(p);
                vec![LnMsg::LongAck {
                    lopc: opc::IMM_PACKET & 0x7F,
                    ack1: 0x7F,
                }]
            }
            _ => vec![],
        }
    }
}

struct Rig {
    cs: Station,
    ad: LnAdapter,
    events: Vec<ServerEvent>,
    connected: bool,
}

impl Rig {
    fn new() -> Self {
        let mut r = Self {
            cs: Station::new(),
            ad: LnAdapter::new(OUR_ID),
            events: Vec::new(),
            connected: false,
        };
        r.connect();
        r
    }

    fn connect(&mut self) {
        self.connected = true;
        let mut out = WireBuf::new();
        let mut ev = Vec::new();
        self.ad.on_connect(&mut out, &mut |e| ev.push(e));
        self.events.extend(ev);
        self.pump(out);
    }

    fn disconnect(&mut self) {
        self.connected = false;
        let mut out = WireBuf::new();
        self.ad.on_disconnect(&mut out);
        assert!(out.is_empty());
    }

    fn cmd(&mut self, c: ClientCommand) {
        let mut out = WireBuf::new();
        let mut ev = Vec::new();
        self.ad.encode(&c, &mut out, &mut |e| ev.push(e));
        self.events.extend(ev);
        self.pump(out);
    }

    /// Session poll without traffic (one 250 ms tick).
    fn idle_poll(&mut self) {
        let mut out = WireBuf::new();
        let mut ev = Vec::new();
        self.ad.poll(&mut out, &mut |e| ev.push(e));
        self.events.extend(ev);
        self.pump(out);
    }

    /// Deliver `out` to the station, feed replies back, poll after each reply.
    fn pump(&mut self, out: WireBuf) {
        let mut pending: Vec<Vec<u8>> = split_messages(&out).map(<[u8]>::to_vec).collect();
        let mut guard = 0;
        while let Some(bytes) = (!pending.is_empty()).then(|| pending.remove(0)) {
            guard += 1;
            assert!(guard < 200, "message storm");
            if !self.connected {
                continue;
            }
            let msg = LnMsg::decode(&bytes).expect("adapter sent a valid message");
            for reply in self.cs.handle(msg) {
                let mut ev = Vec::new();
                self.ad.decode(&reply.encode(), &mut |e| ev.push(e));
                self.events.extend(ev);
                let mut more = WireBuf::new();
                let mut ev = Vec::new();
                self.ad.poll(&mut more, &mut |e| ev.push(e));
                self.events.extend(ev);
                pending.extend(split_messages(&more).map(<[u8]>::to_vec));
            }
        }
    }

    fn take_events(&mut self) -> Vec<ServerEvent> {
        std::mem::take(&mut self.events)
    }

    fn slot(&self, addr: u16) -> SlotData {
        self.cs.by_addr(addr).expect("slot for address")
    }
}

fn add(addr: &str) -> ClientCommand {
    ClientCommand::AddLoco {
        throttle: 0,
        loco: LocoId::parse(addr).unwrap(),
        name: ShortText::new(),
    }
}

fn has_added(ev: &[ServerEvent], addr: &str) -> bool {
    ev.iter()
        .any(|e| matches!(e, ServerEvent::AddressAdded { addr: a, .. } if a.as_str() == addr))
}

#[test]
fn protocol_identity_and_caps() {
    assert_eq!(Protocol::from_u8(3), Some(Protocol::LocoNet));
    assert_eq!(Protocol::LocoNet.as_u8(), 3);
    assert_eq!(Protocol::LocoNet.glyph(), 'L');
    assert!(Protocol::LocoNet.caps().steal_confirm);
    assert!(!Protocol::LocoNet.caps().transport.is_ip());
    assert!(Protocol::WiThrottle.caps().transport.is_ip());
}

#[test]
fn acquire_free_slot_claims_it_with_128_steps_and_our_id() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    let s = r.slot(3);
    assert_eq!(s.status, SlotStatus::InUse);
    assert_eq!(s.id, OUR_ID);
    assert_eq!(s.steps, SpeedSteps::S128);
    assert!(r.ad.is_active(0));
    let ev = r.take_events();
    assert!(has_added(&ev, "S3"));
    assert!(ev.contains(&ServerEvent::Speed {
        throttle: '0',
        speed: 0
    }));
}

#[test]
fn drive_speed_direction_and_functions() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 40,
    });
    assert_eq!(r.slot(3).spd, 41);
    r.cmd(ClientCommand::SetDirection {
        throttle: 0,
        loco: None,
        dir: Direction::Reverse,
    });
    assert_eq!(r.slot(3).dirf & 0x20, 0x20);
    for func in [0u8, 6, 10, 21] {
        r.cmd(ClientCommand::SetFunction {
            throttle: 0,
            func,
            on: true,
            all: true,
        });
    }
    let s = r.slot(3);
    assert_eq!(s.dirf, 0x20 | 0x10, "reverse + F0");
    assert_eq!(s.snd, 0b0010, "F6");
    assert_eq!(r.cs.imm.len(), 2);
    assert_eq!(&r.cs.imm[0].dcc[..], &[0x03, 0b1010_0010], "F10 group");
    assert_eq!(&r.cs.imm[1].dcc[..], &[0x03, 0xDF, 0x01], "F21 group");
    r.cmd(ClientCommand::EStop { throttle: 0 });
    assert_eq!(r.slot(3).spd, 1, "emergency stop of own loco only");
    assert!(!r.cs.received.contains(&LnMsg::Idle));
}

#[test]
fn track_power_messages_are_ignored() {
    let mut r = Rig::new();
    let mut ev = Vec::new();
    for msg in [LnMsg::GpOff, LnMsg::GpOn] {
        r.ad.decode(&msg.encode(), &mut |e| ev.push(e));
    }
    assert!(ev.is_empty(), "{ev:?}");
}

#[test]
fn slot_in_use_by_other_throttle_needs_confirmed_steal() {
    let mut r = Rig::new();
    {
        let s = r.cs.slot_mut(2);
        s.addr = 3;
        s.status = SlotStatus::InUse;
        s.id = 999;
        s.spd = 31;
    }
    r.cmd(add("S3"));
    let ev = r.take_events();
    assert!(
        ev.iter()
            .any(|e| matches!(e, ServerEvent::StealNeeded { .. }))
    );
    assert!(!has_added(&ev, "S3"));
    assert!(!r.ad.is_active(0));
    assert_eq!(r.slot(3).id, 999);

    r.cmd(ClientCommand::Steal {
        throttle: 0,
        loco: LocoId::parse("S3").unwrap(),
    });
    assert!(r.ad.is_active(0));
    assert_eq!(r.slot(3).id, OUR_ID);
    let ev = r.take_events();
    assert!(has_added(&ev, "S3"));
    assert!(ev.contains(&ServerEvent::Speed {
        throttle: '0',
        speed: 30
    }));
}

#[test]
fn common_slot_state_is_adopted() {
    let mut r = Rig::new();
    {
        let s = r.cs.slot_mut(5);
        s.addr = 1234;
        s.status = SlotStatus::Common;
        s.steps = SpeedSteps::S28;
        s.spd = 51;
        s.dirf = 0x20 | 0x10;
        s.snd = 0b0100;
    }
    r.cmd(add("L1234"));
    let ev = r.take_events();
    assert!(has_added(&ev, "L1234"));
    assert!(ev.contains(&ServerEvent::Speed {
        throttle: '0',
        speed: 50
    }));
    assert!(ev.contains(&ServerEvent::DirectionLead {
        throttle: '0',
        dir: Direction::Reverse
    }));
    assert!(ev.contains(&ServerEvent::FunctionState {
        throttle: '0',
        func: 0,
        on: true
    }));
    assert!(ev.contains(&ServerEvent::FunctionState {
        throttle: '0',
        func: 7,
        on: true
    }));
    // Existing (non-FREE) slot keeps its speed-step mode.
    assert_eq!(r.slot(1234).steps, SpeedSteps::S28);
}

#[test]
fn release_leaves_loco_running_as_common() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 20,
    });
    r.take_events();
    r.cmd(ClientCommand::ReleaseThrottle { throttle: 0 });
    let s = r.slot(3);
    assert_eq!(s.status, SlotStatus::Common);
    assert_eq!(s.spd, 21, "release does not stop the loco");
    assert!(
        r.take_events()
            .iter()
            .any(|e| matches!(e, ServerEvent::AddressRemoved { .. }))
    );
    assert!(r.ad.slot_of(0).is_none());
}

#[test]
fn no_free_slot_raises_alert() {
    let mut r = Rig::new();
    for s in &mut r.cs.slots {
        s.status = SlotStatus::InUse;
        s.addr = 100 + u16::from(s.slot);
        s.id = 1;
    }
    r.cmd(add("S3"));
    let ev = r.take_events();
    assert!(
        ev.iter()
            .any(|e| matches!(e, ServerEvent::Alert(t) if t.contains("no free slot")))
    );
    assert!(r.ad.slot_of(0).is_none());
}

#[test]
fn replug_resumes_slot_and_adopts_station_state() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 40,
    });
    r.take_events();

    r.disconnect();
    // Commands while unplugged reach nobody.
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 0,
    });
    assert_eq!(r.slot(3).spd, 41);
    // The loco keeps running; the station's state is the truth.
    r.cs.slot_mut(r.slot(3).slot).spd = 61;

    r.connect();
    let ev = r.take_events();
    assert!(!has_added(&ev, "S3"), "resume is silent: {ev:?}");
    assert!(ev.contains(&ServerEvent::Speed {
        throttle: '0',
        speed: 60
    }));
    assert!(r.ad.is_active(0));
    assert!(r.cs.received.contains(&LnMsg::RqSlData {
        slot: r.slot(3).slot
    }));
}

#[test]
fn replug_after_purge_reacquires_and_after_reuse_requests_again() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    let slot = r.slot(3).slot;
    r.disconnect();
    // Purged to COMMON while unplugged.
    r.cs.slot_mut(slot).status = SlotStatus::Common;
    r.connect();
    assert!(r.ad.is_active(0));
    assert_eq!(r.slot(3).status, SlotStatus::InUse);

    r.disconnect();
    // Slot freed and reused for another loco.
    {
        let s = r.cs.slot_mut(slot);
        s.addr = 77;
        s.status = SlotStatus::InUse;
        s.id = 5;
    }
    r.connect();
    assert!(r.ad.is_active(0));
    let s = r.slot(3);
    assert_ne!(s.slot, slot);
    assert_eq!(s.id, OUR_ID);
}

#[test]
fn unanswered_request_is_repeated_then_dropped() {
    let mut r = Rig::new();
    r.cs.mute = true;
    r.cmd(add("S3"));
    let first = r.cs.received.len();
    for _ in 0..8 {
        r.idle_poll();
    }
    assert_eq!(r.cs.received.len(), first + 1, "one retry after 8 polls");
    for _ in 0..16 {
        r.idle_poll();
    }
    let ev = r.take_events();
    assert!(
        ev.iter()
            .any(|e| matches!(e, ServerEvent::Alert(t) if t.contains("no answer")))
    );
    assert!(
        ev.iter()
            .any(|e| matches!(e, ServerEvent::AddressRemoved { .. }))
    );
    assert!(r.ad.slot_of(0).is_none());
}

#[test]
fn busy_imm_packet_is_retried() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.cs.imm_busy = 2;
    r.cmd(ClientCommand::SetFunction {
        throttle: 0,
        func: 9,
        on: true,
        all: true,
    });
    assert_eq!(r.cs.imm.len(), 1);
    assert_eq!(&r.cs.imm[0].dcc[..], &[0x03, 0b1010_0001]);
}

#[test]
fn keep_alive_only_when_idle() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 5,
    });
    let mut out = WireBuf::new();
    assert!(!r.ad.on_tick(&mut out), "speed was sent during this period");
    assert!(r.ad.on_tick(&mut out), "idle period: refresh");
    let slot = r.slot(3).slot;
    assert_eq!(LnMsg::decode(&out), Some(LnMsg::LocoSpd { slot, spd: 6 }));
}

#[test]
fn changes_from_other_throttles_are_reported() {
    let mut r = Rig::new();
    r.cmd(add("S3"));
    r.take_events();
    let slot = r.slot(3).slot;
    let mut ev = Vec::new();
    r.ad.decode(&LnMsg::LocoSpd { slot, spd: 11 }.encode(), &mut |e| {
        ev.push(e)
    });
    r.ad.decode(&LnMsg::LocoSnd { slot, snd: 0b0001 }.encode(), &mut |e| {
        ev.push(e)
    });
    // Same values again (e.g. our own echo) emit nothing.
    r.ad.decode(&LnMsg::LocoSpd { slot, spd: 11 }.encode(), &mut |e| {
        ev.push(e)
    });
    assert_eq!(
        ev,
        vec![
            ServerEvent::Speed {
                throttle: '0',
                speed: 10
            },
            ServerEvent::FunctionState {
                throttle: '0',
                func: 5,
                on: true
            },
        ]
    );
}

#[test]
fn split_messages_handles_mixed_lengths() {
    let mut wire = WireBuf::new();
    wire.extend_from_slice(&LnMsg::GpOn.encode()).unwrap();
    wire.extend_from_slice(&LnMsg::LocoAdr { addr: 3 }.encode())
        .unwrap();
    wire.extend_from_slice(&LnMsg::RqSlData { slot: 2 }.encode())
        .unwrap();
    let parts: Vec<&[u8]> = split_messages(&wire).collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[1], &[0xBF, 0x00, 0x03, 0x43]);
}

#[test]
fn speed_and_direction_requested_during_acquire_are_applied() {
    // Slot already running at speed 50 forward (left by another throttle).
    let mut r = Rig::new();
    {
        let s = r.cs.slot_mut(3);
        s.addr = 3;
        s.status = SlotStatus::Common;
        s.spd = 51;
        s.dirf = 0;
    }
    r.cs.mute = true;
    r.cmd(add("S3"));
    // Domain: "start from 0, direction from the lever" (D5) before the answer.
    r.cmd(ClientCommand::SetSpeed {
        throttle: 0,
        speed: 0,
    });
    r.cmd(ClientCommand::SetDirection {
        throttle: 0,
        loco: None,
        dir: Direction::Reverse,
    });
    r.cs.mute = false;
    for _ in 0..8 {
        r.idle_poll();
    }
    assert!(r.ad.is_active(0));
    let s = r.slot(3);
    assert_eq!(s.spd, 0, "speed 0 written to the slot");
    assert_eq!(s.dirf & 0x20, 0x20, "reverse written to the slot");
    let ev = r.take_events();
    // Last reported speed is the requested one, not the slot's 50.
    let last_speed = ev.iter().rev().find_map(|e| match e {
        ServerEvent::Speed { speed, .. } => Some(*speed),
        _ => None,
    });
    assert_eq!(last_speed, Some(0));
}

#[test]
fn bus_traffic_does_not_count_as_waiting_for_an_answer() {
    let mut ad = LnAdapter::new(OUR_ID);
    let mut out = WireBuf::new();
    ad.encode(&add("S3"), &mut out, &mut |_| {});
    let request = out.clone();
    for _ in 0..500 {
        out.clear();
        ad.decode(&LnMsg::Busy.encode(), &mut |e| panic!("{e:?}"));
        assert!(!ad.take_queued(&mut out), "nothing to repeat yet");
    }
    let repeated_after = (1..=20).find(|_| ad.poll(&mut out, &mut |e| panic!("{e:?}")));
    assert_eq!(repeated_after, Some(8), "two seconds of ticks");
    assert_eq!(out, request);
}
