//! The drivers of `longfred-app`, unchanged, against the modelled board.
//!
//! These are the tests that make the emulator worth having: a pin map, a
//! register sequence or a panel command that is wrong shows up here the way
//! it would on the handset.

use std::sync::Mutex;

use embassy_futures::block_on;
use embassy_futures::select::select;
use embassy_time::{Duration, with_timeout};
use embedded_hal_async::digital::Wait;
use embedded_hal_async::i2c::{ErrorKind, I2c};
use longfred_app::board::raw::{ButtonId, DIRECTION_NEUTRAL, RAW_CHANNEL, RawEvent, SwitchId};
use longfred_app::board::surfaces::LONGFRED_EXPANDERS;
use longfred_app::input::tca9555;
use longfred_app::power::charger::{self, ChargeStat, VbusStat};
use longfred_app::ui::panel::{I2cPanel, PanelProfile, Ssd13xx};
use longfred_ui::panel::Framebuffer;

use crate::board::{self, Board};
use crate::controls::{Control, Controls, Lever};
use crate::hw::Hw;
use crate::hw::i2c::FakeI2c;
use crate::hw::pin::FakePin;

/// Tests that use the raw-event channel or the log take turns.
static SERIAL: Mutex<()> = Mutex::new(());

pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Log lines of the whole test process (the self-test reports through `log`).
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let mut lines = LOG
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        lines.push(format!("{} {}", record.level(), record.args()));
    }

    fn flush(&self) {}
}

pub(crate) fn capture_logs() {
    // Only the first call installs it; the others find it in place.
    let _ = log::set_logger(&Capture);
    log::set_max_level(log::LevelFilter::Info);
}

pub(crate) fn logged(needle: &str) -> usize {
    let lines = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    lines.iter().filter(|l| l.contains(needle)).count()
}

/// A board the tests rely on; a renamed id must fail them, not skip them.
#[allow(clippy::panic, reason = "a missing board must fail the test")]
pub(crate) fn require(id: &str) -> &'static Board {
    match board::by_id(id) {
        Some(board) => board,
        None => panic!("board {id} is not in the table"),
    }
}

/// Interfaces of the namespace: the loopback, and two dummy links with an
/// address each, one of them with the default route.
const NAMESPACE_SETUP: &str = "ip link set lo up && \
    ip link add d0 type dummy && ip addr add 192.168.77.2/24 dev d0 && ip link set d0 up && \
    ip route add default via 192.168.77.1 dev d0 onlink && \
    ip link add d1 type dummy && ip addr add 192.168.78.2/24 dev d1 && ip link set d1 up";

/// For tests that put packets on a network: the test runs again in a network
/// namespace of its own (`unshare -Urn`) and nothing leaves the process's
/// machine. Returns `true` inside the namespace, where the caller goes on
/// with the test; outside it runs the namespaced copy and checks that it
/// passed, or says why it was skipped, and returns `false`. With
/// `LONGFRED_REQUIRE_NET_TESTS` set, a skip is a failure.
pub(crate) fn namespaced(test: &str) -> bool {
    use std::process::{Command, Stdio};
    if std::env::var_os("LONGFRED_TEST_NS").is_some() {
        return true;
    }
    let usable = Command::new("unshare")
        .args(["-Urn", "ip", "link"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !usable {
        let why = "no network namespaces (unshare -Urn and ip are needed)";
        // CI sets this, so a runner that cannot do it fails instead of
        // quietly testing nothing.
        assert!(
            std::env::var_os("LONGFRED_REQUIRE_NET_TESTS").is_none(),
            "{test}: {why}"
        );
        eprintln!("skipped {test}: {why}");
        return false;
    }
    let exe = some(std::env::current_exe().ok(), "test executable");
    let status = Command::new("unshare")
        .args(["-Urn", "sh", "-c"])
        .arg(format!(
            "{NAMESPACE_SETUP} && exec \"$0\" --exact {test} --nocapture --test-threads=1"
        ))
        .arg(exe)
        .env("LONGFRED_TEST_NS", "1")
        .status();
    assert!(
        status.is_ok_and(|s| s.success()),
        "{test} failed in its namespace"
    );
    false
}

/// The value, or a failed test saying what was missing.
#[allow(clippy::panic, reason = "a missing value must fail the test")]
pub(crate) fn some<T>(value: Option<T>, what: &str) -> T {
    match value {
        Some(v) => v,
        None => panic!("{what}"),
    }
}

pub(crate) fn board_hw(board: &'static Board) -> (&'static Hw, &'static Controls) {
    let hw: &'static Hw = Box::leak(Box::new(board.hw(false, 80)));
    let controls: &'static Controls = Box::leak(Box::new(board.controls(hw)));
    (hw, controls)
}

const F_KEYS: [ButtonId; 9] = [
    ButtonId::F0,
    ButtonId::F1,
    ButtonId::F2,
    ButtonId::F3,
    ButtonId::F4,
    ButtonId::F5,
    ButtonId::F6,
    ButtonId::F7,
    ButtonId::F8,
];

/// What the self-test and the driver log when something is wrong.
const COMPLAINTS: [&str; 5] = [
    "low at rest",
    "stays high",
    "bridged",
    "read failed",
    "configure failed",
];

/// Every button of the handset and the event the firmware must report for it.
fn buttons() -> Vec<(Control, ButtonId)> {
    let mut all: Vec<_> = (0..=8u8)
        .map(|n| (Control::F(n), F_KEYS[usize::from(n)]))
        .collect();
    all.extend([
        (Control::Up, ButtonId::JoyUp),
        (Control::Down, ButtonId::JoyDown),
        (Control::Left, ButtonId::JoyLeft),
        (Control::Right, ButtonId::JoyRight),
        (Control::Push, ButtonId::JoyMenu),
        (Control::Menu, ButtonId::Menu),
        (Control::Back, ButtonId::Stop),
        (Control::EStop, ButtonId::EStop),
        (Control::Shift1, ButtonId::Shift1),
        (Control::Shift2, ButtonId::Shift2),
    ]);
    all
}

async fn next_event() -> Option<RawEvent> {
    with_timeout(Duration::from_millis(1500), RAW_CHANNEL.receive())
        .await
        .ok()
}

async fn quiet() -> bool {
    with_timeout(Duration::from_millis(300), RAW_CHANNEL.receive())
        .await
        .is_err()
}

/// Run the real expander driver and press everything.
async fn press_everything(controls: &Controls) {
    assert_eq!(
        next_event().await,
        Some(RawEvent::Switch(SwitchId::Direction, DIRECTION_NEUTRAL)),
        "the lever is reported once at start"
    );
    for (control, id) in buttons() {
        controls.set(control, true);
        assert_eq!(
            next_event().await,
            Some(RawEvent::Button(id, true)),
            "{control:?} pressed"
        );
        controls.set(control, false);
        assert_eq!(
            next_event().await,
            Some(RawEvent::Button(id, false)),
            "{control:?} released"
        );
        assert!(quiet().await, "{control:?}: nothing else happened");
    }
    for (lever, position) in [
        (Lever::Forward, 1),
        (Lever::Middle, DIRECTION_NEUTRAL),
        (Lever::Reverse, 0),
    ] {
        controls.lever(lever);
        assert_eq!(
            next_event().await,
            Some(RawEvent::Switch(SwitchId::Direction, position)),
            "{lever:?}"
        );
    }
    controls.lever(Lever::Middle);
    assert_eq!(
        next_event().await,
        Some(RawEvent::Switch(SwitchId::Direction, DIRECTION_NEUTRAL))
    );
    assert!(quiet().await);
}

/// Every button and the lever through the real `tca9555::run`, on both
/// revisions. One test: the raw-event channel and the log are global.
#[test]
fn the_expander_driver_sees_every_button_on_both_revisions() {
    let _turn = serial();
    capture_logs();
    let complaints_before = COMPLAINTS.map(logged);
    for id in ["longfred-v1a-rev1", "longfred-v1a-rev2"] {
        let board = require(id);
        while RAW_CHANNEL.try_receive().is_ok() {}
        let (hw, controls) = board_hw(board);
        let mut int = FakePin::new(&hw.expander_int);
        let driver = tca9555::run(
            FakeI2c::new(hw),
            LONGFRED_EXPANDERS,
            board.expander_map(),
            async || {
                let _ = int.wait_for_low().await;
            },
        );
        let before = logged("no shorts or bridges");
        block_on(select(driver, press_everything(controls)));
        assert_eq!(
            logged("no shorts or bridges") - before,
            2,
            "{id}: the self-test of both chips is clean at rest"
        );
    }
    for (needle, before) in COMPLAINTS.iter().zip(complaints_before) {
        assert_eq!(logged(needle), before, "driver complained: {needle}");
    }
}

#[test]
fn a_held_button_at_boot_is_reported_by_the_self_test() {
    let _turn = serial();
    capture_logs();
    let board = require("longfred-v1a-rev2");
    let (hw, controls) = board_hw(board);
    controls.set(Control::F(2), true);
    let before = logged("low at rest");
    let mut int = FakePin::new(&hw.expander_int);
    let driver = tca9555::run(
        FakeI2c::new(hw),
        LONGFRED_EXPANDERS,
        board.expander_map(),
        async || {
            let _ = int.wait_for_low().await;
        },
    );
    block_on(select(
        driver,
        embassy_time::Timer::after(Duration::from_millis(600)),
    ));
    assert_eq!(logged("low at rest") - before, 1, "F2 is P12 on U5");
    while RAW_CHANNEL.try_receive().is_ok() {}
}

#[test]
fn the_charger_contract_and_status_through_the_real_driver() {
    let board = require("longfred-v1a-rev1");
    for (usb, battery, vbus, charge) in [
        (false, 80, VbusStat::None, ChargeStat::NotCharging),
        (true, 80, VbusStat::UsbHost, ChargeStat::FastCharge),
        (true, 100, VbusStat::UsbHost, ChargeStat::Done),
    ] {
        let hw: &'static Hw = Box::leak(Box::new(board.hw(usb, battery)));
        let mut i2c = FakeI2c::new(hw);
        let applied = block_on(charger::apply(&mut i2c, 1200, 0.5, 500));
        assert_eq!(applied, Ok(()), "contract applies and reads back");
        let status = block_on(charger::status(&mut i2c));
        let Ok(status) = status else {
            assert_eq!(status.map(|_| ()), Ok(()));
            continue;
        };
        assert_eq!(status.usb_present(), usb);
        assert_eq!((status.vbus, status.charge), (vbus, charge));
        assert!(!status.watchdog_fault && !status.ntc_fault);
        // The contract took: ICHG 600 mA is code 10, watchdog off.
        let mut regs = [0u8; 6];
        assert_eq!(
            block_on(i2c.write_read(charger::ADDR, &[0x00], &mut regs)),
            Ok(())
        );
        assert_eq!(regs[2] & 0x3F, 10);
        assert_eq!(regs[5] & 0x30, 0);
    }
}

#[test]
fn an_address_nobody_owns_is_not_acknowledged() {
    let board = require("longfred-v1a-rev1");
    let hw: &'static Hw = Box::leak(Box::new(board.hw(false, 80)));
    let mut i2c = FakeI2c::new(hw);
    let r = block_on(i2c.write(0x55, &[0]));
    assert!(matches!(r, Err(ErrorKind::NoAcknowledge(_))));
}

/// A frame with something in every corner and an asymmetric middle.
fn test_frame() -> Framebuffer {
    let mut fb = Framebuffer::new(64);
    for x in 0..128u32 {
        for y in 0..64u32 {
            let on = (x * 7 + y * 13) % 11 == 0 || (x < 3 && y < 5) || (x == 127 && y == 63);
            fb.set_pixel(x, y, on);
        }
    }
    fb
}

#[test]
fn the_real_panel_driver_draws_the_frame_upright_or_rotated() {
    let board = require("longfred-v1a-rev1");
    for rotate_180 in [false, true] {
        let hw: &'static Hw = Box::leak(Box::new(board.hw(false, 80)));
        let mut panel = Ssd13xx::new(
            I2cPanel::new(FakeI2c::new(hw)),
            rotate_180,
            PanelProfile::InternalPump,
        );
        let mut fb = test_frame();
        assert_eq!(block_on(panel.init(&mut fb)), Ok(()));
        assert_eq!(block_on(panel.flush(&mut fb)), Ok(()));
        let glass = hw.glass();
        assert_eq!(glass.height, 64);
        for y in 0..64usize {
            for x in 0..128usize {
                let (gx, gy) = if rotate_180 {
                    (127 - x, 63 - y)
                } else {
                    (x, y)
                };
                let want = fb.pixel(u32::try_from(x).unwrap_or(0), u32::try_from(y).unwrap_or(0));
                assert_eq!(glass.lit(gx, gy), want, "rotate_180={rotate_180} ({x},{y})");
            }
        }
        assert_eq!(
            hw.oled_unsupported(),
            0,
            "every command of the driver is modelled"
        );
        // A partial update lands in the right place.
        fb.set_pixel(40, 20, !fb.pixel(40, 20));
        assert_eq!(block_on(panel.flush(&mut fb)), Ok(()));
        let (gx, gy) = if rotate_180 { (87, 43) } else { (40, 20) };
        assert_eq!(hw.glass().lit(gx, gy), fb.pixel(40, 20));
        // Off blanks the glass, on brings it back.
        assert_eq!(block_on(panel.set_display_on(false)), Ok(()));
        let dark = hw.glass();
        assert!((0..64).all(|y| (0..128).all(|x| !dark.lit(x, y))));
        assert_eq!(block_on(panel.set_display_on(true)), Ok(()));
        assert_eq!(hw.glass().lit(gx, gy), fb.pixel(40, 20));
    }
}

/// Every button of the MarkWTech panel, pressed through `Controls`, comes
/// out of the real `MarkwtechSurface` as the event the board documents, and
/// a board without expanders has nothing at their I²C addresses.
#[test]
fn every_markwtech_button_reaches_the_input_channel_as_documented() {
    use longfred_app::board::ControlSurface;
    use longfred_app::board::surfaces::markwtech::MarkwtechSurface;
    use longfred_app::input::{InputEvent, NavDir};

    let _turn = serial();
    let board = require("markwtech-v1-1");
    let (hw, controls) = board_hw(board);
    assert!(!board.has_charger_chip());
    assert!(!board.has_lever());
    // Only the OLED answers on the bus: no TCA9555, no SGM41511.
    for addr in [0x20, 0x21, 0x6B] {
        let mut byte = [0u8; 1];
        assert!(
            !hw.i2c(
                addr,
                &mut [embedded_hal_async::i2c::Operation::Read(&mut byte)]
            ),
            "{addr:#x} answered"
        );
    }
    assert!(hw.expander_int.is_high(), "no expander can pull INT low");

    let cases = [
        (Control::Key(0), InputEvent::Digit('0')),
        (Control::Key(1), InputEvent::Digit('1')),
        (Control::Key(2), InputEvent::Digit('2')),
        (Control::Key(3), InputEvent::Digit('3')),
        (Control::Key(4), InputEvent::Digit('4')),
        (Control::Key(5), InputEvent::Digit('5')),
        (Control::Key(6), InputEvent::Digit('6')),
        (Control::Key(7), InputEvent::Digit('7')),
        (Control::Key(8), InputEvent::Digit('8')),
        (Control::Key(9), InputEvent::Digit('9')),
        (Control::Star, InputEvent::Digit('*')),
        (Control::Hash, InputEvent::Digit('#')),
        (Control::Left, InputEvent::Nav(NavDir::Left)),
        (Control::Right, InputEvent::Nav(NavDir::Right)),
        (Control::EStop, InputEvent::EStop),
        (Control::Back, InputEvent::Back),
        (Control::Menu, InputEvent::Menu),
    ];
    while RAW_CHANNEL.try_receive().is_ok() {}
    let mut surface = MarkwtechSurface::new();
    let mut now = embassy_time::Instant::from_millis(0);
    for (control, want) in cases {
        let mut got = Vec::new();
        controls.set(control, true);
        controls.set(control, false);
        while let Ok(raw) = RAW_CHANNEL.try_receive() {
            now += Duration::from_millis(10);
            surface.on_raw(raw, now, &mut |e| got.push(e));
        }
        assert_eq!(got, [want], "{control:?}");
    }
    // The encoder turns and its push is the encoder-button pin.
    controls.turn(1);
    controls.turn(-1);
    let mut got = Vec::new();
    while let Ok(raw) = RAW_CHANNEL.try_receive() {
        surface.on_raw(raw, now, &mut |e| got.push(e));
    }
    assert_eq!(
        got,
        [
            InputEvent::EncoderClockwise,
            InputEvent::EncoderCounterClockwise
        ]
    );
    controls.set(Control::EncoderButton, true);
    assert!(!hw.encoder_button.is_high());
    controls.set(Control::EncoderButton, false);
}
