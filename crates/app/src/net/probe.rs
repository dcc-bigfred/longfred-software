//! HTTP probe that distinguishes BigFred from a generic WiThrottle host.

use embassy_net::Stack;
use embassy_time::Duration;
use longfred_proto::caps::{Probe, http_probe_matches};
use longfred_proto::command::Protocol;

use super::http::{self, Target};

/// True when `ip` answers the BigFred HTTP probe on the protocol's probe port.
pub async fn is_bigfred(stack: Stack<'static>, ip: [u8; 4], rx: &mut [u8], tx: &mut [u8]) -> bool {
    let Probe::HttpGet { port, path, expect } = Protocol::BigFred.probe() else {
        return false;
    };
    let mut head = heapless::String::<128>::new();
    if core::fmt::write(
        &mut head,
        format_args!("GET {path} HTTP/1.1\r\nHost: bigfred\r\nConnection: close\r\n\r\n"),
    )
    .is_err()
    {
        return false;
    }
    let to = Target {
        ip,
        port,
        timeout: Duration::from_secs(2),
    };
    let mut response = [0u8; 1024];
    match http::exchange(stack, to, &head, &mut response, 0, rx, tx).await {
        Some(n) => http_probe_matches(&response[..n], expect.as_bytes()),
        None => false,
    }
}
