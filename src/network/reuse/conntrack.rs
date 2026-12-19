//! Forget the connections that the kernel tracks for an address that a
//! container gave back, so that the next holder of the address inherits none.
use super::dump::table;
use crate::network::netlink::{attributes, Batch, Socket};
use std::{io, net::Ipv4Addr};

const CTNETLINK: u16 = 1 << 8;
const GET: u16 = CTNETLINK | 1;
const DELETE: u16 = CTNETLINK | 2;
const ACK: u16 = 4;
const TUPLE_ORIG: u16 = 1;
const TUPLE_REPLY: u16 = 2;
const TUPLE_IP: u16 = 1;
const V4_SRC: u16 = 1;
const V4_DST: u16 = 2;
const ZONE: u16 = 18;
const NESTED: u16 = 0x8000;
/// struct nfgenmsg for IPv4.
const HEADER: [u8; 4] = [libc::AF_INET as u8, 0, 0, 0];

/// Delete every tracked connection of the calling thread's network
/// namespace that `address` takes part in. Returns how many went. Without
/// connection tracking in the kernel or the namespace, nothing is tracked.
pub(crate) fn forget(address: Ipv4Addr) -> io::Result<usize> {
    let entries = table(libc::NETLINK_NETFILTER, GET, &HEADER)?;
    let mut doomed = Vec::new();
    for (_, body) in &entries {
        let found: Vec<(u16, &[u8])> = attributes(body.get(4..).unwrap_or_default()).collect();
        let takes_part = found
            .iter()
            .filter(|(kind, _)| matches!(*kind, TUPLE_ORIG | TUPLE_REPLY))
            .any(|(_, tuple)| holds(tuple, address));
        if !takes_part {
            continue;
        }
        let original = found.iter().find(|(kind, _)| *kind == TUPLE_ORIG);
        let zone = found.iter().find(|(kind, _)| *kind == ZONE);
        if let Some((_, original)) = original {
            doomed.push((original.to_vec(), zone.map(|(_, zone)| zone.to_vec())));
        }
    }
    let mut gone = 0;
    for (original, zone) in doomed {
        let mut batch = Batch::new();
        batch.message(DELETE, ACK, &HEADER);
        batch.attribute(TUPLE_ORIG | NESTED, &original);
        if let Some(zone) = zone {
            batch.attribute(ZONE, &zone);
        }
        match Socket::open(libc::NETLINK_NETFILTER)?.run(&batch) {
            Ok(()) => gone += 1,
            // It expired meanwhile.
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(gone)
}

/// Whether a tuple has `address` as its source or destination.
fn holds(tuple: &[u8], address: Ipv4Addr) -> bool {
    attributes(tuple)
        .filter(|(kind, _)| *kind == TUPLE_IP)
        .flat_map(|(_, ip)| attributes(ip))
        .any(|(kind, value)| matches!(kind, V4_SRC | V4_DST) && value == address.octets())
}
