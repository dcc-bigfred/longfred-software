//! mDNS between the guest and the host's network.
//!
//! `passt` carries no multicast, and `app::net::mdns` finds the command
//! station by asking `224.0.0.251:5353`. So the frames to that address are
//! taken out of the uplink and sent from a socket of the host; what the host
//! hears there as an answer goes back to the guest as an Ethernet frame.
//!
//! The socket shares port 5353 with whatever else listens there (avahi,
//! browsers), as multicast listeners do. Questions go out of every IPv4
//! interface that is up.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use super::passt::GUEST_IP;
use crate::net::MAC;

pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const PORT: u16 = 5353;

/// Source address of what comes from the host; the same one `passt` uses.
const HOST_MAC: [u8; 6] = [0x9a, 0x55, 0x9a, 0x55, 0x9a, 0x55];
const ETHERTYPE_IPV4: [u8; 2] = [0x08, 0x00];
const UDP: u8 = 17;
const ETHERNET: usize = 14;
const IPV4: usize = 20;
const UDP_HEADER: usize = 8;

/// The DNS payload of a frame the guest sent to the mDNS group, or `None`
/// for any other frame.
pub fn query_payload(frame: &[u8]) -> Option<&[u8]> {
    let ip = frame.get(ETHERNET..)?;
    if frame.get(12..14)? != ETHERTYPE_IPV4 || ip.first()? >> 4 != 4 || *ip.get(9)? != UDP {
        return None;
    }
    let header = usize::from(ip[0] & 0x0F) * 4;
    // A fragment has no UDP header, or no complete payload.
    let fragment = u16::from_be_bytes([ip[6], ip[7]]) & 0x3FFF;
    if header < IPV4 || fragment != 0 || ip[16..20] != GROUP.octets() {
        return None;
    }
    let udp = ip.get(header..)?;
    if u16::from_be_bytes([*udp.get(2)?, *udp.get(3)?]) != PORT {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    udp.get(UDP_HEADER..len)
}

/// Whether a DNS message is an answer (QR bit). Questions of other hosts
/// are not for the guest.
pub fn is_answer(dns: &[u8]) -> bool {
    dns.len() >= 12 && dns[2] & 0x80 != 0
}

/// An Ethernet frame that carries `dns` from `from` to the guest.
///
/// The TTL is 255 because mDNS receivers reject anything else as coming from
/// outside the link.
pub fn answer_frame(dns: &[u8], from: Ipv4Addr) -> Option<Vec<u8>> {
    let udp_len = u16::try_from(UDP_HEADER + dns.len()).ok()?;
    let total = u16::try_from(IPV4).ok()?.checked_add(udp_len)?;
    let mut f = Vec::with_capacity(ETHERNET + usize::from(total));
    f.extend_from_slice(&MAC);
    f.extend_from_slice(&HOST_MAC);
    f.extend_from_slice(&ETHERTYPE_IPV4);
    f.extend_from_slice(&[0x45, 0]);
    f.extend_from_slice(&total.to_be_bytes());
    // Id 0, don't fragment, TTL 255, UDP, checksum filled in below.
    f.extend_from_slice(&[0, 0, 0x40, 0, 255, UDP, 0, 0]);
    f.extend_from_slice(&from.octets());
    f.extend_from_slice(&GUEST_IP);
    let sum = !fold(sum_words(&f[ETHERNET..ETHERNET + IPV4], 0));
    f[ETHERNET + 10..ETHERNET + 12].copy_from_slice(&sum.to_be_bytes());

    f.extend_from_slice(&PORT.to_be_bytes());
    f.extend_from_slice(&PORT.to_be_bytes());
    f.extend_from_slice(&udp_len.to_be_bytes());
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(dns);
    let at = ETHERNET + IPV4;
    let mut sum = sum_words(&from.octets(), 0);
    sum = sum_words(&GUEST_IP, sum);
    sum += u32::from(UDP) + u32::from(udp_len);
    sum = sum_words(&f[at..], sum);
    // A computed zero is sent as all ones; zero means "no checksum".
    let udp_sum = match !fold(sum) {
        0 => 0xFFFF,
        s => s,
    };
    f[at + 6..at + 8].copy_from_slice(&udp_sum.to_be_bytes());
    Some(f)
}

/// Sum of 16-bit big-endian words, an odd last byte padded with zero.
fn sum_words(bytes: &[u8], mut sum: u32) -> u32 {
    for pair in bytes.chunks(2) {
        sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
    }
    sum
}

fn fold(mut sum: u32) -> u16 {
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    u16::try_from(sum).unwrap_or(0xFFFF)
}

/// How long a datagram we sent is remembered, to tell its copies from the
/// loop-back from answers of others.
const ECHO_WINDOW: Duration = Duration::from_secs(2);

/// Datagrams sent lately, with the time of each.
type Sent = Vec<(Instant, Vec<u8>)>;

/// The host's side of the relay.
pub struct Relay {
    socket: UdpSocket,
    /// Where the guest's questions go.
    target: Target,
    /// What was sent lately and when.
    sent: Arc<Mutex<Sent>>,
}

enum Target {
    /// The mDNS group, out of every IPv4 interface that is up.
    Group,
    /// One unicast peer, for tests.
    #[cfg(test)]
    Peer(SocketAddr),
}

/// Addresses of the IPv4 interfaces that are up, the loopback included:
/// a responder may be on any of them.
fn interfaces() -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = interface.addr
            // The loopback and dummy links report "unknown", and work.
            && !matches!(
                interface.oper_status,
                if_addrs::IfOperStatus::Down
                    | if_addrs::IfOperStatus::NotPresent
                    | if_addrs::IfOperStatus::LowerLayerDown
            )
            && !found.contains(&v4.ip)
        {
            found.push(v4.ip);
        }
    }
    found
}

impl Relay {
    /// The real thing: port 5353 on every interface.
    pub fn multicast() -> io::Result<Self> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        // Others listen here too.
        socket.set_reuse_address(true)?;
        socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
        let socket = UdpSocket::from(socket);
        // What this host's own responder (avahi) answers must reach us, and
        // a question must reach it: the loop-back stays on.
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(255)?;
        Ok(Self {
            socket,
            target: Target::Group,
            sent: Arc::default(),
        })
    }

    /// A relay to one unicast peer instead of the group, for tests on
    /// the loopback.
    #[cfg(test)]
    pub fn to(target: SocketAddr) -> io::Result<Self> {
        Ok(Self {
            socket: UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?,
            target: Target::Peer(target),
            sent: Arc::default(),
        })
    }

    /// Send a question or an announcement of the guest.
    pub fn send(&self, dns: &[u8]) {
        {
            let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
            sent.retain(|(at, _)| at.elapsed() < ECHO_WINDOW);
            sent.push((Instant::now(), dns.to_vec()));
        }
        match &self.target {
            Target::Group => {
                let group = SocketAddrV4::new(GROUP, PORT);
                for interface in interfaces() {
                    // Joining again is refused, which is fine; an interface
                    // that came up since the last question is joined now.
                    let _ = self.socket.join_multicast_v4(&GROUP, &interface);
                    if let Err(e) =
                        socket2::SockRef::from(&self.socket).set_multicast_if_v4(&interface)
                    {
                        log::debug!("mdns: interface {interface}: {e}");
                        continue;
                    }
                    if let Err(e) = self.socket.send_to(dns, group) {
                        log::debug!("mdns: send on {interface}: {e}");
                    }
                }
            }
            #[cfg(test)]
            Target::Peer(peer) => {
                let _ = self.socket.send_to(dns, peer);
            }
        }
    }

    /// Hand every answer heard on the host to `deliver` as a frame, on a
    /// thread of its own. What we sent ourselves, coming back from the
    /// loop-back, is not an answer.
    pub fn listen(&self, deliver: impl Fn(&[u8]) + Send + 'static) -> io::Result<()> {
        let socket = self.socket.try_clone()?;
        let sent = Arc::clone(&self.sent);
        std::thread::Builder::new()
            .name("mdns".into())
            .spawn(move || {
                let mut buf = [0u8; 1500];
                let mut failing = false;
                loop {
                    let (n, from) = match socket.recv_from(&mut buf) {
                        Ok((n, SocketAddr::V4(from))) => (n, from),
                        Ok(_) => continue,
                        Err(e) => {
                            // Say it once and ask less often.
                            if !failing {
                                log::warn!("mdns: receive failed: {e}; retrying");
                                failing = true;
                            }
                            std::thread::sleep(Duration::from_secs(1));
                            continue;
                        }
                    };
                    failing = false;
                    let dns = &buf[..n];
                    let ours = sent
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .iter()
                        .any(|(at, data)| at.elapsed() < ECHO_WINDOW && data == dns);
                    if !ours
                        && is_answer(dns)
                        && let Some(frame) = answer_frame(dns, *from.ip())
                    {
                        deliver(&frame);
                    }
                }
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::tests::some;

    /// A frame as the guest's stack would send a question.
    fn question_frame(dns: &[u8]) -> Vec<u8> {
        let mut f = vec![0x01, 0x00, 0x5e, 0, 0, 0xfb];
        f.extend_from_slice(&MAC);
        f.extend_from_slice(&ETHERTYPE_IPV4);
        let total = u16::try_from(IPV4 + UDP_HEADER + dns.len()).unwrap_or(0);
        f.extend_from_slice(&[0x45, 0]);
        f.extend_from_slice(&total.to_be_bytes());
        f.extend_from_slice(&[0, 0, 0, 0, 255, UDP, 0, 0]);
        f.extend_from_slice(&GUEST_IP);
        f.extend_from_slice(&GROUP.octets());
        f.extend_from_slice(&PORT.to_be_bytes());
        f.extend_from_slice(&PORT.to_be_bytes());
        let udp = u16::try_from(UDP_HEADER + dns.len()).unwrap_or(0);
        f.extend_from_slice(&udp.to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(dns);
        f
    }

    /// A header with the QR bit as given and no records.
    fn dns(answer: bool) -> Vec<u8> {
        vec![
            0,
            0,
            if answer { 0x84 } else { 0 },
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]
    }

    #[test]
    fn the_payload_of_a_question_is_found() {
        let q = dns(false);
        assert_eq!(query_payload(&question_frame(&q)), Some(q.as_slice()));
    }

    #[test]
    fn other_frames_are_not_mdns() {
        let q = dns(false);
        let mut other_group = question_frame(&q);
        other_group[ETHERNET + 19] = 0xfc;
        let mut other_port = question_frame(&q);
        other_port[ETHERNET + IPV4 + 3] = 0x35;
        let mut tcp = question_frame(&q);
        tcp[ETHERNET + 9] = 6;
        let mut arp = question_frame(&q);
        arp[12] = 0x08;
        arp[13] = 0x06;
        let mut fragment = question_frame(&q);
        fragment[ETHERNET + 7] = 8;
        for f in [other_group, other_port, tcp, arp, fragment] {
            assert_eq!(query_payload(&f), None);
        }
        assert_eq!(query_payload(&[0; 10]), None);
        // A UDP length that runs past the frame.
        let mut long = question_frame(&q);
        long[ETHERNET + IPV4 + 5] = 0xFF;
        assert_eq!(query_payload(&long), None);
    }

    #[test]
    fn questions_are_not_answers() {
        assert!(is_answer(&dns(true)));
        assert!(!is_answer(&dns(false)));
        assert!(!is_answer(&[0x84; 5]));
    }

    #[test]
    fn an_answer_frame_has_valid_checksums_and_comes_from_the_responder() {
        let from = Ipv4Addr::new(192, 168, 1, 40);
        // An odd length exercises the padded last byte of the checksum.
        for len in [12, 13, 200] {
            let mut payload = dns(true);
            payload.resize(len, 0xA5);
            let f = some(answer_frame(&payload, from), "no frame");
            assert_eq!(f[..6], MAC);
            assert_eq!(f[ETHERNET + 8], 255, "TTL");
            assert_eq!(f[ETHERNET + 12..ETHERNET + 16], from.octets());
            assert_eq!(f[ETHERNET + 16..ETHERNET + 20], GUEST_IP);
            // A header with its checksum in place sums to all ones.
            assert_eq!(fold(sum_words(&f[ETHERNET..ETHERNET + IPV4], 0)), 0xFFFF);
            let udp = &f[ETHERNET + IPV4..];
            let mut sum = sum_words(&from.octets(), 0);
            sum = sum_words(&GUEST_IP, sum);
            sum += u32::from(UDP) + u32::try_from(udp.len()).unwrap_or(0);
            assert_eq!(fold(sum_words(udp, sum)), 0xFFFF);
            assert_eq!(&udp[UDP_HEADER..], payload.as_slice());
            assert_eq!(
                usize::from(u16::from_be_bytes([f[ETHERNET + 2], f[ETHERNET + 3]])),
                IPV4 + udp.len()
            );
        }
    }

    #[test]
    fn a_question_goes_out_and_the_answer_comes_back_as_a_frame() {
        // The "network" is a responder on the loopback; nothing is
        // announced to the LAN.
        let responder = some(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok(), "bind");
        let addr = some(responder.local_addr().ok(), "address");
        assert!(
            responder
                .set_read_timeout(Some(Duration::from_secs(5)))
                .is_ok()
        );
        let relay = some(Relay::to(addr).ok(), "relay");
        let (tx, rx) = mpsc::channel();
        assert!(relay.listen(move |f| drop(tx.send(f.to_vec()))).is_ok());

        let q = dns(false);
        let payload = some(
            query_payload(&question_frame(&q)).map(<[u8]>::to_vec),
            "not a question",
        );
        relay.send(&payload);
        let mut buf = [0u8; 64];
        let (n, back) = some(
            responder.recv_from(&mut buf).ok(),
            "the question did not arrive",
        );
        assert_eq!(&buf[..n], q.as_slice());
        // A question of someone else is not forwarded; the answer is.
        assert!(responder.send_to(&dns(false), back).is_ok());
        assert!(responder.send_to(&dns(true), back).is_ok());
        let frame = some(
            rx.recv_timeout(Duration::from_secs(5)).ok(),
            "no frame for the guest",
        );
        assert_eq!(frame[ETHERNET + IPV4 + UDP_HEADER..], dns(true));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_question_reaches_a_responder_on_any_interface_and_no_echo_comes_back() {
        if !crate::tests::namespaced(
            "net::mdns::tests::a_question_reaches_a_responder_on_any_interface_and_no_echo_comes_back",
        ) {
            return;
        }
        // The responder listens on the second dummy link only.
        let second = Ipv4Addr::new(192, 168, 78, 2);
        let responder = some(
            Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok(),
            "socket",
        );
        assert!(responder.set_reuse_address(true).is_ok());
        assert!(
            responder
                .bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())
                .is_ok()
        );
        let responder = UdpSocket::from(responder);
        assert!(responder.join_multicast_v4(&GROUP, &second).is_ok());
        assert!(
            socket2::SockRef::from(&responder)
                .set_multicast_if_v4(&second)
                .is_ok()
        );
        assert!(
            responder
                .set_read_timeout(Some(Duration::from_secs(5)))
                .is_ok()
        );

        let relay = some(Relay::multicast().ok(), "relay");
        let (tx, rx) = mpsc::channel();
        assert!(relay.listen(move |f| drop(tx.send(f.to_vec()))).is_ok());
        relay.send(&dns(false));
        let mut buf = [0u8; 64];
        let (n, _) = some(
            responder.recv_from(&mut buf).ok(),
            "question on the second link",
        );
        assert_eq!(&buf[..n], dns(false).as_slice());

        // An announcement of the guest is heard back on the loop-back and
        // must not be handed to the guest as an answer of someone else.
        relay.send(&dns(true));
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());

        // A real answer, from the responder, comes through once.
        let mut answer = dns(true);
        answer.push(1);
        assert!(
            responder
                .send_to(&answer, SocketAddrV4::new(GROUP, PORT))
                .is_ok()
        );
        let frame = some(
            rx.recv_timeout(Duration::from_secs(5)).ok(),
            "no frame for the guest",
        );
        assert_eq!(frame[ETHERNET + 12..ETHERNET + 16], second.octets());
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    }
}
