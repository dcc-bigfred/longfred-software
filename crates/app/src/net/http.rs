//! One HTTP exchange over a socket of its own.

use embassy_net::tcp::TcpSocket;
use embassy_net::{IpAddress, IpEndpoint, Stack};
use embassy_time::{Duration, with_timeout};

/// Where to, and how long each step may take.
#[derive(Clone, Copy)]
pub struct Target {
    pub ip: [u8; 4],
    pub port: u16,
    pub timeout: Duration,
}

async fn write_all(sock: &mut TcpSocket<'_>, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        match sock.write(data).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => data = &data[n..],
        }
    }
    true
}

/// Send `head` and the first `body_len` bytes of `buf`, then read the response into
/// `buf` until the server closes or `buf` is full. Returns its length; `None` when
/// the request did not get through.
pub async fn exchange(
    stack: Stack<'static>,
    to: Target,
    head: &str,
    buf: &mut [u8],
    body_len: usize,
    rx: &mut [u8],
    tx: &mut [u8],
) -> Option<usize> {
    let mut sock = TcpSocket::new(stack, rx, tx);
    sock.set_timeout(Some(to.timeout));
    let [a, b, c, d] = to.ip;
    let remote = IpEndpoint::new(IpAddress::v4(a, b, c, d), to.port);
    if !matches!(
        with_timeout(to.timeout, sock.connect(remote)).await,
        Ok(Ok(()))
    ) {
        return None;
    }
    if !write_all(&mut sock, head.as_bytes()).await
        || !write_all(&mut sock, buf.get(..body_len)?).await
    {
        return None;
    }
    let mut used = 0;
    while used < buf.len() {
        match with_timeout(to.timeout, sock.read(&mut buf[used..])).await {
            Ok(Ok(n)) if n > 0 => used += n,
            _ => break,
        }
    }
    Some(used)
}
