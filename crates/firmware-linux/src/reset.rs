//! Reset: the process starts again with the same arguments.
//!
//! A restart loses everything a reset loses on the handset (tasks, RAM,
//! held buttons) and keeps what survives it (the settings file). The script
//! does not start over: it continues after the line that was running.

use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::script;

/// Replace the process with a fresh one. Does not return.
pub fn now() -> ! {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => fatal(&format!("cannot find the executable: {e}")),
    };
    // `passt` would quit by itself when the socket closes at `exec`, but the
    // new image could not collect it.
    crate::net::stop_uplink();
    let mut command = Command::new(exe);
    command.args(std::env::args_os().skip(1));
    match script::resume_value() {
        Some(rest) => command.env(script::RESUME_ENV, rest),
        None => command.env_remove(script::RESUME_ENV),
    };
    // `exec` returns only on failure.
    let e = command.exec();
    fatal(&format!("cannot restart: {e}"))
}

fn fatal(message: &str) -> ! {
    log::error!("reset: {message}");
    std::process::exit(1)
}
