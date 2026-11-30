//! LocoNet throttle adapter: `ClientCommand` ↔ LocoNet slot protocol (Digitrax).
//!
//! Plan: `docs/plans/v1b/software.md` §7.4, §8.2, §8.3.
//!
//! Acquiring a locomotive is a request/response exchange:
//!
//! ```text
//! OPC_LOCO_ADR(addr) → OPC_SL_RD_DATA(slot, status)
//!   FREE / COMMON / IDLE → OPC_MOVE_SLOTS(slot, slot) (NULL MOVE) → OPC_SL_RD_DATA(IN_USE)
//!                          → OPC_WR_SL_DATA(our throttle id) → active
//!   IN_USE, our id       → active
//!   IN_USE, foreign id   → ServerEvent::StealNeeded → ClientCommand::Steal → NULL MOVE …
//! ```
//!
//! Replies that need a transmission (NULL MOVE, ID write, retries) are queued while
//! decoding and handed out by [`LnAdapter::poll`]; the LocoNet session calls `poll`
//! after every decoded message and on its periodic tick.
//!
//! Wire bytes in `out` are whole LocoNet messages back to back; the bus layer
//! splits them by opcode length and sends each with carrier-detect backoff.

use crate::adapter::WireBuf;
use crate::command::{ClientCommand, LocoId};
use crate::events::ServerEvent;
use crate::model::{
    Direction, LocoAddr, LongText, MAX_FUNCTIONS, MAX_THROTTLES, TrackPower, throttle_char,
};

use super::framer::{FrameEvent, LnFramer};
use super::msg::{ImmPacket, LnBytes, LnMsg, opc};
use super::slot::{
    LN_SPEED_ESTOP, MAX_IMM_FUNCTION, SlotData, SlotStatus, SpeedSteps, dcc_function_packet,
    direction_from_dirf, dirf_from, functions_from_slot, ln_addr, snd_from, speed_from_ln,
    speed_to_ln,
};

/// Polls (session tick, 250 ms) without an answer before a request is repeated.
const REQUEST_TIMEOUT_POLLS: u8 = 8;
/// Attempts of one acquisition step before giving up with an alert.
const REQUEST_ATTEMPTS: u8 = 3;
/// Attempts of an `OPC_IMM_PACKET` refused with LACK "busy".
const IMM_ATTEMPTS: u8 = 5;
/// DCC repeat count for function packets sent through `OPC_IMM_PACKET`.
const IMM_REPEATS: u8 = 4;
/// Seconds between keep-alive refreshes of an active slot (DT200 purge ~200 s).
pub const REFRESH_PERIOD_S: u32 = 100;
/// Queued transmissions produced while decoding.
const TX_QUEUE: usize = 8;

/// Text of the alert emitted when the command station has no free slot.
pub const ALERT_NO_FREE_SLOT: &str = "LocoNet: no free slot";
/// Text of the alert emitted when the command station does not answer.
pub const ALERT_NO_ANSWER: &str = "LocoNet: no answer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// `OPC_LOCO_ADR` sent, waiting for the slot.
    Requesting,
    /// Slot known, `OPC_RQ_SL_DATA` sent after a reconnect.
    Rechecking { slot: u8 },
    /// NULL MOVE sent, waiting for IN_USE.
    Acquiring { slot: u8, was_free: bool },
    /// Slot owned by another throttle; waiting for the operator's decision.
    StealPending { slot: u8 },
    /// Operator confirmed; NULL MOVE sent to take the slot over.
    Stealing { slot: u8 },
    /// Slot owned by us.
    Active { slot: u8 },
}

impl State {
    const fn slot(self) -> Option<u8> {
        match self {
            Self::Requesting => None,
            Self::Rechecking { slot }
            | Self::Acquiring { slot, .. }
            | Self::StealPending { slot }
            | Self::Stealing { slot }
            | Self::Active { slot } => Some(slot),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    throttle: u8,
    loco: LocoId,
    state: State,
    /// Session polls since the last request of the current step.
    polls: u8,
    attempts: u8,
    steps: SpeedSteps,
    speed: u8,
    dir: Direction,
    functions: [bool; MAX_FUNCTIONS],
    /// Something was sent for this slot since the last keep-alive tick.
    sent_since_tick: bool,
    /// Speed requested before the slot was ours; applied on activation.
    pending_speed: Option<u8>,
    /// Direction requested before the slot was ours; applied on activation.
    pending_dir: Option<Direction>,
}

impl Entry {
    fn new(throttle: u8, loco: LocoId) -> Self {
        Self {
            throttle,
            loco,
            state: State::Requesting,
            polls: 0,
            attempts: 1,
            steps: SpeedSteps::S128,
            speed: 0,
            dir: Direction::Forward,
            functions: [false; MAX_FUNCTIONS],
            sent_since_tick: false,
            pending_speed: None,
            pending_dir: None,
        }
    }

    fn addr_text(&self) -> LocoAddr {
        let mut a = LocoAddr::new();
        let _ = a.push_str(self.loco.to_wire().as_str());
        a
    }

    fn tchar(&self) -> char {
        throttle_char(usize::from(self.throttle))
    }
}

#[derive(Clone, Debug)]
struct PendingImm {
    packet: ImmPacket,
    attempts: u8,
}

/// LocoNet adapter. One entry per throttle slot (in practice one, §7.2 D8).
#[derive(Clone, Debug)]
pub struct LnAdapter {
    throttle_id: u16,
    entries: heapless::Vec<Entry, MAX_THROTTLES>,
    tx: heapless::Vec<LnBytes, TX_QUEUE>,
    framer: LnFramer,
    track_power: Option<bool>,
    last_imm: Option<PendingImm>,
    retry_imm: bool,
}

impl LnAdapter {
    /// `throttle_id` is written into owned slots (ID1/ID2, 14 bits). Derive it from
    /// the persisted device id so a restarted throttle recognises its own slots.
    #[must_use]
    pub fn new(throttle_id: u16) -> Self {
        Self {
            throttle_id: throttle_id & 0x3FFF,
            entries: heapless::Vec::new(),
            tx: heapless::Vec::new(),
            framer: LnFramer::new(),
            track_power: None,
            last_imm: None,
            retry_imm: false,
        }
    }

    /// Throttle id written into owned slots.
    #[must_use]
    pub const fn throttle_id(&self) -> u16 {
        self.throttle_id
    }

    /// Slot number owned (or being acquired) for `throttle`, if any.
    #[must_use]
    pub fn slot_of(&self, throttle: u8) -> Option<u8> {
        self.entry(throttle).and_then(|e| e.state.slot())
    }

    /// `true` once `throttle` owns its slot.
    #[must_use]
    pub fn is_active(&self, throttle: u8) -> bool {
        self.entry(throttle)
            .is_some_and(|e| matches!(e.state, State::Active { .. }))
    }

    /// Seconds between [`Self::on_tick`] calls the session should use.
    #[must_use]
    pub const fn tick_period_s(&self) -> u32 {
        REFRESH_PERIOD_S
    }

    /// Bus (re)connected: re-check known slots, repeat pending requests.
    pub fn on_connect(&mut self, out: &mut WireBuf, _emit: &mut dyn FnMut(ServerEvent)) {
        self.framer.reset();
        self.tx.clear();
        self.retry_imm = false;
        for i in 0..self.entries.len() {
            let e = &mut self.entries[i];
            e.polls = 0;
            e.attempts = 1;
            let msg = match e.state.slot() {
                Some(slot) => {
                    e.state = State::Rechecking { slot };
                    LnMsg::RqSlData { slot }
                }
                None => {
                    e.state = State::Requesting;
                    LnMsg::LocoAdr {
                        addr: ln_addr(e.loco),
                    }
                }
            };
            put(out, &msg);
        }
    }

    /// Bus lost (cable unplugged). Nothing can be sent; slot ownership is kept
    /// locally so the next [`Self::on_connect`] resumes it (§7.4).
    pub fn on_disconnect(&mut self, _out: &mut WireBuf) {
        self.framer.reset();
        self.tx.clear();
    }

    /// Encode one domain command.
    pub fn encode(
        &mut self,
        cmd: &ClientCommand,
        out: &mut WireBuf,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        match cmd {
            ClientCommand::AddLoco { throttle, loco, .. } => {
                self.add_loco(*throttle, *loco, out, emit)
            }
            ClientCommand::ReleaseThrottle { throttle } => self.release(*throttle, out, emit),
            ClientCommand::SetSpeed { throttle, speed } => {
                if let Some(e) = self.entry_mut(*throttle) {
                    e.speed = (*speed).min(crate::model::MAX_SPEED);
                    e.pending_speed = Some(e.speed);
                    if let State::Active { slot } = e.state {
                        e.pending_speed = None;
                        e.sent_since_tick = true;
                        put(
                            out,
                            &LnMsg::LocoSpd {
                                slot,
                                spd: speed_to_ln(e.speed),
                            },
                        );
                    }
                }
            }
            ClientCommand::EStop { throttle } => {
                if let Some(e) = self.entry_mut(*throttle) {
                    e.speed = 0;
                    e.pending_speed = Some(0);
                    if let State::Active { slot } = e.state {
                        e.pending_speed = None;
                        e.sent_since_tick = true;
                        put(
                            out,
                            &LnMsg::LocoSpd {
                                slot,
                                spd: LN_SPEED_ESTOP,
                            },
                        );
                    }
                }
            }
            ClientCommand::SetDirection { throttle, dir, .. } => {
                if let Some(e) = self.entry_mut(*throttle) {
                    e.dir = *dir;
                    e.pending_dir = Some(*dir);
                    if let State::Active { slot } = e.state {
                        e.pending_dir = None;
                        e.sent_since_tick = true;
                        put(
                            out,
                            &LnMsg::LocoDirf {
                                slot,
                                dirf: dirf_from(e.dir, &e.functions),
                            },
                        );
                    }
                }
            }
            ClientCommand::SetFunction {
                throttle, func, on, ..
            } => self.set_function(*throttle, *func, *on, out),
            ClientCommand::TrackPower(on) => {
                put(out, if *on { &LnMsg::GpOn } else { &LnMsg::GpOff });
            }
            ClientCommand::Steal { throttle, .. } => {
                if let Some(e) = self.entry_mut(*throttle)
                    && let State::StealPending { slot } = e.state
                {
                    e.state = State::Stealing { slot };
                    e.polls = 0;
                    e.attempts = 1;
                    put(
                        out,
                        &LnMsg::MoveSlots {
                            src: slot,
                            dst: slot,
                        },
                    );
                }
            }
            ClientCommand::SetDeadManSwitch(_) | ClientCommand::Pair { .. } => {}
        }
    }

    /// Feed received bus bytes (any chunking). Our own echo is filtered by the bus
    /// layer; if it still arrives it matches local state and emits nothing.
    pub fn decode(&mut self, data: &[u8], emit: &mut dyn FnMut(ServerEvent)) {
        for &b in data {
            if let Some(FrameEvent::Message(frame)) = self.framer.push(b)
                && let Some(msg) = LnMsg::decode(&frame)
            {
                self.on_message(&msg, emit);
            }
        }
    }

    /// Handle one decoded message.
    pub fn on_message(&mut self, msg: &LnMsg, emit: &mut dyn FnMut(ServerEvent)) {
        match msg {
            LnMsg::GpOn => self.set_track_power(true, emit),
            LnMsg::GpOff => self.set_track_power(false, emit),
            LnMsg::Idle => {
                let mut text = LongText::new();
                let _ = text.push_str("E-STOP");
                emit(ServerEvent::Message(text));
            }
            LnMsg::SlRdData(s) => self.on_slot_data(s, emit),
            LnMsg::LocoSpd { slot, spd } => {
                if let Some(i) = self.active_index(*slot) {
                    let speed = speed_from_ln(*spd);
                    let e = &mut self.entries[i];
                    if e.speed != speed {
                        e.speed = speed;
                        emit(ServerEvent::Speed {
                            throttle: e.tchar(),
                            speed,
                        });
                    }
                }
            }
            LnMsg::LocoDirf { slot, dirf } => {
                if let Some(i) = self.active_index(*slot) {
                    let snd = snd_from(&self.entries[i].functions);
                    self.adopt_dir_and_functions(i, *dirf, snd, emit);
                }
            }
            LnMsg::LocoSnd { slot, snd } => {
                if let Some(i) = self.active_index(*slot) {
                    let e = &self.entries[i];
                    let dirf = dirf_from(e.dir, &e.functions);
                    self.adopt_dir_and_functions(i, dirf, *snd, emit);
                }
            }
            LnMsg::LongAck { lopc, ack1 } => self.on_long_ack(*lopc, *ack1, emit),
            _ => {}
        }
    }

    /// Hand out queued transmissions and run request timeouts. Call after every
    /// decoded message and on the session's periodic tick (250 ms).
    pub fn poll(&mut self, out: &mut WireBuf, emit: &mut dyn FnMut(ServerEvent)) -> bool {
        let mut wrote = false;
        for m in self.tx.iter() {
            if out.extend_from_slice(m).is_ok() {
                wrote = true;
            }
        }
        self.tx.clear();
        if self.retry_imm {
            self.retry_imm = false;
            if let Some(p) = &self.last_imm {
                put(out, &LnMsg::ImmPacket(p.packet.clone()));
                wrote = true;
            }
        }
        wrote |= self.run_timeouts(out, emit);
        wrote
    }

    /// Keep-alive: re-send the speed of active slots that saw no traffic since
    /// the previous tick, so the command station does not purge them.
    pub fn on_tick(&mut self, out: &mut WireBuf) -> bool {
        let mut wrote = false;
        for e in self.entries.iter_mut() {
            if let State::Active { slot } = e.state {
                if !e.sent_since_tick {
                    put(
                        out,
                        &LnMsg::LocoSpd {
                            slot,
                            spd: speed_to_ln(e.speed),
                        },
                    );
                    wrote = true;
                }
                e.sent_since_tick = false;
            }
        }
        wrote
    }

    // --- commands -------------------------------------------------------------

    fn add_loco(
        &mut self,
        throttle: u8,
        loco: LocoId,
        out: &mut WireBuf,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        if let Some(e) = self.entry(throttle) {
            if e.loco == loco && matches!(e.state, State::Active { .. }) {
                emit(ServerEvent::AddressAdded {
                    throttle: e.tchar(),
                    addr: e.addr_text(),
                    entry: LongText::new(),
                });
                return;
            }
            self.release(throttle, out, emit);
        }
        if self.entries.push(Entry::new(throttle, loco)).is_ok() {
            put(
                out,
                &LnMsg::LocoAdr {
                    addr: ln_addr(loco),
                },
            );
        }
    }

    fn release(&mut self, throttle: u8, out: &mut WireBuf, emit: &mut dyn FnMut(ServerEvent)) {
        let Some(pos) = self.entries.iter().position(|e| e.throttle == throttle) else {
            return;
        };
        let e = self.entries.swap_remove(pos);
        if let State::Active { slot } = e.state {
            let stat1 = SlotStatus::Common.bits() | e.steps.bits();
            put(out, &LnMsg::SlotStat1 { slot, stat1 });
            emit(ServerEvent::AddressRemoved {
                throttle: e.tchar(),
                addr: e.addr_text(),
                entry: LongText::new(),
            });
        }
    }

    fn set_function(&mut self, throttle: u8, func: u8, on: bool, out: &mut WireBuf) {
        let Some(e) = self.entry_mut(throttle) else {
            return;
        };
        let Some(state) = e.functions.get_mut(usize::from(func)) else {
            return;
        };
        *state = on;
        let State::Active { slot } = e.state else {
            return;
        };
        e.sent_since_tick = true;
        match func {
            0..=4 => put(
                out,
                &LnMsg::LocoDirf {
                    slot,
                    dirf: dirf_from(e.dir, &e.functions),
                },
            ),
            5..=8 => put(
                out,
                &LnMsg::LocoSnd {
                    slot,
                    snd: snd_from(&e.functions),
                },
            ),
            9..=MAX_IMM_FUNCTION => {
                if let Some(dcc) = dcc_function_packet(e.loco, func, &e.functions) {
                    let packet = ImmPacket {
                        dcc,
                        repeats: IMM_REPEATS,
                    };
                    put(out, &LnMsg::ImmPacket(packet.clone()));
                    self.last_imm = Some(PendingImm {
                        packet,
                        attempts: 1,
                    });
                }
            }
            _ => {}
        }
    }

    // --- replies --------------------------------------------------------------

    fn on_slot_data(&mut self, s: &SlotData, emit: &mut dyn FnMut(ServerEvent)) {
        // Slot 0 (dispatch), and 0x7B/0x7C (fast clock, programming) carry no loco.
        if s.slot == 0 || s.slot >= 0x70 {
            return;
        }
        self.set_track_power(s.track_power_on(), emit);
        for i in 0..self.entries.len() {
            let e = self.entries[i];
            let ours = s.addr == ln_addr(e.loco);
            match e.state {
                State::Requesting if ours => self.take_slot(i, s, false, emit),
                State::Rechecking { slot } if slot == s.slot => {
                    if ours {
                        self.take_slot(i, s, true, emit);
                    } else {
                        // Slot was purged and reused for another loco: start over.
                        self.restart_request(i);
                    }
                }
                State::Acquiring { slot, was_free }
                    if slot == s.slot && ours && s.status == SlotStatus::InUse =>
                {
                    // A slot that was FREE gets 128 speed steps (§8.2).
                    let steps = if was_free { SpeedSteps::S128 } else { s.steps };
                    self.activate(i, s, steps, emit);
                }
                State::Stealing { slot }
                    if slot == s.slot && ours && s.status == SlotStatus::InUse =>
                {
                    self.activate(i, s, s.steps, emit);
                }
                State::Active { slot } if slot == s.slot => {
                    if !ours {
                        self.restart_request(i);
                    } else if s.status != SlotStatus::InUse {
                        // Purged to COMMON/IDLE while we drove: take it back.
                        self.entries[i].state = State::Acquiring {
                            slot,
                            was_free: false,
                        };
                        self.entries[i].polls = 0;
                        self.queue(LnMsg::MoveSlots {
                            src: slot,
                            dst: slot,
                        });
                    } else {
                        self.adopt_slot(i, s, emit);
                    }
                }
                _ => {}
            }
        }
    }

    /// Slot answer to `OPC_LOCO_ADR` (or to a re-check after reconnect).
    fn take_slot(
        &mut self,
        i: usize,
        s: &SlotData,
        recheck: bool,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        let slot = s.slot;
        self.entries[i].polls = 0;
        self.entries[i].attempts = 1;
        match s.status {
            SlotStatus::InUse if s.id == self.throttle_id => {
                if recheck {
                    // Cable re-plugged: resume without re-announcing the loco and
                    // adopt the station's state (§7.4); nothing queued meanwhile applies.
                    self.entries[i].state = State::Active { slot };
                    self.entries[i].pending_speed = None;
                    self.entries[i].pending_dir = None;
                    self.adopt_slot(i, s, emit);
                } else {
                    self.activate(i, s, s.steps, emit);
                }
            }
            SlotStatus::InUse => {
                // Owned by another throttle (also: taken over while we were unplugged).
                self.entries[i].state = State::StealPending { slot };
                emit_steal(&self.entries[i], emit);
            }
            SlotStatus::Free | SlotStatus::Common | SlotStatus::Idle => {
                self.entries[i].state = State::Acquiring {
                    slot,
                    was_free: s.status == SlotStatus::Free,
                };
                self.queue(LnMsg::MoveSlots {
                    src: slot,
                    dst: slot,
                });
            }
        }
    }

    /// Slot is IN_USE for us: claim it with our id and adopt its state.
    fn activate(
        &mut self,
        i: usize,
        s: &SlotData,
        steps: SpeedSteps,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        let was_active = matches!(self.entries[i].state, State::Active { .. });
        if s.id != self.throttle_id || steps != s.steps {
            let mut w = *s;
            w.status = SlotStatus::InUse;
            w.steps = steps;
            w.id = self.throttle_id;
            self.queue(LnMsg::WrSlData(w));
        }
        let e = &mut self.entries[i];
        e.state = State::Active { slot: s.slot };
        e.steps = steps;
        e.polls = 0;
        e.attempts = 1;
        if was_active {
            self.adopt_slot(i, s, emit);
            return;
        }
        // Newly owned: report the command station's full state once.
        let t = e.tchar();
        emit(ServerEvent::AddressAdded {
            throttle: t,
            addr: e.addr_text(),
            entry: LongText::new(),
        });
        e.speed = speed_from_ln(s.spd);
        e.dir = direction_from_dirf(s.dirf);
        emit(ServerEvent::Speed {
            throttle: t,
            speed: e.speed,
        });
        emit(ServerEvent::DirectionLead {
            throttle: t,
            dir: e.dir,
        });
        for (func, on) in functions_from_slot(s.dirf, s.snd).into_iter().enumerate() {
            e.functions[func] = on;
            emit(ServerEvent::FunctionState {
                throttle: t,
                func: func as u8,
                on,
            });
        }
        // F9+ live only in the command station's packet refresh (if at all): unknown.
        e.functions[9..].fill(false);
        self.apply_pending(i, emit);
    }

    /// Speed / direction the domain asked for while the slot was being acquired
    /// (e.g. "start from 0" after the Wi-Fi → LocoNet handover, D5).
    fn apply_pending(&mut self, i: usize, emit: &mut dyn FnMut(ServerEvent)) {
        let e = &mut self.entries[i];
        let State::Active { slot } = e.state else {
            return;
        };
        let t = e.tchar();
        let speed = e.pending_speed.take();
        let dir = e.pending_dir.take();
        if let Some(speed) = speed {
            e.speed = speed;
            emit(ServerEvent::Speed { throttle: t, speed });
        }
        if let Some(dir) = dir {
            e.dir = dir;
            emit(ServerEvent::DirectionLead { throttle: t, dir });
        }
        let dirf = dirf_from(e.dir, &e.functions);
        let spd = speed_to_ln(e.speed);
        if dir.is_some() {
            self.queue(LnMsg::LocoDirf { slot, dirf });
        }
        if speed.is_some() {
            self.queue(LnMsg::LocoSpd { slot, spd });
        }
    }

    /// Take speed, direction and F0–F8 from slot data; emit only changes.
    fn adopt_slot(&mut self, i: usize, s: &SlotData, emit: &mut dyn FnMut(ServerEvent)) {
        let speed = speed_from_ln(s.spd);
        let e = &mut self.entries[i];
        if e.speed != speed {
            e.speed = speed;
            emit(ServerEvent::Speed {
                throttle: e.tchar(),
                speed,
            });
        }
        self.adopt_dir_and_functions(i, s.dirf, s.snd, emit);
    }

    fn adopt_dir_and_functions(
        &mut self,
        i: usize,
        dirf: u8,
        snd: u8,
        emit: &mut dyn FnMut(ServerEvent),
    ) {
        let e = &mut self.entries[i];
        let t = e.tchar();
        let dir = direction_from_dirf(dirf);
        if e.dir != dir {
            e.dir = dir;
            emit(ServerEvent::DirectionLead { throttle: t, dir });
        }
        for (func, on) in functions_from_slot(dirf, snd).into_iter().enumerate() {
            if e.functions[func] != on {
                e.functions[func] = on;
                emit(ServerEvent::FunctionState {
                    throttle: t,
                    func: func as u8,
                    on,
                });
            }
        }
    }

    fn on_long_ack(&mut self, lopc: u8, ack1: u8, emit: &mut dyn FnMut(ServerEvent)) {
        match lopc | 0x80 {
            opc::LOCO_ADR if ack1 == 0 => {
                // No free slot: drop every pending request.
                let mut k = 0;
                while k < self.entries.len() {
                    if self.entries[k].state == State::Requesting {
                        self.entries.swap_remove(k);
                        emit(alert(ALERT_NO_FREE_SLOT));
                    } else {
                        k += 1;
                    }
                }
            }
            opc::IMM_PACKET if ack1 == 0 => {
                if let Some(p) = &mut self.last_imm {
                    if p.attempts < IMM_ATTEMPTS {
                        p.attempts += 1;
                        self.retry_imm = true;
                    } else {
                        self.last_imm = None;
                    }
                }
            }
            opc::IMM_PACKET => self.last_imm = None,
            _ => {}
        }
    }

    fn run_timeouts(&mut self, out: &mut WireBuf, emit: &mut dyn FnMut(ServerEvent)) -> bool {
        let mut wrote = false;
        let mut k = 0;
        while k < self.entries.len() {
            let e = &mut self.entries[k];
            let msg = match e.state {
                State::Requesting => Some(LnMsg::LocoAdr {
                    addr: ln_addr(e.loco),
                }),
                State::Rechecking { slot } => Some(LnMsg::RqSlData { slot }),
                State::Acquiring { slot, .. } | State::Stealing { slot } => {
                    Some(LnMsg::MoveSlots {
                        src: slot,
                        dst: slot,
                    })
                }
                State::StealPending { .. } | State::Active { .. } => None,
            };
            let Some(msg) = msg else {
                k += 1;
                continue;
            };
            e.polls = e.polls.saturating_add(1);
            if e.polls < REQUEST_TIMEOUT_POLLS {
                k += 1;
                continue;
            }
            e.polls = 0;
            if e.attempts >= REQUEST_ATTEMPTS {
                let gone = self.entries.swap_remove(k);
                emit(ServerEvent::AddressRemoved {
                    throttle: gone.tchar(),
                    addr: gone.addr_text(),
                    entry: LongText::new(),
                });
                emit(alert(ALERT_NO_ANSWER));
                continue;
            }
            e.attempts += 1;
            put(out, &msg);
            wrote = true;
            k += 1;
        }
        wrote
    }

    // --- helpers --------------------------------------------------------------

    fn restart_request(&mut self, i: usize) {
        let e = &mut self.entries[i];
        e.state = State::Requesting;
        e.polls = 0;
        e.attempts = 1;
        let addr = ln_addr(e.loco);
        self.queue(LnMsg::LocoAdr { addr });
    }

    fn set_track_power(&mut self, on: bool, emit: &mut dyn FnMut(ServerEvent)) {
        if self.track_power != Some(on) {
            self.track_power = Some(on);
            emit(ServerEvent::TrackPower(if on {
                TrackPower::On
            } else {
                TrackPower::Off
            }));
        }
    }

    fn queue(&mut self, msg: LnMsg) {
        let _ = self.tx.push(msg.encode());
    }

    fn entry(&self, throttle: u8) -> Option<&Entry> {
        self.entries.iter().find(|e| e.throttle == throttle)
    }

    fn entry_mut(&mut self, throttle: u8) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.throttle == throttle)
    }

    fn active_index(&self, slot: u8) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.state == State::Active { slot })
    }
}

fn emit_steal(e: &Entry, emit: &mut dyn FnMut(ServerEvent)) {
    emit(ServerEvent::StealNeeded {
        throttle: e.tchar(),
        addr: e.addr_text(),
        entry: LongText::new(),
    });
}

fn alert(text: &str) -> ServerEvent {
    let mut t = LongText::new();
    let _ = t.push_str(text);
    ServerEvent::Alert(t)
}

fn put(out: &mut WireBuf, msg: &LnMsg) {
    let _ = out.extend_from_slice(&msg.encode());
}

/// Split concatenated adapter output into single LocoNet messages.
pub fn split_messages(mut wire: &[u8]) -> impl Iterator<Item = &[u8]> {
    core::iter::from_fn(move || {
        let (&op, _) = wire.split_first()?;
        let len = match super::msg::fixed_len(op) {
            Some(n) => n,
            None => usize::from(*wire.get(1)?),
        };
        if len == 0 || len > wire.len() {
            wire = &[];
            return None;
        }
        let (m, rest) = wire.split_at(len);
        wire = rest;
        Some(m)
    })
}
