//! LocoNet session task: UART ⇄ [`LnAdapter`], cable detection, bus access
//! (plan v1b §6.11, §7). Same channels as the IP session: [`PROTO_COMMANDS`],
//! [`PROTO_EVENTS`], [`CONN`], plus [`ACTIVE_PROTOCOL`].

use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Instant, Timer};
use log::{info, warn};
use longfred_proto::adapter::WireBuf;
use longfred_proto::command::Protocol;
use longfred_proto::events::ServerEvent;
use longfred_proto::loconet::{LnAdapter, LnBytes, split_messages};
use longfred_ui::LinkMode;

use super::bus::{BusTiming, CableDetector, Echo, EchoCheck, MAX_ATTEMPTS};
use crate::link::{LINK, LN_CABLE};
use crate::net::{ACTIVE_PROTOCOL, CONN, ConnState, DEVICE, PROTO_COMMANDS, PROTO_EVENTS};

/// LocoNet UART (16 666 baud 8N1, TX inverted in hardware, plan §6.11).
#[allow(async_fn_in_trait)]
pub trait LnUart {
    /// Receive one byte (also our own echo). Should wait without polling: the
    /// session calls it whenever the cable is plugged.
    ///
    /// Must be cancel-safe: the session drops this future on every timer or
    /// command wake-up, so a byte must stay in the driver's FIFO/ring until a
    /// later call returns it.
    async fn read_byte(&mut self) -> u8;
    /// Drop the bytes and errors received so far.
    fn clear_rx(&mut self);
    /// Queue one byte for transmission.
    async fn write_byte(&mut self, b: u8);
    /// Drive a 15-bit BREAK after a collision (must not exceed ~1 ms).
    async fn send_break(&mut self);
    /// Idle line level: `true` = MARK (cable plugged, bus pulled up).
    fn line_high(&mut self) -> bool;
}

/// Messages waiting for the line.
const TX_QUEUE: usize = 16;

/// Waiting messages with the attempts already spent on each.
type Queue = heapless::Deque<(LnBytes, u32), TX_QUEUE>;
/// Cable sampling period.
const CABLE_POLL: Duration = Duration::from_millis(10);
/// Adapter poll period (request timeouts, queued replies).
const POLL_PERIOD_MS: u64 = 250;
/// Echo of a byte must be back within this time (a byte takes 600 µs).
const ECHO_TIMEOUT_US: u64 = 5_000;

struct Tx {
    echo: EchoCheck,
    /// When the byte whose echo is awaited was written.
    written_us: u64,
    attempts: u32,
}

fn emit(ev: ServerEvent) {
    if PROTO_EVENTS.try_send(ev).is_err() {
        warn!("loconet: proto events channel full");
    }
}

fn enqueue(queue: &mut Queue, out: &WireBuf) {
    for m in split_messages(out) {
        let mut b = LnBytes::new();
        if b.extend_from_slice(m).is_err() {
            warn!("loconet: message too long");
            continue;
        }
        // The newest command counts most: it may be the stop.
        if queue.is_full() && queue.pop_front().is_some() {
            warn!("loconet: tx queue full, oldest message dropped");
        }
        let _ = queue.push_back((b, 0));
    }
}

/// Session task body. Runs for the whole uptime on boards with a LocoNet port:
/// cable detection always, the receiver only while the cable is plugged, the
/// drive session only while [`LINK`] is also LocoNet.
// One select loop over bus, commands, link and ticks; splitting it would
// scatter the shared adapter/bus state across helpers.
#[allow(clippy::too_many_lines)]
pub async fn run(mut uart: impl LnUart) -> ! {
    // Created on the first activation, after NVS published the device id
    // (throttle id in owned slots). Kept afterwards so a re-plugged cable resumes
    // the same slot (D12).
    let mut adapter: Option<LnAdapter> = None;
    let mut cable = CableDetector::new();
    let mut timing = BusTiming::new();
    let mut queue: Queue = Queue::new();
    let mut tx: Option<Tx> = None;
    let mut active = false;
    let mut last_poll = Instant::now();
    let mut last_tick = Instant::now();
    let cmd_rx = PROTO_COMMANDS.receiver();
    let mut out = WireBuf::new();
    let cable_tx = LN_CABLE.sender();

    loop {
        let now = Instant::now();
        let now_us = now.as_micros();

        // Cable state (sampled only while we are not transmitting).
        if tx.is_none()
            && let Some(present) = cable.sample(uart.line_high(), now.as_millis())
        {
            info!(
                "loconet: cable {}",
                if present { "plugged" } else { "unplugged" }
            );
            if present {
                // Nobody listened until now: what was received is stale, and a
                // message may be on the line.
                uart.clear_rx();
                timing.on_byte(now_us);
            }
            cable_tx.send(present);
        }

        // Session on/off follows the link and the cable.
        let want_active =
            cable.present() && LINK.try_get().is_some_and(|l| l.mode == LinkMode::LocoNet);
        if want_active != active {
            active = want_active;
            out.clear();
            queue.clear();
            tx = None;
            if active {
                info!("loconet: session up");
                let adapter = adapter.get_or_insert_with(|| {
                    let throttle_id = DEVICE.try_get().unwrap_or_default().uuid.loconet_id();
                    LnAdapter::new(throttle_id)
                });
                adapter.on_connect(&mut out, &mut emit);
                enqueue(&mut queue, &out);
                ACTIVE_PROTOCOL.sender().send(Some(Protocol::LocoNet));
                CONN.sender().send(ConnState::Connected);
            } else {
                info!("loconet: session down");
                if let Some(adapter) = adapter.as_mut() {
                    adapter.on_disconnect(&mut out);
                }
                CONN.sender().send(ConnState::Disconnected);
            }
        }

        // Start the next message when the line is free.
        if active
            && tx.is_none()
            && timing.wait_us(now_us) == 0
            && let Some((msg, spent)) = queue.pop_front()
        {
            let echo = EchoCheck::new(msg);
            if let Some(b) = echo.next_tx() {
                uart.write_byte(b).await;
            }
            tx = Some(Tx {
                echo,
                written_us: now_us,
                attempts: spent + 1,
            });
        }

        // Stuck transmission (no echo): treat as a collision.
        if let Some(t) = &tx
            && now_us.saturating_sub(t.written_us) >= ECHO_TIMEOUT_US
        {
            warn!("loconet: no echo, retrying");
            let retry = tx.take();
            collision(&mut uart, &mut timing, &mut queue, retry, now_us).await;
        }

        let wake = if let Some(t) = &tx {
            Duration::from_micros((t.written_us + ECHO_TIMEOUT_US).saturating_sub(now_us))
        } else if !queue.is_empty() {
            Duration::from_micros(timing.wait_us(now_us).max(200))
        } else {
            CABLE_POLL
        };
        let plugged = cable.present();
        let byte = async {
            if plugged {
                uart.read_byte().await
            } else {
                core::future::pending().await
            }
        };
        let cmd = async {
            if active {
                cmd_rx.receive().await
            } else {
                core::future::pending().await
            }
        };
        match select3(byte, cmd, Timer::after(wake)).await {
            Either3::First(b) => {
                let at = Instant::now().as_micros();
                timing.on_byte(at);
                let mut own_echo = false;
                if let Some(mut t) = tx.take() {
                    let echo = t.echo.on_rx(b);
                    own_echo = echo != Echo::Collision;
                    match echo {
                        Echo::Pending => {
                            if let Some(next) = t.echo.next_tx() {
                                uart.write_byte(next).await;
                                t.written_us = at;
                            }
                            tx = Some(t);
                        }
                        Echo::Complete => timing.on_sent(),
                        Echo::Collision => {
                            collision(&mut uart, &mut timing, &mut queue, Some(t), at).await;
                        }
                    }
                }
                // Our own messages are no news: a late echo of an older speed would
                // look like another throttle (plan v1b §6.11).
                if active
                    && !own_echo
                    && let Some(adapter) = adapter.as_mut()
                {
                    adapter.decode(&[b], &mut emit);
                    out.clear();
                    adapter.take_queued(&mut out);
                    enqueue(&mut queue, &out);
                }
            }
            Either3::Second(cmd) => {
                if let Some(adapter) = adapter.as_mut() {
                    out.clear();
                    adapter.encode(&cmd, &mut out, &mut emit);
                    enqueue(&mut queue, &out);
                }
            }
            Either3::Third(()) => {}
        }

        if active && let Some(adapter) = adapter.as_mut() {
            if last_poll.elapsed().as_millis() >= POLL_PERIOD_MS {
                last_poll = Instant::now();
                out.clear();
                adapter.poll(&mut out, &mut emit);
                enqueue(&mut queue, &out);
            }
            if last_tick.elapsed().as_secs() >= u64::from(adapter.tick_period_s()) {
                last_tick = Instant::now();
                out.clear();
                if adapter.on_tick(&mut out) {
                    enqueue(&mut queue, &out);
                }
            }
        }
        // Commands while the session is down are dropped: the adapter re-syncs
        // from the command station when the cable comes back (D12). On Wi-Fi the
        // queue belongs to the IP session: taking from it would lose its commands,
        // the stop included.
        if !active && crate::link::current().is_loconet() {
            while cmd_rx.try_receive().is_ok() {}
        }
    }
}

/// BREAK, back off, and put the message back at the head of the queue (or drop
/// it after [`MAX_ATTEMPTS`]).
async fn collision(
    uart: &mut impl LnUart,
    timing: &mut BusTiming,
    queue: &mut Queue,
    tx: Option<Tx>,
    at_us: u64,
) {
    uart.send_break().await;
    timing.on_collision(at_us);
    let Some(t) = tx else { return };
    if t.attempts >= MAX_ATTEMPTS {
        warn!("loconet: message dropped after {MAX_ATTEMPTS} attempts");
        let mut text = longfred_proto::model::LongText::new();
        let _ = text.push_str("LocoNet: bus busy");
        emit(ServerEvent::Alert(text));
        return;
    }
    if queue
        .push_front((t.echo.message().clone(), t.attempts))
        .is_err()
    {
        warn!("loconet: tx queue full on retry");
    }
}
