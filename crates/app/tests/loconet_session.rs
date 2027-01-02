//! The `LocoNet` session on a simulated bus: every byte takes 600 µs, the
//! throttle hears its own echo and a command station with one slot answers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use longfred_app::link::{LINK, LN_CABLE};
use longfred_app::loconet::{LnUart, run};
use longfred_app::net::{CONN, ConnState, PROTO_COMMANDS, PROTO_EVENTS};
use longfred_proto::command::{ClientCommand, LocoId};
use longfred_proto::events::ServerEvent;
use longfred_proto::loconet::{LnMsg, SlotData, SlotStatus, SpeedSteps, split_messages};
use longfred_proto::model::{Direction, ShortText};
use longfred_ui::{LinkMode, LinkView};

/// Start, 8 data and stop bits of 60 µs.
const BYTE: Duration = Duration::from_micros(600);
const SLOT: u8 = 5;

/// A command station with one slot.
struct Station {
    slot: SlotData,
    received: Vec<LnMsg>,
}

impl Station {
    fn new() -> Self {
        Self {
            slot: SlotData {
                slot: SLOT,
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
            },
            received: Vec::new(),
        }
    }

    fn answer(&mut self, msg: LnMsg) -> Option<LnMsg> {
        self.received.push(msg.clone());
        match msg {
            LnMsg::LocoAdr { addr } => self.slot.addr = addr,
            LnMsg::MoveSlots { .. } => self.slot.status = SlotStatus::InUse,
            LnMsg::RqSlData { .. } => {}
            LnMsg::WrSlData(slot) => {
                self.slot = slot;
                return Some(LnMsg::LongAck {
                    lopc: 0x6F,
                    ack1: 0x7F,
                });
            }
            LnMsg::ImmPacket(_) => {
                return Some(LnMsg::LongAck {
                    lopc: 0x6D,
                    ack1: 0x7F,
                });
            }
            LnMsg::LocoSpd { spd, .. } => {
                self.slot.spd = spd;
                return None;
            }
            LnMsg::LocoDirf { dirf, .. } => {
                self.slot.dirf = dirf;
                return None;
            }
            LnMsg::LocoSnd { snd, .. } => {
                self.slot.snd = snd;
                return None;
            }
            _ => return None,
        }
        Some(LnMsg::SlRdData(self.slot))
    }

    fn count(&self, wanted: impl Fn(&LnMsg) -> bool) -> usize {
        self.received.iter().filter(|m| wanted(m)).count()
    }
}

/// The line, the receiver of the throttle and the command station.
struct Bus {
    plugged: bool,
    /// Received bytes and when they are complete.
    rx: VecDeque<(Instant, u8)>,
    /// End of the last byte on the line.
    busy_until: Instant,
    sending: Vec<u8>,
    station: Station,
    breaks: u32,
    /// Something holds the line: nothing we send comes back.
    jammed: bool,
    reads: u32,
    level_samples: u32,
    waker: Option<Waker>,
}

impl Bus {
    fn put(&mut self, byte: u8) {
        self.busy_until = self.busy_until.max(Instant::now()) + BYTE;
        self.rx.push_back((self.busy_until, byte));
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

#[derive(Clone)]
struct SimUart(Rc<RefCell<Bus>>);

impl SimUart {
    fn new(plugged: bool) -> Self {
        Self(Rc::new(RefCell::new(Bus {
            plugged,
            rx: VecDeque::new(),
            busy_until: Instant::now(),
            sending: Vec::new(),
            station: Station::new(),
            breaks: 0,
            jammed: false,
            reads: 0,
            level_samples: 0,
            waker: None,
        })))
    }
}

impl LnUart for SimUart {
    async fn read_byte(&mut self) -> u8 {
        self.0.borrow_mut().reads += 1;
        loop {
            let next = self.0.borrow().rx.front().copied();
            match next {
                Some((at, byte)) if at <= Instant::now() => {
                    self.0.borrow_mut().rx.pop_front();
                    return byte;
                }
                Some((at, _)) => Timer::at(at).await,
                None => {
                    poll_fn(|cx| {
                        let mut bus = self.0.borrow_mut();
                        if bus.rx.is_empty() {
                            bus.waker = Some(cx.waker().clone());
                            Poll::Pending
                        } else {
                            Poll::Ready(())
                        }
                    })
                    .await;
                }
            }
        }
    }

    fn clear_rx(&mut self) {
        self.0.borrow_mut().rx.clear();
    }

    async fn write_byte(&mut self, byte: u8) {
        let mut bus = self.0.borrow_mut();
        if bus.jammed {
            return;
        }
        bus.put(byte);
        bus.sending.push(byte);
        let Some(msg) = split_messages(&bus.sending).next().and_then(LnMsg::decode) else {
            return;
        };
        bus.sending.clear();
        if let Some(answer) = bus.station.answer(msg) {
            bus.busy_until += BYTE;
            for byte in answer.encode() {
                bus.put(byte);
            }
        }
    }

    async fn send_break(&mut self) {
        let mut bus = self.0.borrow_mut();
        bus.breaks += 1;
        bus.sending.clear();
    }

    fn line_high(&mut self) -> bool {
        let mut bus = self.0.borrow_mut();
        bus.level_samples += 1;
        bus.plugged
    }
}

/// The session talks through statics, so the tests take turns.
fn take_turn(mode: LinkMode) -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    PROTO_COMMANDS.clear();
    PROTO_EVENTS.clear();
    LN_CABLE.sender().send(false);
    CONN.sender().send(ConnState::Disconnected);
    LINK.sender().send(LinkView {
        mode,
        cable_present: mode == LinkMode::LocoNet,
    });
    turn
}

fn play(uart: &SimUart, script: impl Future<Output = ()>) {
    if let Either::First(never) = block_on(select(run(uart.clone()), script)) {
        never
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(3), "timeout: {what}");
        Timer::after_millis(5).await;
    }
}

fn events() -> Vec<ServerEvent> {
    std::iter::from_fn(|| PROTO_EVENTS.try_receive().ok()).collect()
}

async fn acquire(uart: &SimUart) {
    wait_until("session up", || {
        CONN.try_get() == Some(ConnState::Connected)
    })
    .await;
    PROTO_COMMANDS
        .send(ClientCommand::AddLoco {
            throttle: 0,
            loco: LocoId::parse("S3").unwrap(),
            name: ShortText::new(),
        })
        .await;
    wait_until("slot claimed", || uart.0.borrow().station.slot.id != 0).await;
}

fn speed(speed: u8) -> ClientCommand {
    ClientCommand::SetSpeed { throttle: 0, speed }
}

fn function(func: u8) -> ClientCommand {
    ClientCommand::SetFunction {
        throttle: 0,
        func,
        on: true,
        all: true,
    }
}

#[test]
fn a_replugged_cable_keeps_slot_speed_direction_and_functions() {
    let _turn = take_turn(LinkMode::LocoNet);
    let uart = SimUart::new(true);
    play(&uart, async {
        let bus = &uart.0;
        acquire(&uart).await;
        PROTO_COMMANDS.send(speed(40)).await;
        PROTO_COMMANDS
            .send(ClientCommand::SetDirection {
                throttle: 0,
                loco: None,
                dir: Direction::Reverse,
            })
            .await;
        for func in [3, 6, 12] {
            PROTO_COMMANDS.send(function(func)).await;
        }
        wait_until("F12 sent", || {
            bus.borrow()
                .station
                .count(|m| matches!(m, LnMsg::ImmPacket(_)))
                > 0
        })
        .await;
        Timer::after_millis(50).await;
        let before = bus.borrow().station.slot;
        assert_eq!((before.spd, before.dirf, before.snd), (41, 0x24, 0x02));
        assert_eq!(bus.borrow().breaks, 0, "no collision on a quiet line");
        events();

        bus.borrow_mut().plugged = false;
        wait_until("unplugged", || LN_CABLE.try_get() == Some(false)).await;
        bus.borrow_mut().plugged = true;
        wait_until("slot asked for again", || {
            bus.borrow()
                .station
                .count(|m| matches!(m, LnMsg::RqSlData { slot: SLOT }))
                > 0
        })
        .await;
        Timer::after_millis(50).await;
        assert_eq!(bus.borrow().station.slot, before);
        assert_eq!(events(), [], "nothing changed for the operator");

        PROTO_COMMANDS.send(speed(50)).await;
        wait_until("drives on", || bus.borrow().station.slot.spd == 51).await;
        let asked = bus
            .borrow()
            .station
            .count(|m| matches!(m, LnMsg::LocoAdr { .. }));
        assert_eq!(asked, 1, "the slot was asked for once");
        assert_eq!(bus.borrow().breaks, 0);
    });
}

#[test]
fn without_a_cable_the_session_only_looks_at_the_line_level() {
    let _turn = take_turn(LinkMode::Wifi);
    let uart = SimUart::new(false);
    play(&uart, async {
        Timer::after_millis(500).await;
    });
    let bus = uart.0.borrow();
    assert_eq!(bus.reads, 0, "the receiver is not read");
    assert!(
        bus.level_samples <= 55,
        "{} samples in 500 ms",
        bus.level_samples
    );
}

#[test]
fn bytes_from_before_the_cable_was_plugged_are_dropped() {
    let _turn = take_turn(LinkMode::LocoNet);
    let uart = SimUart::new(false);
    for byte in LnMsg::Idle.encode() {
        uart.0.borrow_mut().put(byte);
    }
    play(&uart, async {
        Timer::after_millis(20).await;
        uart.0.borrow_mut().plugged = true;
        wait_until("session up", || {
            CONN.try_get() == Some(ConnState::Connected)
        })
        .await;
        Timer::after_millis(20).await;
        assert_eq!(events(), [], "a stale stop is not a stop");
        for byte in LnMsg::Idle.encode() {
            uart.0.borrow_mut().put(byte);
        }
        Timer::after_millis(20).await;
        assert_ne!(events(), [], "a new one is");
    });
}

#[test]
fn commands_for_the_wifi_session_are_left_alone() {
    for plugged in [false, true] {
        let _turn = take_turn(LinkMode::Wifi);
        let uart = SimUart::new(plugged);
        play(&uart, async {
            Timer::after_millis(300).await;
            let estop = ClientCommand::EStop { throttle: 0 };
            PROTO_COMMANDS.send(estop.clone()).await;
            Timer::after_millis(50).await;
            assert_eq!(PROTO_COMMANDS.try_receive(), Ok(estop), "cable: {plugged}");
        });
    }
}

#[test]
fn commands_for_an_unplugged_bus_are_dropped() {
    let _turn = take_turn(LinkMode::LocoNet);
    let uart = SimUart::new(false);
    play(&uart, async {
        PROTO_COMMANDS.send(speed(40)).await;
        Timer::after_millis(50).await;
        assert!(PROTO_COMMANDS.is_empty());
    });
}

#[test]
fn own_echo_is_not_news_for_the_operator() {
    let _turn = take_turn(LinkMode::LocoNet);
    let uart = SimUart::new(true);
    play(&uart, async {
        acquire(&uart).await;
        Timer::after_millis(50).await;
        events();
        for step in 1..=10 {
            PROTO_COMMANDS.send(speed(step)).await;
        }
        wait_until("last speed", || uart.0.borrow().station.slot.spd == 11).await;
        Timer::after_millis(50).await;
        assert_eq!(events(), []);
    });
}

#[test]
fn a_full_queue_keeps_the_newest_command() {
    let _turn = take_turn(LinkMode::LocoNet);
    let uart = SimUart::new(true);
    play(&uart, async {
        let bus = &uart.0;
        acquire(&uart).await;
        PROTO_COMMANDS.send(speed(40)).await;
        wait_until("driving", || bus.borrow().station.slot.spd == 41).await;
        bus.borrow_mut().jammed = true;
        for _ in 0..10 {
            PROTO_COMMANDS.send(function(0)).await;
            PROTO_COMMANDS.send(function(5)).await;
        }
        PROTO_COMMANDS
            .send(ClientCommand::EStop { throttle: 0 })
            .await;
        wait_until("queued", || PROTO_COMMANDS.is_empty()).await;
        bus.borrow_mut().jammed = false;
        wait_until("emergency stop", || bus.borrow().station.slot.spd == 1).await;
    });
}
