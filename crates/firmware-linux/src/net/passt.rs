//! The uplink: a `passt` process that gives the guest stack a network
//! without root.
//!
//! `passt` speaks Ethernet frames on a unix socket, each preceded by its
//! length as four bytes, big endian. It answers DHCP itself and turns the
//! guest's TCP, UDP and ping into ordinary sockets of this user.
//!
//! The guest is `10.0.2.15/24` behind a gateway `10.0.2.2` that stands for
//! the host's loopback. Left to itself `passt` would hand the guest the
//! host's own address, and a BigFred on this computer would then announce
//! an address the guest takes for its own.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use longfred_80211::net::MTU;

/// What the guest gets from `passt`'s DHCP server.
pub const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
/// The host's loopback as the guest sees it.
pub const HOST_IP: [u8; 4] = [10, 0, 2, 2];

/// How long `passt` may take to open its socket.
const START_TIMEOUT: Duration = Duration::from_secs(3);

/// Why `passt` did not start.
#[derive(Debug)]
pub enum StartError {
    /// There is no such program.
    Missing(String),
    /// It ran and failed (a port it was asked for is taken, for one).
    Failed(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Missing(m) | Self::Failed(m)) = self;
        f.write_str(m)
    }
}

/// One read from the socket.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    /// This many bytes are in the buffer.
    Data(usize),
    /// A frame longer than the stack takes was read and dropped.
    TooLong(usize),
}

/// Read one frame into `buf`. `None` at a clean end of the stream; an end in
/// the middle of a frame is an error.
pub fn read_frame<R: Read>(from: &mut R, buf: &mut [u8; MTU]) -> io::Result<Option<Frame>> {
    let mut head = [0u8; 4];
    let mut got = 0;
    while got < head.len() {
        match from.read(&mut head[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => got += n,
        }
    }
    let len = u32::from_be_bytes(head) as usize;
    if len <= MTU {
        from.read_exact(&mut buf[..len])?;
        return Ok(Some(Frame::Data(len)));
    }
    // Keep the stream in step: the next length follows this frame.
    let skipped = io::copy(&mut from.take(len as u64), &mut io::sink())?;
    if skipped != len as u64 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Frame::TooLong(len)))
}

/// Write one frame with its length.
pub fn write_frame<W: Write>(to: &mut W, frame: &[u8]) -> io::Result<()> {
    let len = u32::try_from(frame.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // One write, so a frame is never interleaved with another.
    let mut out = Vec::with_capacity(4 + frame.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(frame);
    to.write_all(&out)
}

/// The process, kept for [`stop`].
static CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// Set by [`stop`]: from then on the end of the stream is expected.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// Whether `passt` was stopped on purpose, so that its end is no news.
pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// Stop `passt` and collect it. A reset calls this before it replaces the
/// process: the new image cannot wait for a child it does not know, and the
/// old one would stay a zombie.
pub fn stop() {
    STOPPING.store(true, Ordering::Release);
    let child = CHILD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Start `passt` (`binary`, or the one in `PATH`) and connect to it.
///
/// `--one-off` makes it quit when our end of the socket closes. That
/// socket is closed by the system however this process ends: a normal exit,
/// a signal, or the `exec` of a reset (the descriptor is close-on-exec).
/// Nothing here has to run for `passt` not to outlive the emulator.
///
/// `forward` is a TCP port of the host's loopback, and only the loopback,
/// that `passt` hands to port 80 of the guest.
pub fn start(binary: Option<&Path>, forward: Option<u16>) -> Result<UnixStream, StartError> {
    let dir = socket_dir().map_err(|e| StartError::Failed(format!("socket directory: {e}")))?;
    let result = start_in(binary, forward, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn start_in(
    binary: Option<&Path>,
    forward: Option<u16>,
    dir: &Path,
) -> Result<UnixStream, StartError> {
    let socket = dir.join("passt.sock");
    let program = binary.unwrap_or_else(|| Path::new("passt"));
    let mut child = Command::new(program)
        .args(["--foreground", "--quiet", "--one-off", "--ipv4-only"])
        .args(["--address", &ip(GUEST_IP), "--netmask", "24"])
        // The gateway is the host's loopback, which is what passt does by
        // default.
        .args(["--gateway", &ip(HOST_IP)])
        // The guest is a handset: the default 64 KiB frames do not fit it.
        .args(["--mtu", "1500", "--udp-ports", "none", "--tcp-ports"])
        // Never anything but the loopback: the page it serves carries
        // Wi-Fi passphrases.
        .arg(forward.map_or_else(|| "none".to_string(), |port| format!("127.0.0.1/{port}:80")))
        .arg("--socket")
        .arg(&socket)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                StartError::Missing(format!("{} not found", program.display()))
            } else {
                StartError::Failed(format!("{}: {e}", program.display()))
            }
        })?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(stream) = UnixStream::connect(&socket) {
            *CHILD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);
            return Ok(stream);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(StartError::Failed(format!(
                "{} exited at start: {status}",
                program.display()
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(StartError::Failed(format!(
                "{} did not open its socket",
                program.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn ip(a: [u8; 4]) -> String {
    std::net::Ipv4Addr::from(a).to_string()
}

/// A fresh private directory for the socket. The name differs on every
/// start: after a reset the process id is the same, and the old `passt` may
/// still be removing its socket.
fn socket_dir() -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("longfred-emu-{}-{nanos}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that returns at most `step` bytes per call, like a socket.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(self.data.len()).min(out.len());
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        assert!(write_frame(&mut v, payload).is_ok());
        v
    }

    #[test]
    fn a_frame_is_its_length_big_endian_and_the_bytes() {
        assert_eq!(framed(&[7, 8, 9]), [0, 0, 0, 3, 7, 8, 9]);
    }

    #[test]
    fn partial_reads_still_give_whole_frames_in_order() {
        let mut wire = framed(&[1; 60]);
        wire.extend(framed(&[2; 5]));
        let mut buf = [0u8; MTU];
        for step in [1, 2, 3, 7, 64] {
            let mut from = Trickle { data: &wire, step };
            assert_eq!(
                read_frame(&mut from, &mut buf).ok(),
                Some(Some(Frame::Data(60)))
            );
            assert_eq!(buf[..60], [1; 60]);
            assert_eq!(
                read_frame(&mut from, &mut buf).ok(),
                Some(Some(Frame::Data(5)))
            );
            assert_eq!(buf[..5], [2; 5]);
            assert_eq!(read_frame(&mut from, &mut buf).ok(), Some(None));
        }
    }

    #[test]
    fn a_frame_too_long_is_dropped_and_the_next_one_is_not_lost() {
        let mut wire = framed(&vec![9; MTU + 1]);
        wire.extend(framed(&[4; 3]));
        let mut buf = [0u8; MTU];
        let mut from = Trickle {
            data: &wire,
            step: 100,
        };
        assert_eq!(
            read_frame(&mut from, &mut buf).ok(),
            Some(Some(Frame::TooLong(MTU + 1)))
        );
        assert_eq!(
            read_frame(&mut from, &mut buf).ok(),
            Some(Some(Frame::Data(3)))
        );
        assert_eq!(buf[..3], [4; 3]);
    }

    #[test]
    fn the_largest_frame_fits() {
        let wire = framed(&vec![5; MTU]);
        let mut buf = [0u8; MTU];
        let mut from = Trickle {
            data: &wire,
            step: 1000,
        };
        assert_eq!(
            read_frame(&mut from, &mut buf).ok(),
            Some(Some(Frame::Data(MTU)))
        );
    }

    #[test]
    fn a_stream_cut_short_is_an_error_not_a_frame() {
        let mut buf = [0u8; MTU];
        let wire = framed(&[1; 10]);
        for cut in [1, 3, 4, 9] {
            let mut from = Trickle {
                data: &wire[..cut],
                step: 2,
            };
            assert!(read_frame(&mut from, &mut buf).is_err(), "cut at {cut}");
        }
        // Cut in the middle of a frame that is too long.
        let long = framed(&vec![0; MTU + 10]);
        let mut from = Trickle {
            data: &long[..100],
            step: 50,
        };
        assert!(read_frame(&mut from, &mut buf).is_err());
    }
}
