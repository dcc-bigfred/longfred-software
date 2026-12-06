//! Input script: one command per line, `#` starts a comment.
//!
//! ```text
//! tap <button> [ms]     press, hold (default 120 ms), release
//! release <button>
//! latch <button>        flip the right-click latch, as the mouse does
//! release <button>
//! enc <±n>              turn the encoder n detents
//! lever <fwd|mid|rev>
//! usb <on|off>
//! wait <ms>
//! shot <file.png>       the OLED only
//! panel <file.png>      the whole handset
//! quit
//! ```
//!
//! The whole script is parsed before anything runs, so a typo is an error
//! with its line number instead of a surprise halfway through.

use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use crate::board::Board;
use crate::controls::{Control, Controls, Lever};

/// Default time a `tap` holds the button: longer than the debounce times of
/// the drivers (10 ms EStop, 50 ms encoder push, two expander reads).
const TAP_MS: u64 = 120;
/// Pause after a `tap`, so the next command is seen as a separate event.
/// On rev1 the joystick contacts sit behind the common and raise no INT, so
/// the expander driver notices a release only at its 50 ms idle poll plus a
/// 10 ms confirming read. 60 ms was marginal (200 taps of `down` gave 188
/// presses); 100 ms gives all 200.
const SETTLE_MS: u64 = 100;
const DETENT_MS: u64 = 15;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Tap(Control, u64),
    Press(Control),
    Release(Control),
    /// Flip the right-click latch of a button, as the mouse does.
    Latch(Control),
    Enc(i8),
    Lever(Lever),
    Usb(bool),
    Wait(u64),
    Shot(PathBuf),
    Panel(PathBuf),
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "script line {}: {}", self.line, self.message)
    }
}

fn button(name: &str) -> Result<Control, String> {
    Control::parse(name).ok_or_else(|| format!("unknown button `{name}`"))
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, String> {
    text.parse()
        .map_err(|_| format!("{what} `{text}` is not a number"))
}

fn parse_line(line: &str) -> Result<Option<Command>, String> {
    let line = line.split('#').next().unwrap_or("").trim();
    let mut words = line.split_whitespace();
    let Some(name) = words.next() else {
        return Ok(None);
    };
    let args: Vec<&str> = words.collect();
    let command = match (name, args.as_slice()) {
        ("tap", [b]) => Command::Tap(button(b)?, TAP_MS),
        ("tap", [b, ms]) => Command::Tap(button(b)?, number(ms, "time")?),
        ("press", [b]) => Command::Press(button(b)?),
        ("release", [b]) => Command::Release(button(b)?),
        ("latch", [b]) => Command::Latch(button(b)?),
        ("enc", [n]) => Command::Enc(number(n.trim_start_matches('+'), "count")?),
        ("lever", [p]) => Command::Lever(
            Lever::parse(p).ok_or_else(|| format!("lever position `{p}`: use fwd, mid or rev"))?,
        ),
        ("usb", ["on"]) => Command::Usb(true),
        ("usb", ["off"]) => Command::Usb(false),
        ("wait", [ms]) => Command::Wait(number(ms, "time")?),
        ("shot", [file]) => Command::Shot(PathBuf::from(file)),
        ("panel", [file]) => Command::Panel(PathBuf::from(file)),
        ("quit", []) => Command::Quit,
        (
            "tap" | "press" | "release" | "latch" | "enc" | "lever" | "usb" | "wait" | "shot"
            | "panel" | "quit",
            _,
        ) => {
            return Err(format!("wrong arguments for `{name}`"));
        }
        _ => return Err(format!("unknown command `{name}`")),
    };
    Ok(Some(command))
}

/// Refuse a command for a control or a lever the board does not have.
fn fitted(command: &Command, board: &Board) -> Result<(), String> {
    match command {
        Command::Tap(c, _) | Command::Press(c) | Command::Release(c) | Command::Latch(c)
            if !board.has(*c) =>
        {
            Err(format!("{} has no such button", board.descriptor.name))
        }
        Command::Lever(_) if !board.has_lever() => {
            Err(format!("{} has no direction lever", board.descriptor.name))
        }
        _ => Ok(()),
    }
}

/// A parsed script, each command with its line number.
#[cfg_attr(test, derive(Default))]
pub struct Script(Vec<(usize, Command)>);

impl Script {
    /// Parse `text`; its first line is line `first_line` of the script file.
    /// A command for something `board` does not have is an error.
    pub fn parse(text: &str, first_line: usize, board: &Board) -> Result<Self, ParseError> {
        let mut commands = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let number = first_line + i;
            match parse_line(line).and_then(|c| match c {
                Some(c) => fitted(&c, board).map(|()| Some(c)),
                None => Ok(None),
            }) {
                Ok(Some(c)) => commands.push((number, c)),
                Ok(None) => {}
                Err(message) => {
                    return Err(ParseError {
                        line: number,
                        message,
                    });
                }
            }
        }
        Ok(Self(commands))
    }
}

/// What a restart after `reset` continues with: the lines after the one that
/// was running, and the number of the first of them.
static REMAINDER: Mutex<Option<(usize, String)>> = Mutex::new(None);

/// Environment variable carrying the remainder across the restart.
pub const RESUME_ENV: &str = "LONGFRED_EMU_SCRIPT_RESUME";

/// Value for [`RESUME_ENV`] of the restarted process; `None` when no script
/// is running.
pub fn resume_value() -> Option<String> {
    let rest = REMAINDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rest.as_ref().map(|(line, text)| format!("{line}\n{text}"))
}

/// The remainder left by the process before a restart: `(first line, text)`.
pub fn resumed() -> Option<(usize, String)> {
    let value = std::env::var(RESUME_ENV).ok()?;
    let (line, text) = value.split_once('\n')?;
    Some((line.parse().ok()?, text.to_owned()))
}

/// Everything `run` needs from the outside world.
pub struct Env<'a> {
    pub controls: &'a Controls,
    /// Write the glass to a PNG.
    pub shot: &'a dyn Fn(&std::path::Path) -> Result<(), String>,
    pub panel: &'a dyn Fn(&std::path::Path) -> Result<(), String>,
}

/// Run `source` (the text, for the remainder after a restart) to its end or
/// to `quit`. Returns `Ok(true)` on `quit`; a command that fails (a `shot`
/// that cannot be written) stops the script with the line number, so a
/// batch run does not report success for a missing screenshot.
pub fn run(
    source: &str,
    first_line: usize,
    script: &Script,
    env: &Env<'_>,
) -> Result<bool, String> {
    let lines: Vec<&str> = source.lines().collect();
    for (number, command) in &script.0 {
        // A restart in the middle of this command continues after it.
        let rest = lines
            .iter()
            .skip(number + 1 - first_line)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        *REMAINDER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((number + 1, rest));
        if execute(command, env).map_err(|e| format!("script line {number}: {e}"))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// `Ok(true)` for `quit`.
fn execute(command: &Command, env: &Env<'_>) -> Result<bool, String> {
    let controls = env.controls;
    match command {
        Command::Tap(b, ms) => {
            controls.set(*b, true);
            sleep(*ms);
            controls.set(*b, false);
            sleep(SETTLE_MS);
        }
        Command::Press(b) => controls.set(*b, true),
        Command::Release(b) => controls.set(*b, false),
        Command::Latch(b) => controls.toggle_latch(*b),
        Command::Enc(n) => {
            for _ in 0..n.unsigned_abs() {
                controls.turn(*n);
                sleep(DETENT_MS);
            }
        }
        Command::Lever(p) => controls.lever(*p),
        Command::Usb(on) => controls.usb(*on),
        Command::Wait(ms) => sleep(*ms),
        Command::Shot(path) | Command::Panel(path) => {
            let write = if matches!(command, Command::Shot(_)) {
                env.shot
            } else {
                env.panel
            };
            write(path).map_err(|e| format!("{}: {e}", path.display()))?;
            log::info!("script: wrote {}", path.display());
        }
        Command::Quit => return Ok(true),
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Vec<Command>, ParseError> {
        Script::parse(text, 1, crate::tests::require("longfred-v1a-rev1"))
            .map(|s| s.0.into_iter().map(|(_, c)| c).collect())
    }

    #[test]
    fn every_command() {
        let script = "\
# language selection
tap push
tap f3 250   # long
press shift1
release shift1
latch f2
enc +3
enc -2
lever fwd
usb on
wait 500
shot /tmp/a.png
panel /tmp/b.png
quit
";
        assert_eq!(
            parse(script),
            Ok(vec![
                Command::Tap(Control::Push, TAP_MS),
                Command::Tap(Control::F(3), 250),
                Command::Press(Control::Shift1),
                Command::Release(Control::Shift1),
                Command::Latch(Control::F(2)),
                Command::Enc(3),
                Command::Enc(-2),
                Command::Lever(Lever::Forward),
                Command::Usb(true),
                Command::Wait(500),
                Command::Shot(PathBuf::from("/tmp/a.png")),
                Command::Panel(PathBuf::from("/tmp/b.png")),
                Command::Quit,
            ])
        );
    }

    #[test]
    fn blank_lines_and_comments_are_skipped() {
        assert_eq!(parse("\n   \n# only a comment\n"), Ok(vec![]));
    }

    #[test]
    fn errors_name_the_line() {
        let e = parse("wait 10\n\ntap fire\n").err();
        assert_eq!(
            e,
            Some(ParseError {
                line: 3,
                message: "unknown button `fire`".into()
            })
        );
        assert_eq!(parse("jump").err().map(|e| e.line), Some(1));
        assert_eq!(parse("wait").err().map(|e| e.line), Some(1));
        assert_eq!(parse("enc x").err().map(|e| e.line), Some(1));
        assert_eq!(parse("lever up").err().map(|e| e.line), Some(1));
        assert_eq!(parse("usb maybe").err().map(|e| e.line), Some(1));
    }

    #[test]
    fn a_resumed_script_keeps_its_line_numbers() {
        let e = Script::parse(
            "wait 1\nbogus",
            40,
            crate::tests::require("longfred-v1a-rev1"),
        )
        .err();
        assert_eq!(e.map(|e| e.line), Some(41));
    }

    #[test]
    fn a_failed_shot_stops_the_script_at_its_line() {
        let _turn = crate::tests::serial();
        let board = crate::tests::require("longfred-v1a-rev1");
        let (_, controls) = crate::tests::board_hw(board);
        let text = "wait 1\nshot /nonexistent-dir/x.png\nwait 1\n";
        let script =
            Script::parse(text, 1, crate::tests::require("longfred-v1a-rev1")).unwrap_or_default();
        assert_eq!(script.0.len(), 3);
        let fail = |_: &std::path::Path| Err("disk full".to_string());
        let env = Env {
            controls,
            shot: &fail,
            panel: &fail,
        };
        let r = run(text, 1, &script, &env);
        assert_eq!(
            r,
            Err("script line 2: /nonexistent-dir/x.png: disk full".to_string())
        );
    }
}
