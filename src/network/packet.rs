//! Parse the packets a gateway holds and build the few replies that have to
//! come from an outside address.
use std::net::{Ipv4Addr, SocketAddrV4};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Flow {
    pub(super) client: SocketAddrV4,
    pub(super) server: SocketAddrV4,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Packet<'a> {
    Open { flow: Flow, sequence: u32 },
    Echo { flow: Flow, body: &'a [u8] },
}

fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// The echo identifier takes the place of the client's port.
pub(super) fn parse(data: &[u8]) -> Option<Packet<'_>> {
    let header = usize::from(data.first()? & 15) * 4;
    let total = usize::from(word(data, 2)?);
    if data[0] >> 4 != 4 || header < 20 || total < header {
        return None;
    }
    let address = |at: usize| -> Option<Ipv4Addr> {
        Some(Ipv4Addr::from(
            <[u8; 4]>::try_from(data.get(at..at + 4)?).ok()?,
        ))
    };
    let (client, server) = (address(12)?, address(16)?);
    let body = data.get(header..total)?;
    match i32::from(*data.get(9)?) {
        libc::IPPROTO_TCP => Some(Packet::Open {
            flow: Flow {
                client: SocketAddrV4::new(client, word(body, 0)?),
                server: SocketAddrV4::new(server, word(body, 2)?),
            },
            sequence: u32::from_be_bytes(body.get(4..8)?.try_into().ok()?),
        }),
        libc::IPPROTO_ICMP if body.len() >= 8 && body[0] == 8 => Some(Packet::Echo {
            flow: Flow {
                client: SocketAddrV4::new(client, word(body, 4)?),
                server: SocketAddrV4::new(server, 0),
            },
            body,
        }),
        _ => None,
    }
}

/// Only addresses that name one other machine can leave a bridge. In
/// particular, connecting to 0.0.0.0 would reach the host's own loopback.
pub(super) fn routable(address: Ipv4Addr) -> bool {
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

fn header(from: Ipv4Addr, to: Ipv4Addr, protocol: i32, body: usize) -> Vec<u8> {
    let mut out = vec![0; 20];
    out[0] = 0x45;
    out[2..4].copy_from_slice(&((20 + body) as u16).to_be_bytes());
    out[8] = 64;
    out[9] = protocol as u8;
    out[12..16].copy_from_slice(&from.octets());
    out[16..20].copy_from_slice(&to.octets());
    let sum = checksum(&[&out]);
    out[10..12].copy_from_slice(&sum);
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
    let pseudo = [0, libc::IPPROTO_TCP as u8, 0, 20];
    let sum = checksum(&[&from.octets(), &to.octets(), &pseudo, &tcp]);
    tcp[16..18].copy_from_slice(&sum);
    let mut out = header(*from, *to, libc::IPPROTO_TCP, tcp.len());
    out.extend(tcp);
    out
}

fn icmp(from: Ipv4Addr, to: Ipv4Addr, mut body: Vec<u8>) -> Vec<u8> {
    body[2..4].fill(0);
    let sum = checksum(&[&body]);
    body[2..4].copy_from_slice(&sum);
    let mut out = header(from, to, libc::IPPROTO_ICMP, body.len());
    out.extend(body);
    out
}

/// Report that the request behind a flow failed with this ICMP code.
pub(super) fn unreachable(gateway: Ipv4Addr, flow: &Flow, protocol: i32, code: u8) -> Vec<u8> {
    let (client, server) = (flow.client, flow.server);
    // The kernel finds the failed socket through the original addresses.
    let mut body = vec![3, code, 0, 0, 0, 0, 0, 0];
    body.extend(header(*client.ip(), *server.ip(), protocol, 8));
    body.extend(client.port().to_be_bytes());
    body.extend(server.port().to_be_bytes());
    body.extend([0, 8, 0, 0]);
    let from = if code == 3 { *server.ip() } else { gateway };
    icmp(from, *client.ip(), body)
}

/// Pass on an echo reply with the client's own identifier.
pub(super) fn echo_reply(flow: &Flow, reply: &[u8]) -> Option<Vec<u8>> {
    if reply.len() < 8 || reply[0] != 0 {
        return None;
    }
    let mut body = reply.to_vec();
    body[4..6].copy_from_slice(&flow.client.port().to_be_bytes());
    Some(icmp(*flow.server.ip(), *flow.client.ip(), body))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: Flow = Flow {
        client: SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 32), 40000),
        server: SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 80),
    };

    #[test]
    fn built_packets_parse_and_have_valid_checksums() {
        let reset = refusal(&FLOW, u32::MAX);
        let Some(Packet::Open { flow, .. }) = parse(&reset) else {
            panic!("expected TCP");
        };
        assert_eq!((flow.client, flow.server), (FLOW.server, FLOW.client));
        assert_eq!(reset[28..32], [0; 4]);
        assert_eq!(checksum(&[&reset[..20]]), [0, 0]);
        let pseudo = [0, 6, 0, 20];
        assert_eq!(checksum(&[&reset[12..20], &pseudo, &reset[20..]]), [0, 0]);
        let error = unreachable(Ipv4Addr::new(10, 0, 2, 1), &FLOW, libc::IPPROTO_UDP, 1);
        assert_eq!(checksum(&[&error[20..]]), [0, 0]);
        assert_eq!(error[12..16], [10, 0, 2, 1]);
        let echo = echo_reply(&FLOW, &[0, 0, 1, 1, 9, 9, 0, 1, b'x']).unwrap();
        assert_eq!(checksum(&[&echo[20..]]), [0, 0]);
        assert_eq!(echo[24..26], 40000u16.to_be_bytes());
        assert!(echo_reply(&FLOW, &[8; 8]).is_none());
    }

    #[test]
    fn truncated_or_foreign_packets_are_ignored() {
        let good = refusal(&FLOW, 1);
        for end in 0..good.len() {
            assert!(parse(&good[..end]).is_none(), "{end}");
        }
        for (at, value) in [(0, 0x65), (0, 0x41), (9, 17), (3, 10)] {
            let mut bad = good.clone();
            bad[at] = value;
            assert!(parse(&bad).is_none());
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
        ] {
            assert!(!routable(bad.parse().unwrap()), "{bad}");
        }
        for good in ["1.1.1.1", "192.168.1.1", "169.254.1.1"] {
            assert!(routable(good.parse().unwrap()), "{good}");
        }
    }
}
