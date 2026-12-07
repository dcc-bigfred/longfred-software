//! Command line.

use std::path::PathBuf;

use clap::Parser;
use clap::builder::PossibleValuesParser;
use longfred_proto::command::Protocol;
use longfred_proto::network::ServerEndpoint;

use crate::board;

#[derive(Parser, Debug)]
#[command(name = "longfred-emu", version, about = "LongFred throttle emulator")]
pub struct Cli {
    /// Board to emulate.
    #[arg(long, default_value = board::default_id(), value_parser = PossibleValuesParser::new(board::ids()))]
    pub board: String,

    /// Settings file (default: $XDG_STATE_HOME/longfred-emu/<board>.bin).
    #[arg(long, value_name = "FILE")]
    pub state: Option<PathBuf>,

    /// Name of the one Wi-Fi network in range.
    #[arg(long, default_value = "test")]
    pub ssid: String,

    /// WPA2 passphrase of that network.
    #[arg(long, default_value = "12345678")]
    pub psk: String,

    #[command(flatten)]
    pub net: NetArgs,

    /// Battery charge in percent.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub battery: u8,

    /// Start with USB plugged in.
    #[arg(long)]
    pub usb: bool,

    /// Pixels per OLED pixel in the window and in screenshots.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=16))]
    pub scale: u32,

    /// No window: run the script and exit.
    #[arg(long)]
    pub headless: bool,

    /// Input script (`-` reads standard input).
    #[arg(long, value_name = "FILE")]
    pub script: Option<String>,

    /// Do not reset when the domain loop stalls (for debugging).
    #[arg(long)]
    pub no_watchdog: bool,
}

/// The network side.
#[derive(clap::Args, Debug)]
pub struct NetArgs {
    /// Command station to select once the network is up:
    /// host:port[/withrottle|z21|bigfred]. This computer's own addresses
    /// (localhost, 127.*) are reached through the gateway, 10.0.2.2.
    #[arg(long, value_name = "HOST:PORT[/PROTOCOL]", value_parser = parse_server)]
    pub server: Option<ServerEndpoint>,

    /// The passt binary (default: `passt` from PATH).
    #[arg(long, value_name = "FILE")]
    pub passt: Option<PathBuf>,

    /// Host port (loopback only) of the settings page in programming mode.
    /// Default: 8080, or the next free one.
    #[arg(long, value_name = "PORT")]
    pub prog_port: Option<u16>,

    /// No network: do not start passt.
    #[arg(long)]
    pub no_net: bool,
}

/// `host:port[/protocol]`; the host is resolved here, on the host.
fn parse_server(text: &str) -> Result<ServerEndpoint, String> {
    use std::net::{SocketAddr, ToSocketAddrs};
    let (address, protocol) = match text.split_once('/') {
        None => (text, Protocol::WiThrottle),
        Some((address, "withrottle")) => (address, Protocol::WiThrottle),
        Some((address, "z21")) => (address, Protocol::Z21),
        Some((address, "bigfred")) => (address, Protocol::BigFred),
        Some((_, other)) => {
            return Err(format!(
                "unknown protocol `{other}` (withrottle, z21 or bigfred)"
            ));
        }
    };
    let ip = address
        .to_socket_addrs()
        .map_err(|e| format!("{address}: {e}"))?
        .find_map(|a| match a {
            SocketAddr::V4(a) => Some(a),
            SocketAddr::V6(_) => None,
        })
        .ok_or_else(|| format!("{address}: no IPv4 address"))?;
    let octets = ip.ip().octets();
    Ok(ServerEndpoint {
        // The guest's 127.0.0.1 is itself.
        ip: if octets[0] == 127 {
            crate::net::HOST_IP
        } else {
            octets
        },
        port: ip.port(),
        protocol,
    })
}

impl Cli {
    /// Settings file of this run.
    pub fn state_path(&self) -> PathBuf {
        if let Some(path) = &self.state {
            return path.clone();
        }
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("state"))
            })
            .unwrap_or_else(std::env::temp_dir);
        base.join("longfred-emu")
            .join(format!("{}.bin", self.board))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_is_the_gateway() {
        for text in [
            "127.0.0.1:12090",
            "localhost:12090",
            "127.1.2.3:12090/withrottle",
        ] {
            assert_eq!(
                parse_server(text),
                Ok(ServerEndpoint {
                    ip: [10, 0, 2, 2],
                    port: 12090,
                    protocol: Protocol::WiThrottle
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn other_hosts_and_protocols_are_kept() {
        assert_eq!(
            parse_server("192.168.1.20:21105/z21"),
            Ok(ServerEndpoint {
                ip: [192, 168, 1, 20],
                port: 21105,
                protocol: Protocol::Z21
            })
        );
        assert_eq!(
            parse_server("192.168.1.20:12090/bigfred").map(|e| e.protocol),
            Ok(Protocol::BigFred)
        );
    }

    #[test]
    fn nonsense_is_refused() {
        assert!(parse_server("192.168.1.20").is_err());
        assert!(parse_server("192.168.1.20:12090/dcc").is_err());
        assert!(parse_server("192.168.1.20:99999").is_err());
    }
}
