//! `BigFred` handset API (`/handsets-api/v1`): JSON bodies and what the answers
//! mean. Specified in `docs/handsets.md` of the bigfred repository.

use serde::{Deserialize, Serialize, Serializer};

use crate::network::{RoamStatus, StaNet, WifiLink};

pub const REGISTER_PATH: &str = "/handsets-api/v1/remotes/register";
pub const PAIR_WITH_CODE_PATH: &str = "/handsets-api/v1/remotes/pair-with-code";
pub const REPORT_PATH: &str = "/handsets-api/v1/remotes/report";

/// Length of the token that authorises reports.
pub const TOKEN_LEN: usize = 32;
/// Report token as received.
pub type Token = heapless::String<TOKEN_LEN>;

/// Who is asking: the UUID of the handset and the `WiThrottle` port it is
/// connected to, which tells the server the command station.
#[derive(Clone, Copy, Debug)]
pub struct HandsetRef<'a> {
    pub uuid: &'a str,
    pub port: u16,
}

#[derive(Serialize)]
struct RegisterBody<'a> {
    uuid: &'a str,
    port: u16,
    login: &'a str,
    pin: &'a str,
}

#[derive(Serialize)]
struct PairBody<'a> {
    uuid: &'a str,
    port: u16,
    #[serde(rename = "pairingCode")]
    pairing_code: &'a str,
}

/// Body of `register`; `None` when `out` is too small.
pub fn encode_register(
    out: &mut [u8],
    who: HandsetRef<'_>,
    login: &str,
    pin: &str,
) -> Option<usize> {
    let HandsetRef { uuid, port } = who;
    serde_json_core::to_slice(
        &RegisterBody {
            uuid,
            port,
            login,
            pin,
        },
        out,
    )
    .ok()
}

/// Body of `pair-with-code`; `None` when `out` is too small.
pub fn encode_pair(out: &mut [u8], who: HandsetRef<'_>, pairing_code: &str) -> Option<usize> {
    let HandsetRef { uuid, port } = who;
    serde_json_core::to_slice(
        &PairBody {
            uuid,
            port,
            pairing_code,
        },
        out,
    )
    .ok()
}

/// Answer to `register` or `pair-with-code`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingAnswer {
    /// The handset is paired. `created` is `false` when it was before; after a new
    /// pairing the command station tells the open `WiThrottle` session as well.
    Paired { token: Token, created: bool },
    /// Wrong login, PIN or code. Asking again with the same data is pointless and
    /// uses up the failures the server allows.
    Rejected,
    /// The account is switched off.
    AccountDisabled,
    /// This server has no handset API: an older `BigFred`.
    TooOld,
    /// Anything that may be different next time.
    Failed,
}

#[derive(Deserialize)]
struct TokenBody<'a> {
    token: &'a str,
}

#[derive(Deserialize)]
struct ErrorBody<'a> {
    #[allow(dead_code, reason = "its presence tells an API error from a web page")]
    error: &'a str,
}

fn is_api_error(body: &[u8]) -> bool {
    serde_json_core::from_slice::<ErrorBody<'_>>(body).is_ok()
}

/// Interpret the raw HTTP response to a pairing request.
#[must_use]
pub fn pairing_answer(response: &[u8]) -> PairingAnswer {
    let Some((status, body)) = split_response(response) else {
        return PairingAnswer::Failed;
    };
    match status {
        200 | 201 => match parse_token(body) {
            Some(token) => PairingAnswer::Paired {
                token,
                created: status == 201,
            },
            // An older server answers unknown paths with its start page.
            None => PairingAnswer::TooOld,
        },
        401 => PairingAnswer::Rejected,
        403 => PairingAnswer::AccountDisabled,
        404 | 405 if !is_api_error(body) => PairingAnswer::TooOld,
        _ => PairingAnswer::Failed,
    }
}

fn parse_token(body: &[u8]) -> Option<Token> {
    let (parsed, _) = serde_json_core::from_slice::<TokenBody<'_>>(body).ok()?;
    if parsed.token.len() != TOKEN_LEN {
        return None;
    }
    Token::try_from(parsed.token).ok()
}

/// Answer to a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportAnswer {
    Stored,
    /// Not paired any more, or a token of another server.
    Refused,
    Failed,
}

/// Interpret the raw HTTP response to a report.
#[must_use]
pub fn report_answer(response: &[u8]) -> ReportAnswer {
    match split_response(response) {
        Some((204, _)) => ReportAnswer::Stored,
        Some((401 | 404, _)) => ReportAnswer::Refused,
        _ => ReportAnswer::Failed,
    }
}

/// Charger state; absent on boards without a charger chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Charge {
    Idle,
    Pre,
    Fast,
    Done,
}

/// Battery part of a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BatteryReport {
    pub percent: u8,
    pub millivolts: u16,
    #[serde(rename = "usbPower")]
    pub usb_power: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge: Option<Charge>,
}

/// Status of the handset. There is deliberately no field for the Wi-Fi password.
#[derive(Clone, Copy, Debug)]
pub struct Report<'a> {
    pub hostname: &'a str,
    pub name: &'a str,
    pub variant: &'a str,
    pub firmware: &'a str,
    pub battery: Option<BatteryReport>,
    pub link: Option<&'a WifiLink>,
    pub net: Option<StaNet>,
    pub dhcp: bool,
}

#[derive(Serialize)]
struct ReportBody<'a> {
    uuid: &'a str,
    port: u16,
    hostname: &'a str,
    name: &'a str,
    variant: &'a str,
    firmware: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    battery: Option<BatteryReport>,
    network: NetworkBody<'a>,
}

#[derive(Serialize)]
struct NetworkBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    ssid: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bssid: Option<MacText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rssi: Option<i8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mac: Option<MacText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ip: Option<Ipv4Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<Ipv4Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dns: Option<Ipv4Text>,
    dhcp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    roaming: Option<RoamStatus>,
}

/// Body of `report`; `None` when `out` is too small.
pub fn encode_report(out: &mut [u8], who: HandsetRef<'_>, r: &Report<'_>) -> Option<usize> {
    let body = ReportBody {
        uuid: who.uuid,
        port: who.port,
        hostname: r.hostname,
        name: r.name,
        variant: r.variant,
        firmware: r.firmware,
        battery: r.battery,
        network: NetworkBody {
            ssid: r.link.map(|l| l.ssid.as_str()),
            bssid: r.link.map(|l| MacText(l.bssid)),
            channel: r.link.map(|l| l.channel),
            rssi: r.link.filter(|l| l.rssi_live).map(|l| l.rssi),
            mac: r.net.map(|n| MacText(n.mac)),
            ip: r.net.map(|n| Ipv4Text(n.ip)),
            prefix: r.net.map(|n| n.prefix),
            gateway: r.net.and_then(|n| n.gateway).map(Ipv4Text),
            dns: r.net.and_then(|n| n.dns).map(Ipv4Text),
            dhcp: r.dhcp,
            roaming: r.link.map(|l| l.roaming),
        },
    };
    serde_json_core::to_slice(&body, out).ok()
}

/// `aa:bb:cc:dd:ee:ff`
struct MacText([u8; 6]);

impl Serialize for MacText {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = heapless::String::<17>::new();
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 {
                let _ = text.push(':');
            }
            let _ = text.push(HEX[usize::from(b >> 4)] as char);
            let _ = text.push(HEX[usize::from(b & 0x0f)] as char);
        }
        s.serialize_str(text.as_str())
    }
}

/// `a.b.c.d`
struct Ipv4Text([u8; 4]);

impl Serialize for Ipv4Text {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut text = heapless::String::<15>::new();
        for (i, oct) in self.0.iter().enumerate() {
            if i > 0 {
                let _ = text.push('.');
            }
            if *oct >= 100 {
                let _ = text.push((b'0' + oct / 100) as char);
            }
            if *oct >= 10 {
                let _ = text.push((b'0' + (oct / 10) % 10) as char);
            }
            let _ = text.push((b'0' + oct % 10) as char);
        }
        s.serialize_str(text.as_str())
    }
}

/// Split status code and body from a raw HTTP response.
fn split_response(response: &[u8]) -> Option<(u16, &[u8])> {
    let header_end = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let status_end = response.windows(2).position(|w| w == b"\r\n")?;
    let status = core::str::from_utf8(response.get(..status_end)?).ok()?;
    let mut parts = status.split_ascii_whitespace();
    let version = parts.next()?;
    let code = parts.next()?.parse::<u16>().ok()?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return None;
    }
    Some((code, response.get(header_end + 4..)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::RoamState;

    const WHO: HandsetRef<'static> = HandsetRef {
        uuid: "3f2b8c1e-5d4a-4f6b-9c7d-0a1b2c3d4e5f",
        port: 12090,
    };
    const PAIRED: &str = "\r\nContent-Type: application/json\r\n\r\n{\"token\":\"0123456789abcdef0123456789abcdef\"}\n";

    fn text(buf: &[u8], n: Option<usize>) -> &str {
        core::str::from_utf8(&buf[..n.unwrap()]).unwrap()
    }

    #[test]
    fn pairing_bodies() {
        let mut buf = [0u8; 256];
        let n = encode_register(&mut buf, WHO, "o\"ps", "1234");
        assert_eq!(
            text(&buf, n),
            r#"{"uuid":"3f2b8c1e-5d4a-4f6b-9c7d-0a1b2c3d4e5f","port":12090,"login":"o\"ps","pin":"1234"}"#
        );
        let n = encode_pair(&mut buf, WHO, "120945");
        assert_eq!(
            text(&buf, n),
            r#"{"uuid":"3f2b8c1e-5d4a-4f6b-9c7d-0a1b2c3d4e5f","port":12090,"pairingCode":"120945"}"#
        );
        assert_eq!(encode_pair(&mut [0u8; 16], WHO, "120945"), None);
    }

    fn answer(status: &str, rest: &str) -> PairingAnswer {
        let mut raw = heapless::String::<512>::new();
        raw.push_str("HTTP/1.1 ").unwrap();
        raw.push_str(status).unwrap();
        raw.push_str(rest).unwrap();
        pairing_answer(raw.as_bytes())
    }

    #[test]
    fn new_and_repeated_pairing() {
        let token = Token::try_from("0123456789abcdef0123456789abcdef").unwrap();
        for (status, created) in [("201 Created", true), ("200 OK", false)] {
            assert_eq!(
                answer(status, PAIRED),
                PairingAnswer::Paired {
                    token: token.clone(),
                    created
                }
            );
        }
    }

    #[test]
    fn refusals_are_told_from_passing_trouble() {
        let json = |code| {
            let mut s = heapless::String::<128>::new();
            let _ = core::fmt::write(&mut s, format_args!("\r\n\r\n{{\"error\":\"{code}\"}}"));
            s
        };
        assert_eq!(
            answer("401 Unauthorized", &json("invalid_credentials")),
            PairingAnswer::Rejected
        );
        assert_eq!(
            answer("403 Forbidden", &json("account_deactivated")),
            PairingAnswer::AccountDisabled
        );
        for (status, code) in [
            ("404 Not Found", "station_not_found"),
            ("429 Too Many Requests", "rate_limited"),
            ("503 Service Unavailable", "remote_not_configured"),
        ] {
            assert_eq!(answer(status, &json(code)), PairingAnswer::Failed, "{code}");
        }
        assert_eq!(pairing_answer(b""), PairingAnswer::Failed);
        assert_eq!(pairing_answer(b"SSH-2.0\r\n\r\n"), PairingAnswer::Failed);
    }

    #[test]
    fn an_older_server_is_recognised() {
        // Production build: the start page for any unknown path.
        assert_eq!(
            answer("200 OK", "\r\n\r\n<!doctype html><html>"),
            PairingAnswer::TooOld
        );
        // Development build.
        assert_eq!(
            answer("404 Not Found", "\r\n\r\n404 page not found\n"),
            PairingAnswer::TooOld
        );
        assert_eq!(
            answer("405 Method Not Allowed", "\r\n\r\n"),
            PairingAnswer::TooOld
        );
    }

    #[test]
    fn report_answers() {
        assert_eq!(
            report_answer(b"HTTP/1.1 204 No Content\r\n\r\n"),
            ReportAnswer::Stored
        );
        assert_eq!(
            report_answer(b"HTTP/1.1 404 Not Found\r\n\r\n{}"),
            ReportAnswer::Refused
        );
        assert_eq!(
            report_answer(b"HTTP/1.1 500 Oops\r\n\r\n"),
            ReportAnswer::Failed
        );
        // An older server's start page is not a stored report.
        assert_eq!(
            report_answer(b"HTTP/1.1 200 OK\r\n\r\n<html>"),
            ReportAnswer::Failed
        );
    }

    fn link() -> WifiLink {
        WifiLink {
            ssid: heapless::String::try_from("hall").unwrap(),
            rssi: -61,
            rssi_live: true,
            bssid: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01],
            channel: 6,
            roaming: RoamStatus {
                r: RoamState::On,
                k: RoamState::Off,
                v: RoamState::Unsupported,
            },
        }
    }

    fn report(link: Option<&WifiLink>) -> Report<'_> {
        Report {
            hostname: "longred_ab12cd",
            name: "Yard",
            variant: "longfred-v1a",
            firmware: "0.1.0",
            battery: Some(BatteryReport {
                percent: 87,
                millivolts: 4010,
                usb_power: true,
                charge: Some(Charge::Fast),
            }),
            link,
            net: Some(StaNet {
                ip: [10, 0, 0, 105],
                prefix: 24,
                gateway: Some([10, 0, 0, 1]),
                dns: None,
                mac: [2, 0, 0, 0, 0, 0x1f],
            }),
            dhcp: true,
        }
    }

    #[test]
    fn report_body() {
        let mut buf = [0u8; 768];
        let l = link();
        let n = encode_report(&mut buf, WHO, &report(Some(&l)));
        assert_eq!(
            text(&buf, n),
            concat!(
                r#"{"uuid":"3f2b8c1e-5d4a-4f6b-9c7d-0a1b2c3d4e5f","port":12090,"#,
                r#""hostname":"longred_ab12cd","name":"Yard","variant":"longfred-v1a","firmware":"0.1.0","#,
                r#""battery":{"percent":87,"millivolts":4010,"usbPower":true,"charge":"fast"},"#,
                r#""network":{"ssid":"hall","bssid":"aa:bb:cc:dd:ee:01","channel":6,"rssi":-61,"#,
                r#""mac":"02:00:00:00:00:1f","ip":"10.0.0.105","prefix":24,"gateway":"10.0.0.1","#,
                r#""dhcp":true,"roaming":{"r":"on","k":"off","v":"unsupported"}}}"#,
            )
        );
    }

    #[test]
    fn report_leaves_out_what_is_not_known() {
        let mut buf = [0u8; 768];
        let mut l = link();
        l.rssi_live = false;
        let n = encode_report(&mut buf, WHO, &report(Some(&l)));
        assert!(
            !text(&buf, n).contains("rssi"),
            "a value from the last scan"
        );
        let mut r = report(None);
        r.battery = None;
        r.net = None;
        let n = encode_report(&mut buf, WHO, &r);
        assert!(text(&buf, n).ends_with(r#""network":{"dhcp":true}}"#));
        assert!(!text(&buf, n).contains("battery"));
    }

    #[test]
    fn the_longest_report_fits_the_buffer_of_the_firmware() {
        let mut l = link();
        // Every character needs escaping.
        let quotes = core::str::from_utf8(&[b'"'; 32]).unwrap();
        l.ssid = heapless::String::try_from(quotes).unwrap();
        let mut r = report(Some(&l));
        r.name = quotes;
        r.net = Some(StaNet {
            ip: [255; 4],
            prefix: 32,
            gateway: Some([255; 4]),
            dns: Some([255; 4]),
            mac: [255; 6],
        });
        let mut buf = [0u8; 1024];
        assert!(encode_report(&mut buf, WHO, &r).is_some());
    }
}
