//! The whole emulator on a network: a WiThrottle server on this computer, and
//! the settings page of programming mode.
//!
//! These tests put packets on a network, so each runs in a network namespace
//! of its own (`unshare -Urn`, with a loopback and dummy links): the emulator
//! reaches only what the test itself runs there, never a program of the
//! user's machine. Without namespaces, or without `passt` (in `PATH`, or
//! named by `LONGFRED_PASST`), a test says so and passes.

#![allow(
    clippy::expect_used,
    reason = "an integration test: a step that fails must fail the test"
)]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const NAMESPACE_SETUP: &str = "ip link set lo up && \
    ip link add d0 type dummy && ip addr add 192.168.77.2/24 dev d0 && ip link set d0 up && \
    ip route add default via 192.168.77.1 dev d0 onlink";

fn passt() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LONGFRED_PASST") {
        return Some(PathBuf::from(path));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("passt"))
        .find(|p| p.is_file())
}

/// A test that cannot run says so; with `LONGFRED_REQUIRE_NET_TESTS` set (as
/// CI does) that is a failure, so a runner without `passt` or namespaces
/// cannot quietly test nothing.
fn skip(test: &str, why: &str) {
    assert!(
        std::env::var_os("LONGFRED_REQUIRE_NET_TESTS").is_none(),
        "{test}: {why}"
    );
    eprintln!("skipped {test}: {why}");
}

/// `true` inside the namespace, where the test goes on. Outside, runs the
/// test again in a namespace and checks it, or says why not, and returns
/// `false`.
fn namespaced(test: &str) -> bool {
    if std::env::var_os("LONGFRED_TEST_NS").is_some() {
        return true;
    }
    if passt().is_none() {
        let why = "passt not found (put it in PATH or set LONGFRED_PASST)";
        skip(test, why);
        return false;
    }
    let usable = Command::new("unshare")
        .args(["-Urn", "ip", "link"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !usable {
        skip(
            test,
            "no network namespaces (unshare -Urn and ip are needed)",
        );
        return false;
    }
    let exe = std::env::current_exe().expect("the test executable");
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

/// The emulator with its log lines on a channel.
struct Emulator {
    child: Child,
    log: Receiver<String>,
}

impl Emulator {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_longfred-emu"))
            .arg("--headless")
            .arg("--no-watchdog")
            .args(args)
            // Never a window on a desktop that is in use.
            .env_remove("DISPLAY")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the emulator starts");
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, log) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, log }
    }

    /// Every log line up to and including the first one that contains
    /// `needle`; `None` when it does not come in time.
    fn lines_until(&self, needle: &str, within: Duration) -> Option<Vec<String>> {
        let end = Instant::now() + within;
        let mut lines = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let line = self.log.recv_timeout(left).ok()?;
            let found = line.contains(needle);
            lines.push(line);
            if found {
                return Some(lines);
            }
        }
        None
    }

    /// Wait for the emulator to end (a script's `quit`).
    fn finished(&mut self, within: Duration) -> bool {
        let end = Instant::now() + within;
        while Instant::now() < end {
            if self.child.try_wait().ok().flatten().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// The first log line that contains `needle`.
    fn wait_for(&self, needle: &str, within: Duration) -> Option<String> {
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.log.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return Some(line),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("longfred-emu-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).expect("a file in the scratch directory");
}

/// The first start as a user has it: F0 chooses English, the scan list
/// opens by itself, the joystick push takes `test`, the passphrase
/// `12345678` is typed with the encoder (`1` is 28 steps from the first
/// character, each next digit one more) and the push joins.
const JOIN_STEPS: &str = "\
wait 3000
tap f0
wait 3000
tap push
wait 500
enc +28
tap right
enc +1
tap right
enc +1
tap right
enc +1
tap right
enc +1
tap right
enc +1
tap right
enc +1
tap right
enc +1
wait 300
tap push
";

/// The first start, then `tail`.
fn join_then(tail: &str) -> String {
    format!("{JOIN_STEPS}{tail}")
}

/// Menu, "Change DCC addr", the F3 digit and a push take locomotive 3 (the
/// server of the test is selected by `--server`); the script then waits for
/// the last-locomotive memory to be stored.
const PICK_LOCO: &str = "\
wait 9000
tap menu
wait 300
tap push
wait 300
tap f3
wait 300
tap push
wait 4500
quit
";

#[test]
fn the_handset_sends_its_handshake_to_a_server_on_this_computer() {
    if !namespaced("the_handset_sends_its_handshake_to_a_server_on_this_computer") {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let dir = scratch("withrottle");
    write(&dir.join("join.script"), &join_then("wait 12000\nquit\n"));
    // The page of the BigFred probe, on the same address, answers nothing
    // here: the namespace has only this server.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let port = listener.local_addr().expect("an address").port();

    let emulator = Emulator::start(&[
        "--script",
        dir.join("join.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt.to_str().expect("utf-8 path"),
        "--server",
        &format!("127.0.0.1:{port}"),
    ]);

    let deadline = Instant::now() + Duration::from_secs(40);
    let mut received = Vec::new();
    while Instant::now() < deadline {
        if let Ok((mut peer, _)) = listener.accept() {
            peer.set_nonblocking(false).expect("blocking");
            peer.set_read_timeout(Some(Duration::from_secs(3)))
                .expect("a timeout");
            let mut chunk = [0u8; 256];
            while let Ok(n) = peer.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&chunk[..n]);
                if received.windows(2).any(|w| w == b"\nN") {
                    break;
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(emulator);
    let _ = std::fs::remove_dir_all(&dir);

    let text = String::from_utf8_lossy(&received).into_owned();
    // WiThrottle: the device id (`HU`), then the name (`N`).
    assert!(text.contains("HU"), "no device id in {text:?}");
    assert!(text.contains("\nN"), "no device name in {text:?}");
}

/// One request, one answer: status and body.
fn http(port: u16, request: &str) -> (u16, String) {
    http_once(port, request)
}

fn http_once(port: u16, request: &str) -> (u16, String) {
    let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
        return (0, String::new());
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("a timeout");
    if stream.write_all(request.as_bytes()).is_err() {
        return (0, String::new());
    }
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let text = String::from_utf8_lossy(&answer).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    (status, body)
}

/// A request with a body.
fn with_body(method: &str, path: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
}

/// The chord that enters programming mode, then a restart into it.
const ENTER: &str = "\
wait 3000
tap f0
wait 2500
press shift1
press back
wait 9000
release back
release shift1
wait 3500
quit
";

#[test]
fn programming_mode_serves_the_settings_page_on_a_loopback_port() {
    if !namespaced("programming_mode_serves_the_settings_page_on_a_loopback_port") {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("programming");
    write(&dir.join("enter.script"), ENTER);
    let state = dir.join("state.bin");
    let state = state.to_str().expect("utf-8 path");

    // Enter programming mode and leave the flag set.
    let entered = Emulator::start(&[
        "--script",
        dir.join("enter.script").to_str().expect("utf-8 path"),
        "--state",
        state,
        "--no-net",
    ]);
    assert!(
        entered
            .wait_for("settings page is not available", Duration::from_secs(40))
            .is_some(),
        "--no-net must say that the page is not available"
    );
    let mut entered = entered;
    assert!(
        entered.child.wait().is_ok_and(|s| s.success()),
        "the script ends the emulator"
    );

    // 8080 is taken (as it is on the user's machine): a request for it is an
    // error, and without a request the next port is used.
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 8080)).expect("8080 in the namespace");
    let mut refused = Emulator::start(&["--state", state, "--passt", passt, "--prog-port", "8080"]);
    assert!(
        refused
            .wait_for("port 8080 (--prog-port) is in use", Duration::from_secs(20))
            .is_some()
    );
    assert_eq!(refused.child.wait().ok().and_then(|s| s.code()), Some(2));

    // A `passt` that fails for another reason than the port is said so at
    // once, not after trying every port.
    let broken = Emulator::start(&["--state", state, "--passt", "/bin/false"]);
    assert!(
        broken
            .wait_for("passt failed:", Duration::from_secs(5))
            .is_some(),
        "the real reason, quickly"
    );
    drop(broken);

    let emulator = Emulator::start(&["--state", state, "--passt", passt]);
    let line = emulator
        .wait_for(
            "programming mode: http://127.0.0.1:",
            Duration::from_secs(20),
        )
        .expect("the address in the log");
    assert!(
        line.ends_with("programming mode: http://127.0.0.1:8081/"),
        "{line}"
    );
    drop(taken);
    let port = 8081;

    let (status, _) = http(port, &get("/"));
    assert_eq!(status, 200, "GET /");
    // A browser's idle connection must not keep the page from others.
    let idle = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("an idle connection");
    let (status, _) = http(port, &get("/"));
    assert_eq!(status, 200, "GET / beside an idle connection");
    drop(idle);
    let (status, body) = http(port, &get("/api/v1/settings"));
    assert_eq!(status, 200, "GET settings");
    assert!(body.starts_with('{'), "{body}");
    let (status, body) = http(
        port,
        &with_body(
            "PUT",
            "/api/v1/settings",
            r#"{"wifi":{"hostname":"emutest"}}"#,
        ),
    );
    assert_eq!(status, 200, "PUT settings: {body}");
    let (status, body) = http(port, &with_body("POST", "/api/v1/firmware", "abcd"));
    assert_eq!(status, 400, "firmware upload is refused: {body}");
    assert!(body.contains("not supported"), "{body}");

    // Leaving restarts into the normal mode, with what was saved.
    let (status, _) = http(port, &with_body("POST", "/api/v1/programming-mode/off", ""));
    assert_eq!(status, 200, "leave");
    assert!(
        emulator
            .wait_for("wifi hostname: emutest", Duration::from_secs(20))
            .is_some(),
        "the saved hostname after the restart"
    );
    assert!(
        emulator
            .wait_for("domain: persist ready", Duration::from_secs(20))
            .is_some(),
        "the normal mode runs after the restart"
    );
    drop(emulator);
    let _ = std::fs::remove_dir_all(&dir);
}

/// First start of the `MarkWTech` board, all from its keypad and buttons:
/// `0` picks the language, `#` the network, the encoder types the
/// passphrase, then (once a server is joined) Menu opens the menu, `*`
/// closes it, and `*` + Stop for 8 s enters programming mode.
fn markwtech_script(dir: &Path) -> String {
    let mut script = String::from("wait 3000\ntap 0\nwait 3000\ntap hash\nwait 500\nenc +28\n");
    for _ in 0..7 {
        script.push_str("tap right\nenc +1\n");
    }
    script.push_str("wait 300\ntap hash\nwait 12000\n");
    let _ = writeln!(script, "shot {}", dir.join("before.png").display());
    script.push_str("tap menu\nwait 1000\n");
    let _ = writeln!(script, "shot {}", dir.join("menu.png").display());
    script.push_str("tap star\nwait 1000\n");
    let _ = writeln!(script, "shot {}", dir.join("after.png").display());
    script.push_str(
        "press star\npress stop\nwait 9000\nrelease stop\nrelease star\nwait 3500\nquit\n",
    );
    script
}

#[test]
fn the_markwtech_board_joins_wifi_opens_its_menu_and_enters_programming_mode() {
    let test = "the_markwtech_board_joins_wifi_opens_its_menu_and_enters_programming_mode";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let dir = scratch("markwtech");
    write(&dir.join("run.script"), &markwtech_script(&dir));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let port = listener.local_addr().expect("an address").port();

    let emulator = Emulator::start(&[
        "--board",
        "markwtech-v1-1",
        "--script",
        dir.join("run.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt.to_str().expect("utf-8 path"),
        "--server",
        &format!("127.0.0.1:{port}"),
    ]);

    // The keypad and the encoder got it through the wizard to a server.
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut peer = None;
    while Instant::now() < deadline && peer.is_none() {
        peer = listener.accept().ok().map(|(p, _)| p);
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut peer = peer.expect("the handset reached the server");
    peer.set_nonblocking(false).expect("blocking");
    peer.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("a timeout");
    let mut hello = [0u8; 256];
    let n = peer.read(&mut hello).expect("a handshake");
    assert!(String::from_utf8_lossy(&hello[..n]).contains("HU"));

    let line = emulator
        .wait_for(
            "programming mode: http://127.0.0.1:",
            Duration::from_mins(1),
        )
        .expect("the chord entered programming mode");
    assert!(line.ends_with('/'), "{line}");
    drop(emulator);

    let png = |name: &str| std::fs::read(dir.join(name)).expect("a screenshot");
    // Compared as booleans: a failed assert_eq! would print two PNGs.
    assert!(png("before.png") != png("menu.png"), "Menu opened nothing");
    assert!(
        png("menu.png") != png("after.png"),
        "`*` did not close the menu"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A WiThrottle server on this computer that accepts every connection and
/// reports each line it reads. It never answers: the handset is connected
/// as soon as the socket is.
struct WitServer {
    port: u16,
    lines: Receiver<String>,
}

impl WitServer {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback listener");
        let port = listener.local_addr().expect("an address").port();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self { port, lines }
    }

    /// The first line that starts with `prefix`, and every line before it.
    fn wait_for(&self, prefix: &str, within: Duration) -> Option<Vec<String>> {
        let end = Instant::now() + within;
        let mut seen = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let line = self.lines.recv_timeout(left).ok()?;
            let found = line.starts_with(prefix);
            seen.push(line);
            if found {
                return Some(seen);
            }
        }
        None
    }

    /// Whatever else has arrived by now.
    fn rest(&self) -> Vec<String> {
        self.lines.try_iter().collect()
    }
}

/// The first run of a handset: joins `test`, takes the server of the test
/// from `--server`, the user picks locomotive 3 and it is stored.
fn first_run(dir: &Path, passt: &str, server: &WitServer) {
    write(&dir.join("first.script"), &join_then(PICK_LOCO));
    let mut emulator = Emulator::start(&[
        "--script",
        dir.join("first.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt,
        "--server",
        &format!("127.0.0.1:{}", server.port),
    ]);
    assert!(
        server
            .wait_for("M0+S3<;>", Duration::from_mins(1))
            .is_some(),
        "the first run does not acquire locomotive 3"
    );
    assert!(
        emulator.finished(Duration::from_secs(30)),
        "the script of the first run does not end"
    );
}

#[test]
fn the_second_run_reaches_the_server_and_the_last_loco_without_a_key() {
    let test = "the_second_run_reaches_the_server_and_the_last_loco_without_a_key";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("last-loco");
    let server = WitServer::start();
    first_run(&dir, passt, &server);
    let _ = server.rest();

    // No button is pressed and `--server` is not given: the handset itself
    // joins the saved network, selects the saved server and takes the loco.
    write(&dir.join("idle.script"), "wait 9000\nquit\n");
    let mut emulator = Emulator::start(&[
        "--script",
        dir.join("idle.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt,
    ]);
    let before_wifi = emulator
        .lines_until("wifi connecting to SSID=test", Duration::from_secs(20))
        .expect("the saved network is joined");
    assert!(
        !before_wifi.iter().any(|l| l.contains("splash done")),
        "Wi-Fi starts only after the splash: {before_wifi:?}"
    );
    let splash = emulator
        .wait_for("domain: splash done after", Duration::from_secs(20))
        .expect("the splash ends");
    eprintln!("{splash}");

    let seen = server
        .wait_for("M0+S3<;>", Duration::from_secs(20))
        .expect("the saved locomotive is acquired");
    assert!(
        seen.iter().any(|l| l.starts_with("HU")),
        "the handshake comes first: {seen:?}"
    );
    assert!(emulator.finished(Duration::from_secs(30)));
    let mut all = seen;
    all.extend(server.rest());
    assert!(
        !all.iter()
            .any(|l| l.contains("<;>V") || l.starts_with("M0S")),
        "no speed command and no steal on a restore: {all:?}"
    );
    assert!(
        !all.iter().any(|l| l.starts_with("M0-")),
        "nothing is released: {all:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Script that presses each of the 27 key and shift combinations of the
/// shift-functions plan on the real buttons, in the order of the function
/// numbers (plain F0..F8, with Shift1, with Shift2). A shift goes down just
/// before its key and comes up just after it, or before it, in turn.
fn function_keys_script() -> String {
    let mut script = String::from("wait 12000\n");
    for n in 0..27 {
        let key = n % 9;
        let shift = match n / 9 {
            0 => None,
            1 => Some("shift1"),
            _ => Some("shift2"),
        };
        match shift {
            None => {
                let _ = writeln!(script, "tap f{key}");
            }
            Some(shift) => {
                let _ = writeln!(script, "press {shift}");
                let _ = writeln!(script, "press f{key}");
                script.push_str("wait 150\n");
                if key % 2 == 0 {
                    let _ = writeln!(script, "release f{key}");
                    let _ = writeln!(script, "release {shift}");
                } else {
                    let _ = writeln!(script, "release {shift}");
                    let _ = writeln!(script, "release f{key}");
                }
            }
        }
        script.push_str("wait 300\n");
    }
    script.push_str("wait 1500\nquit\n");
    script
}

#[test]
fn shift1_and_shift2_with_f0_to_f8_toggle_functions_0_to_26_on_the_server() {
    let test = "shift1_and_shift2_with_f0_to_f8_toggle_functions_0_to_26_on_the_server";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("shift-functions");
    let server = WitServer::start();
    first_run(&dir, passt, &server);
    let _ = server.rest();

    // The second run takes locomotive 3 by itself; then the buttons are
    // pressed.
    write(&dir.join("keys.script"), &function_keys_script());
    let mut emulator = Emulator::start(&[
        "--script",
        dir.join("keys.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt,
    ]);
    let mut seen = server
        .wait_for("M0+S3<;>", Duration::from_secs(40))
        .expect("the saved locomotive is acquired");
    assert!(
        emulator.finished(Duration::from_mins(1)),
        "the script does not end"
    );
    seen.extend(server.rest());

    // One "function on" per combination, in order, and no other function
    // command (not an "off", not a forced one, not another function).
    let acquired = seen
        .iter()
        .position(|l| l.starts_with("M0+S3<;>"))
        .expect("the acquire is in the lines");
    let commands: Vec<&str> = seen[acquired..]
        .iter()
        .map(String::as_str)
        .filter(|l| l.contains("<;>F") || l.contains("<;>f"))
        .collect();
    let expected: Vec<String> = (0..27).map(|n| format!("M0A*<;>f1{n}")).collect();
    assert_eq!(commands, expected, "all lines: {seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_lever_in_the_centre_stops_the_loco_and_keeps_its_speed() {
    let test = "the_lever_in_the_centre_stops_the_loco_and_keeps_its_speed";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("lever");
    let server = WitServer::start();
    first_run(&dir, passt, &server);
    let _ = server.rest();

    // Forward at 20, centre, two more steps there, then reverse.
    write(
        &dir.join("lever.script"),
        "wait 9000\nlever fwd\nwait 400\nenc +5\nwait 800\nlever mid\nwait 500\n\
         enc +2\nwait 800\nlever rev\nwait 1000\nquit\n",
    );
    let mut emulator = Emulator::start(&[
        "--script",
        dir.join("lever.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt,
    ]);
    let _ = server
        .wait_for("M0+S3<;>", Duration::from_secs(40))
        .expect("the saved locomotive is acquired");
    assert!(
        emulator.finished(Duration::from_mins(1)),
        "the script does not end"
    );
    let drive: Vec<String> = server
        .rest()
        .into_iter()
        .filter(|l| l.contains("<;>V") || l.contains("<;>R"))
        .collect();
    let end: Vec<&str> = drive
        .iter()
        .rev()
        .take(4)
        .rev()
        .map(String::as_str)
        .collect();
    assert_eq!(
        end,
        ["M0A*<;>V20", "M0A*<;>V0", "M0A*<;>R0", "M0A*<;>V28"],
        "all: {drive:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_on_the_splash_while_connecting_enters_programming_mode() {
    let test = "stop_on_the_splash_while_connecting_enters_programming_mode";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("splash-stop");
    let server = WitServer::start();
    first_run(&dir, passt, &server);

    write(
        &dir.join("stop.script"),
        "wait 700\ntap stop\nwait 12000\nquit\n",
    );
    let emulator = Emulator::start(&[
        "--script",
        dir.join("stop.script").to_str().expect("utf-8 path"),
        "--state",
        dir.join("state.bin").to_str().expect("utf-8 path"),
        "--passt",
        passt,
    ]);
    let seen = emulator
        .lines_until("splash STOP", Duration::from_secs(20))
        .expect("STOP is taken on the splash");
    assert!(
        seen.iter()
            .any(|l| l.contains("wifi connecting to SSID=test")),
        "Wi-Fi is being joined behind the splash: {seen:?}"
    );
    assert!(
        !seen.iter().any(|l| l.contains("splash done")),
        "the splash was still on: {seen:?}"
    );
    assert!(
        !seen.iter().any(|l| l.contains("wifi connected")),
        "STOP came while the join was still running: {seen:?}"
    );
    assert!(
        emulator
            .wait_for(
                "programming mode: http://127.0.0.1:",
                Duration::from_secs(20)
            )
            .is_some(),
        "the handset restarts into programming mode"
    );
    drop(emulator);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the handset API of a `BigFred` on this computer receives.
struct ApiCall {
    path: String,
    bearer: Option<String>,
    body: String,
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A `BigFred` that does not know the handset until it sends a pairing code.
/// The command station refuses with its "Pair with `BigFred`" roster and
/// confirms the pairing on the open connection.
struct PairingServer {
    port: u16,
    calls: Receiver<ApiCall>,
    lines: Receiver<String>,
}

impl PairingServer {
    fn start() -> Self {
        let paired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let station = std::sync::Arc::new(std::sync::Mutex::new(None::<TcpStream>));
        let order = std::sync::atomic::Ordering::SeqCst;

        let drive = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback listener");
        let port = drive.local_addr().expect("an address").port();
        let (line_tx, lines) = channel();
        let (paired_drive, station_drive) = (paired.clone(), station.clone());
        std::thread::spawn(move || {
            for mut stream in drive.incoming().map_while(Result::ok) {
                let roster = if paired_drive.load(order) {
                    "RL1]\\[EU07}|{3}|{S\r\n"
                } else {
                    "RL1]\\[Pair with BigFred}|{3}|{S\r\n"
                };
                let _ = stream.write_all(format!("VN2.0\r\n{roster}*10\r\n").as_bytes());
                *station_drive.lock().expect("not poisoned") = stream.try_clone().ok();
                let tx = line_tx.clone();
                std::thread::spawn(move || {
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let api = TcpListener::bind((Ipv4Addr::LOCALHOST, 8080)).expect("8080 in the namespace");
        let (call_tx, calls) = channel();
        std::thread::spawn(move || {
            for stream in api.incoming().map_while(Result::ok) {
                let Some((mut stream, call)) = read_call(stream) else {
                    continue;
                };
                let answer = if call.path.ends_with("/pair-with-code") {
                    let status = if paired.swap(true, order) {
                        "200 OK"
                    } else {
                        "201 Created"
                    };
                    let body = format!("{{\"token\":\"{TOKEN}\"}}\n");
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                } else if call.path.ends_with("/report") {
                    "HTTP/1.1 204 No Content\r\n\r\n".into()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into()
                };
                let created = answer.starts_with("HTTP/1.1 201");
                let _ = stream.write_all(answer.as_bytes());
                if created && let Some(s) = station.lock().expect("not poisoned").as_mut() {
                    let _ = s.write_all(b"HmPaired as 7\r\nRL1]\\[EU07}|{3}|{S\r\n");
                }
                if call_tx.send(call).is_err() {
                    break;
                }
            }
        });
        Self { port, calls, lines }
    }

    /// The first call to an endpoint of the handset API.
    fn call(&self, endpoint: &str, within: Duration) -> Option<ApiCall> {
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let call = self.calls.recv_timeout(left).ok()?;
            if call.path == format!("/handsets-api/v1/remotes/{endpoint}") {
                return Some(call);
            }
        }
        None
    }
}

fn read_call(stream: TcpStream) -> Option<(TcpStream, ApiCall)> {
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.to_owned();
    let (mut bearer, mut length) = (None, 0);
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        match name {
            "Authorization" => bearer = value.strip_prefix("Bearer ").map(str::to_owned),
            "Content-Length" => length = value.parse().ok()?,
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let body = String::from_utf8(body).ok()?;
    Some((reader.into_inner(), ApiCall { path, bearer, body }))
}

#[test]
fn the_handset_pairs_with_a_code_and_reports_its_status() {
    let test = "the_handset_pairs_with_a_code_and_reports_its_status";
    if !namespaced(test) {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let passt = passt.to_str().expect("utf-8 path");
    let dir = scratch("pairing");
    let state = dir.join("state.bin");
    let server = PairingServer::start();

    // The code screen opens by itself; the code is entered with the F keys.
    write(
        &dir.join("pair.script"),
        &join_then(
            "wait 12000\ntap f1\nwait 200\ntap f2\nwait 200\ntap f0\nwait 200\ntap f8\nwait 200\n\
             tap f4\nwait 200\ntap f5\nwait 200\ntap push\nwait 6000\nquit\n",
        ),
    );
    let mut emulator = Emulator::start(&[
        "--script",
        dir.join("pair.script").to_str().expect("utf-8 path"),
        "--state",
        state.to_str().expect("utf-8 path"),
        "--passt",
        passt,
        "--server",
        &format!("127.0.0.1:{}/bigfred", server.port),
    ]);
    let pairing = server
        .call("pair-with-code", Duration::from_mins(1))
        .expect("the handset sends the code");
    let report = server
        .call("report", Duration::from_secs(10))
        .expect("the first report follows the pairing");
    assert!(emulator.finished(Duration::from_secs(30)));
    drop(emulator);

    let hello = server
        .lines
        .try_iter()
        .find_map(|l| l.strip_prefix("HU").map(str::to_owned))
        .expect("the handset introduces itself");
    assert_eq!(hello.len(), 36, "{hello}");
    let who = format!("\"uuid\":\"{hello}\",\"port\":{}", server.port);
    assert!(pairing.body.contains(&who), "{}", pairing.body);
    assert!(
        pairing.body.contains("\"pairingCode\":\"120845\""),
        "{}",
        pairing.body
    );
    assert_eq!(pairing.bearer, None);
    assert_eq!(report.bearer.as_deref(), Some(TOKEN));
    for part in [
        who.as_str(),
        "\"hostname\":\"longred_",
        "\"ssid\":\"test\"",
        "\"percent\":",
    ] {
        assert!(report.body.contains(part), "no {part} in {}", report.body);
    }
    // The passphrase of the network.
    assert!(!report.body.contains("12345678"), "{}", report.body);

    // The next start pairs with the saved code and keeps the UUID.
    write(&dir.join("idle.script"), "wait 12000\nquit\n");
    let _again = Emulator::start(&[
        "--script",
        dir.join("idle.script").to_str().expect("utf-8 path"),
        "--state",
        state.to_str().expect("utf-8 path"),
        "--passt",
        passt,
    ]);
    let pairing = server
        .call("pair-with-code", Duration::from_secs(30))
        .expect("the saved code is sent");
    assert!(pairing.body.contains(&who), "{}", pairing.body);
    assert!(
        server.call("report", Duration::from_secs(10)).is_some(),
        "reports go on after a restart"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
