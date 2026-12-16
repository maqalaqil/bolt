//! Parse the packets a gateway holds and build the few replies that have to
//! come from an outside address.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Both ends belong to the same address family.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Flow {
    pub(super) client: SocketAddr,
    pub(super) server: SocketAddr,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Packet<'a> {
    Open { flow: Flow, sequence: u32 },
    Echo { flow: Flow, body: &'a [u8] },
}

fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

struct Parts<'a> {
    client: IpAddr,
    server: IpAddr,
    protocol: i32,
    body: &'a [u8],
}

fn split(data: &[u8]) -> Option<Parts<'_>> {
    match data.first()? >> 4 {
        4 => {
            let header = usize::from(data[0] & 15) * 4;
            let total = usize::from(word(data, 2)?);
            if header < 20 || total < header {
                return None;
            }
            let address = |at: usize| {
                let bytes = <[u8; 4]>::try_from(data.get(at..at + 4)?).ok()?;
                Some(IpAddr::from(bytes))
            };
            Some(Parts {
                client: address(12)?,
                server: address(16)?,
                protocol: i32::from(*data.get(9)?),
                body: data.get(header..total)?,
            })
        }
        6 => {
            let total = 40 + usize::from(word(data, 4)?);
            let address = |at: usize| {
                let bytes = <[u8; 16]>::try_from(data.get(at..at + 16)?).ok()?;
                Some(IpAddr::from(bytes))
            };
            // The packet rules hold nothing with extension headers.
            Some(Parts {
                client: address(8)?,
                server: address(24)?,
                protocol: i32::from(*data.get(6)?),
                body: data.get(40..total)?,
            })
        }
        _ => None,
    }
}

/// The echo identifier takes the place of the client's port.
pub(super) fn parse(data: &[u8]) -> Option<Packet<'_>> {
    let Parts {
        client,
        server,
        protocol,
        body,
    } = split(data)?;
    let (echo, request) = match client {
        IpAddr::V4(_) => (libc::IPPROTO_ICMP, 8),
        IpAddr::V6(_) => (libc::IPPROTO_ICMPV6, 128),
    };
    if protocol == libc::IPPROTO_TCP {
        return Some(Packet::Open {
            flow: Flow {
                client: SocketAddr::new(client, word(body, 0)?),
                server: SocketAddr::new(server, word(body, 2)?),
            },
            sequence: u32::from_be_bytes(body.get(4..8)?.try_into().ok()?),
        });
    }
    (protocol == echo && body.len() >= 8 && body[0] == request).then(|| Packet::Echo {
        flow: Flow {
            client: SocketAddr::new(client, u16::from_be_bytes([body[4], body[5]])),
            server: SocketAddr::new(server, 0),
        },
        body,
    })
}

/// Only addresses that name one other machine can leave a bridge.
pub(crate) fn reachable(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => routable(address),
        // An embedded IPv4 address could name the host's loopback.
        IpAddr::V6(address) => {
            !(address.is_loopback()
                || address.is_unspecified()
                || address.is_multicast()
                || address.is_unicast_link_local()
                || address.to_ipv4().is_some())
        }
    }
}

/// In particular, connecting to 0.0.0.0 would reach the host's own loopback.
pub(crate) fn routable(address: Ipv4Addr) -> bool {
    !(address.octets()[0] == 0
        || address.is_loopback()
        || address.is_multicast()
        || address.octets()[0] >= 240)
}

fn checksum(parts: &[&[u8]]) -> [u8; 2] {
    let mut sum = 0u32;
    for part in parts {
        for pair in part.chunks(2) {
            sum += u32::from(pair[0]) << 8 | u32::from(*pair.get(1).unwrap_or(&0));
        }
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    (!(sum as u16)).to_be_bytes()
}

fn octets(address: &IpAddr) -> Vec<u8> {
    match address {
        IpAddr::V4(address) => address.octets().to_vec(),
        IpAddr::V6(address) => address.octets().to_vec(),
    }
}

fn header(from: IpAddr, to: IpAddr, protocol: i32, body: usize) -> Vec<u8> {
    let mut out = match (from, to) {
        (IpAddr::V4(_), _) => {
            let mut out = vec![0x45, 0, 0, 0, 0, 0, 0, 0, 64, protocol as u8, 0, 0];
            out[2..4].copy_from_slice(&((20 + body) as u16).to_be_bytes());
            out
        }
        (IpAddr::V6(_), _) => {
            let mut out = vec![0x60, 0, 0, 0, 0, 0, protocol as u8, 64];
            out[4..6].copy_from_slice(&(body as u16).to_be_bytes());
            out
        }
    };
    out.extend(octets(&from));
    out.extend(octets(&to));
    if from.is_ipv4() {
        let sum = checksum(&[&out]);
        out[10..12].copy_from_slice(&sum);
    }
    out
}

/// Both addresses, the protocol and the length, which checksums cover.
fn pseudo(from: &IpAddr, to: &IpAddr, protocol: i32, len: usize) -> Vec<u8> {
    let mut out = [octets(from), octets(to)].concat();
    out.extend((len as u32).to_be_bytes());
    out.extend([0, 0, 0, protocol as u8]);
    out
}

/// Answer a connection request as a closed port on the server would.
pub(super) fn refusal(flow: &Flow, sequence: u32) -> Vec<u8> {
    let mut tcp = [0; 20];
    tcp[..2].copy_from_slice(&flow.server.port().to_be_bytes());
    tcp[2..4].copy_from_slice(&flow.client.port().to_be_bytes());
    tcp[8..12].copy_from_slice(&sequence.wrapping_add(1).to_be_bytes());
    tcp[12] = 5 << 4;
    tcp[13] = 0x14; // RST, ACK
    let (from, to) = (flow.server.ip(), flow.client.ip());
    let sum = checksum(&[&pseudo(&from, &to, libc::IPPROTO_TCP, tcp.len()), &tcp]);
    tcp[16..18].copy_from_slice(&sum);
    let mut out = header(from, to, libc::IPPROTO_TCP, tcp.len());
    out.extend(tcp);
    out
}

fn icmp(from: IpAddr, to: IpAddr, mut body: Vec<u8>) -> Vec<u8> {
    body[2..4].fill(0);
    let (protocol, sum) = match from {
        IpAddr::V4(_) => (libc::IPPROTO_ICMP, checksum(&[&body])),
        IpAddr::V6(_) => {
            let protocol = libc::IPPROTO_ICMPV6;
            let pseudo = pseudo(&from, &to, protocol, body.len());
            (protocol, checksum(&[&pseudo, &body]))
        }
    };
    body[2..4].copy_from_slice(&sum);
    let mut out = header(from, to, protocol, body.len());
    out.extend(body);
    out
}

/// Why a server could not be reached.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Failure {
    Network,
    Host,
    Port,
    Prohibited,
}

/// Report that the request behind a flow failed.
pub(super) fn unreachable(
    gateway: IpAddr,
    flow: &Flow,
    protocol: i32,
    failure: Failure,
) -> Vec<u8> {
    let (client, server) = (flow.client, flow.server);
    let (kind, code) = match (client.ip(), failure) {
        (IpAddr::V4(_), Failure::Network) => (3, 0),
        (IpAddr::V4(_), Failure::Host) => (3, 1),
        (IpAddr::V4(_), Failure::Port) => (3, 3),
        (IpAddr::V4(_), Failure::Prohibited) => (3, 13),
        (IpAddr::V6(_), Failure::Network) => (1, 0),
        (IpAddr::V6(_), Failure::Prohibited) => (1, 1),
        (IpAddr::V6(_), Failure::Host) => (1, 3),
        (IpAddr::V6(_), Failure::Port) => (1, 4),
    };
    // The kernel finds the failed socket through the original addresses.
    let mut body = vec![kind, code, 0, 0, 0, 0, 0, 0];
    body.extend(header(client.ip(), server.ip(), protocol, 8));
    body.extend(client.port().to_be_bytes());
    body.extend(server.port().to_be_bytes());
    body.extend([0, 8, 0, 0]);
    let from = match failure {
        Failure::Port => server.ip(),
        _ => gateway,
    };
    icmp(from, client.ip(), body)
}

/// Pass on an echo reply with the client's own identifier.
pub(super) fn echo_reply(flow: &Flow, reply: &[u8]) -> Option<Vec<u8>> {
    let kind = if flow.server.is_ipv4() { 0 } else { 129 };
    if reply.len() < 8 || reply[0] != kind {
        return None;
    }
    let mut body = reply.to_vec();
    body[4..6].copy_from_slice(&flow.client.port().to_be_bytes());
    Some(icmp(flow.server.ip(), flow.client.ip(), body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(client: &str, server: &str) -> Flow {
        Flow {
            client: client.parse().unwrap(),
            server: server.parse().unwrap(),
        }
    }

    fn v4() -> Flow {
        flow("10.0.2.32:40000", "192.0.2.1:80")
    }

    fn v6() -> Flow {
        flow("[fd00::2]:40000", "[2001:db8::1]:80")
    }

    /// Check all checksums of a built packet and return what follows its
    /// IP header.
    fn verified(packet: &[u8]) -> &[u8] {
        let parts = split(packet).unwrap();
        if parts.client.is_ipv4() {
            assert_eq!(checksum(&[&packet[..20]]), [0, 0]);
        }
        let covered = match parts.protocol {
            libc::IPPROTO_ICMP => Vec::new(),
            protocol => pseudo(&parts.client, &parts.server, protocol, parts.body.len()),
        };
        assert_eq!(checksum(&[&covered, parts.body]), [0, 0]);
        parts.body
    }

    #[test]
    fn built_packets_parse_and_have_valid_checksums() {
        for (own, gateway) in [(v4(), "10.0.2.1"), (v6(), "fd00::1")] {
            let gateway = gateway.parse().unwrap();
            let reset = refusal(&own, u32::MAX);
            let Some(Packet::Open { flow, .. }) = parse(&reset) else {
                panic!("expected TCP");
            };
            assert_eq!((flow.client, flow.server), (own.server, own.client));
            assert_eq!(verified(&reset)[8..12], [0; 4]);
            let error = unreachable(gateway, &own, libc::IPPROTO_UDP, Failure::Host);
            verified(&error);
            assert_eq!(split(&error).unwrap().client, gateway);
            let error = unreachable(gateway, &own, libc::IPPROTO_UDP, Failure::Port);
            assert_eq!(split(&error).unwrap().client, own.server.ip());
            let kind = if own.server.is_ipv4() { 0 } else { 129 };
            let echo = echo_reply(&own, &[kind, 0, 1, 1, 9, 9, 0, 1, b'x']).unwrap();
            assert_eq!(verified(&echo)[4..6], 40000u16.to_be_bytes());
            assert!(echo_reply(&own, &[8; 8]).is_none());
        }
    }

    #[test]
    fn truncated_or_foreign_packets_are_ignored() {
        for flow in [v4(), v6()] {
            let good = refusal(&flow, 1);
            for end in 0..good.len() {
                assert!(parse(&good[..end]).is_none(), "{end}");
            }
            let protocol = if flow.client.is_ipv4() { 9 } else { 6 };
            for (at, value) in [(0, 0x55), (0, 0x41), (protocol, 17)] {
                let mut bad = good.clone();
                bad[at] = value;
                assert!(parse(&bad).is_none());
            }
        }
    }

    #[test]
    fn only_unicast_addresses_outside_this_host_are_routable() {
        for bad in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:192.0.2.1",
            "::127.0.0.1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!reachable(bad.parse().unwrap()), "{bad}");
        }
        for good in [
            "1.1.1.1",
            "192.168.1.1",
            "169.254.1.1",
            "2606:4700::1",
            "fd12::1",
        ] {
            assert!(reachable(good.parse().unwrap()), "{good}");
        }
    }
}
