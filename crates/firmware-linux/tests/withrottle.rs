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
const JOIN: &str = "\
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
wait 12000
quit
";

#[test]
fn the_handset_sends_its_handshake_to_a_server_on_this_computer() {
    if !namespaced("the_handset_sends_its_handshake_to_a_server_on_this_computer") {
        return;
    }
    let passt = passt().expect("passt, checked outside");
    let dir = scratch("withrottle");
    write(&dir.join("join.script"), JOIN);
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
