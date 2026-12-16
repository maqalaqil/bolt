//! The few rtnetlink and nfnetlink requests that private bridges need. All of
//! them act on the network namespace in which the socket was opened.
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::CString,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

/// The project bridge is the first device after loopback in its namespace.
pub(super) const BRIDGE_INDEX: u32 = 2;

const REQUEST: u16 = 1;
const ACK: u16 = 4;
const CREATE: u16 = 0x400;
const EXCLUSIVE: u16 = 0x200;
const APPEND: u16 = 0x800;
const NESTED: u16 = 0x8000;

/// Netlink messages, padded and ready to send as one datagram.
pub(super) struct Batch {
    bytes: Vec<u8>,
    start: usize,
    acks: u32,
    sequence: u32,
}

impl Batch {
    pub(super) fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(1024),
            start: 0,
            acks: 0,
            sequence: 0,
        }
    }

    pub(super) fn message(&mut self, kind: u16, flags: u16, header: &[u8]) {
        self.start = self.bytes.len();
        self.sequence += 1;
        self.acks += u32::from(flags & ACK != 0);
        self.bytes.extend([0; 4]);
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend((flags | REQUEST).to_ne_bytes());
        self.bytes.extend(self.sequence.to_ne_bytes());
        self.bytes.extend([0; 4]);
        self.bytes.extend(header);
        self.finish();
    }

    // Keep the current message's length right after every addition.
    fn finish(&mut self) {
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let len = (self.bytes.len() - self.start) as u32;
        self.bytes[self.start..self.start + 4].copy_from_slice(&len.to_ne_bytes());
    }

    pub(super) fn attribute(&mut self, kind: u16, value: &[u8]) {
        self.bytes.extend((value.len() as u16 + 4).to_ne_bytes());
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend(value);
        self.finish();
    }

    fn text(&mut self, kind: u16, value: &str) {
        self.attribute(kind, &[value.as_bytes(), b"\0"].concat());
    }

    fn nest(&mut self, kind: u16, fill: impl FnOnce(&mut Self)) {
        let at = self.bytes.len();
        self.bytes.extend([0; 2]);
        self.bytes.extend((kind | NESTED).to_ne_bytes());
        fill(self);
        let len = (self.bytes.len() - at) as u16;
        self.bytes[at..at + 2].copy_from_slice(&len.to_ne_bytes());
        self.finish();
    }
}

pub(super) struct Socket(OwnedFd);

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

impl Socket {
    pub(super) fn open(protocol: i32) -> io::Result<Self> {
        // SAFETY: socket returns a new descriptor on success.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub(super) fn send(&self, batch: &Batch) -> io::Result<()> {
        // SAFETY: the live buffer is passed with its exact length. An
        // unconnected netlink socket addresses the kernel.
        let sent = unsafe {
            libc::send(
                self.as_raw_fd(),
                batch.bytes.as_ptr().cast(),
                batch.bytes.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send a batch and wait for every requested acknowledgement.
    pub(super) fn run(&self, batch: &Batch) -> io::Result<()> {
        self.send(batch)?;
        let mut left = batch.acks;
        let mut buffer = [0u8; 8192];
        while left > 0 {
            // SAFETY: the kernel writes at most the stated length.
            let size = unsafe {
                libc::recv(
                    self.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if size < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            for (kind, body) in messages(&buffer[..size as usize]) {
                if kind != libc::NLMSG_ERROR as u16 || body.len() < 4 {
                    continue;
                }
                let code = i32::from_ne_bytes(body[..4].try_into().unwrap());
                if code != 0 {
                    return Err(io::Error::from_raw_os_error(-code));
                }
                left -= 1;
            }
        }
        Ok(())
    }
}

/// Split a received datagram into message types and bodies.
pub(super) fn messages(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u32::from_ne_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(4..6)?.try_into().ok()?);
        let body = data.get(16..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

/// Split a message body, after its fixed header, into attributes.
pub(super) fn attributes(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(2..4)?.try_into().ok()?) & 0x3fff;
        let body = data.get(4..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

// struct ifinfomsg
fn link(index: u32, up: Option<bool>) -> [u8; 16] {
    let mut header = [0; 16];
    let flag = libc::IFF_UP as u32;
    header[4..8].copy_from_slice(&index.to_ne_bytes());
    if let Some(up) = up {
        header[8..12].copy_from_slice(&(if up { flag } else { 0 }).to_ne_bytes());
        header[12..16].copy_from_slice(&flag.to_ne_bytes());
    }
    header
}

const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_INFO_SLAVE_KIND: u16 = 4;
const IFLA_INFO_SLAVE_DATA: u16 = 5;
const IFLA_BRPORT_ISOLATED: u16 = 33;
const VETH_INFO_PEER: u16 = 1;

/// The container's end of a cable.
pub(super) struct Peer<'a> {
    pub(super) pid: libc::pid_t,
    pub(super) device: &'a str,
    pub(super) mac: [u8; 6],
}

/// Routes that a namespace needs besides its connected subnet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    /// Nothing outside the subnet is reachable.
    Subnet,
    /// Leave through this address.
    Via(IpAddr),
    /// Deliver every other destination to this namespace's own sockets.
    Local,
}

/// The kernel's number and form of an address.
fn raw(address: IpAddr) -> (u8, Vec<u8>) {
    match address {
        IpAddr::V4(address) => (libc::AF_INET as u8, address.octets().to_vec()),
        IpAddr::V6(address) => (libc::AF_INET6 as u8, address.octets().to_vec()),
    }
}

impl Batch {
    fn size(&mut self, mtu: Option<u32>) {
        if let Some(mtu) = mtu {
            self.attribute(libc::IFLA_MTU, &mtu.to_ne_bytes());
        }
    }

    pub(super) fn bridge(&mut self, name: &str, mac: [u8; 6], mtu: Option<u32>) {
        let flags = CREATE | EXCLUSIVE | ACK;
        self.message(libc::RTM_NEWLINK, flags, &link(BRIDGE_INDEX, Some(true)));
        self.text(libc::IFLA_IFNAME, name);
        self.attribute(libc::IFLA_ADDRESS, &mac);
        self.size(mtu);
        self.nest(libc::IFLA_LINKINFO, |b| b.text(IFLA_INFO_KIND, "bridge"));
    }

    /// Create one end on the bridge and the other in the peer's namespace.
    pub(super) fn cable(&mut self, name: &str, peer: &Peer, mtu: Option<u32>) {
        self.message(
            libc::RTM_NEWLINK,
            CREATE | EXCLUSIVE | ACK,
            &link(0, Some(true)),
        );
        self.text(libc::IFLA_IFNAME, name);
        self.attribute(libc::IFLA_MASTER, &BRIDGE_INDEX.to_ne_bytes());
        self.size(mtu);
        self.nest(libc::IFLA_LINKINFO, |b| {
            b.text(IFLA_INFO_KIND, "veth");
            b.nest(IFLA_INFO_DATA, |b| {
                b.nest(VETH_INFO_PEER, |b| {
                    b.bytes.extend(link(0, None));
                    b.text(libc::IFLA_IFNAME, peer.device);
                    b.attribute(libc::IFLA_ADDRESS, &peer.mac);
                    b.size(mtu);
                    b.attribute(libc::IFLA_NET_NS_PID, &peer.pid.to_ne_bytes());
                });
            });
        });
    }

    /// Isolated ports reach the bridge itself but never each other.
    pub(super) fn isolate(&mut self, name: &str) {
        self.message(libc::RTM_NEWLINK, ACK, &link(0, None));
        self.text(libc::IFLA_IFNAME, name);
        self.nest(libc::IFLA_LINKINFO, |b| {
            b.text(IFLA_INFO_SLAVE_KIND, "bridge");
            b.nest(IFLA_INFO_SLAVE_DATA, |b| {
                b.attribute(IFLA_BRPORT_ISOLATED, &[1]);
            });
        });
    }

    pub(super) fn enable(&mut self, index: u32) {
        self.message(libc::RTM_NEWLINK, ACK, &link(index, Some(true)));
    }

    pub(super) fn address(&mut self, index: u32, address: Ipv4Addr, prefix: u8) {
        // struct ifaddrmsg
        let mut header = [libc::AF_INET as u8, prefix, 0, 0, 0, 0, 0, 0];
        header[4..].copy_from_slice(&index.to_ne_bytes());
        self.message(libc::RTM_NEWADDR, CREATE | EXCLUSIVE | ACK, &header);
        self.attribute(libc::IFA_LOCAL, &address.octets());
        self.attribute(libc::IFA_ADDRESS, &address.octets());
        let broadcast = u32::from(address) | u32::MAX.checked_shr(prefix.into()).unwrap_or(0);
        self.attribute(libc::IFA_BROADCAST, &broadcast.to_be_bytes());
    }

    /// Skip the test for duplicates, which would delay the first connection.
    pub(super) fn address6(&mut self, index: u32, address: Ipv6Addr, prefix: u8) {
        let flags = libc::IFA_F_NODAD as u8;
        let mut header = [libc::AF_INET6 as u8, prefix, flags, 0, 0, 0, 0, 0];
        header[4..].copy_from_slice(&index.to_ne_bytes());
        self.message(libc::RTM_NEWADDR, CREATE | EXCLUSIVE | ACK, &header);
        self.attribute(libc::IFA_LOCAL, &address.octets());
        self.attribute(libc::IFA_ADDRESS, &address.octets());
    }

    /// Remove a device and, for a cable, its other end.
    pub(super) fn remove(&mut self, index: u32) {
        self.message(libc::RTM_DELLINK, ACK, &link(index, None));
    }

    pub(super) fn forget_route(&mut self, to: IpAddr, prefix: u8) {
        let ((family, to), scope) = (raw(to), libc::RT_SCOPE_NOWHERE);
        let header = [family, prefix, 0, 0, 254, 0, scope, 0, 0, 0, 0, 0];
        self.message(libc::RTM_DELROUTE, ACK, &header);
        if prefix != 0 {
            self.attribute(libc::RTA_DST, &to);
        }
    }

    /// Reach one address through a neighbor.
    pub(super) fn host_route(&mut self, index: u32, to: Ipv4Addr, via: Ipv4Addr) {
        let (family, scope) = (libc::AF_INET as u8, libc::RT_SCOPE_UNIVERSE);
        let header = [
            family,
            32,
            0,
            0,
            254,
            4,
            scope,
            libc::RTN_UNICAST,
            0,
            0,
            0,
            0,
        ];
        self.message(libc::RTM_NEWROUTE, CREATE | ACK, &header);
        self.attribute(libc::RTA_DST, &to.octets());
        self.attribute(libc::RTA_GATEWAY, &via.octets());
        self.attribute(libc::RTA_OIF, &index.to_ne_bytes());
    }

    /// The family says which addresses a route without a gateway is for.
    pub(super) fn default_route(&mut self, index: u32, family: i32, route: Route) {
        // struct rtmsg: table main, static protocol.
        let (scope, kind) = match route {
            Route::Subnet => return,
            Route::Via(_) => (libc::RT_SCOPE_UNIVERSE, libc::RTN_UNICAST),
            Route::Local => (libc::RT_SCOPE_HOST, libc::RTN_LOCAL),
        };
        let header = [family as u8, 0, 0, 0, 254, 4, scope, kind, 0, 0, 0, 0];
        self.message(libc::RTM_NEWROUTE, CREATE | EXCLUSIVE | ACK, &header);
        if let Route::Via(gateway) = route {
            self.attribute(libc::RTA_GATEWAY, &raw(gateway).1);
        }
        self.attribute(libc::RTA_OIF, &index.to_ne_bytes());
    }
}

/// Apply interface, address and route changes in the current namespace.
pub(super) fn configure(batch: &Batch) -> Result<()> {
    // The kernel refuses an empty request, for example when a container
    // leaves its last network and no route remains to be set.
    if batch.bytes.is_empty() {
        return Ok(());
    }
    Socket::open(libc::NETLINK_ROUTE)
        .and_then(|socket| socket.run(batch))
        .context("configuring the private network")
}

pub(super) fn index(name: &str) -> Result<u32> {
    let index = find(name)?;
    ensure!(index != 0, "missing network device {name:?}");
    Ok(index)
}

/// The index of an interface, or 0 without one of this name.
fn find(name: &str) -> Result<u32> {
    let name = CString::new(name)?;
    // SAFETY: the name stays live and NUL terminated.
    Ok(unsafe { libc::if_nametoindex(name.as_ptr()) })
}

/// Switch an interface off, which silences it at once. The kernel deletes it
/// together with the namespace of its other end. Deleting or renaming it here
/// would make each start wait several milliseconds for the kernel.
fn silence(socket: &Socket, index: u32, rename: bool) -> Result<()> {
    let mut batch = Batch::new();
    batch.message(libc::RTM_NEWLINK, ACK, &link(index, Some(false)));
    if rename {
        batch.message(libc::RTM_NEWLINK, ACK, &link(index, None));
        batch.text(libc::IFLA_IFNAME, &format!("old{index:x}"));
    }
    match socket.run(&batch) {
        // The kernel has deleted it in the meantime.
        Err(error) if error.raw_os_error() != Some(libc::ENODEV) => {
            Err(error).context("switching off a finished container's interface")
        }
        _ => Ok(()),
    }
}

/// Names for interfaces of one address. Usually the first is free.
const NAMES: u32 = 16;

/// Connect a container's network namespace to the bridge. `name` belongs to
/// the container's address. If an interface has it already, the container
/// that had this address has ended, but the kernel has not removed its
/// namespace yet. That interface has the same IP and MAC, would answer for
/// the new one and receive its traffic.
pub(super) fn plug(name: &str, peer: &Peer, mtu: Option<u32>, isolated: bool) -> Result<()> {
    let failed = "connecting the container to its bridge";
    for _ in 0..8 {
        let mut free = None;
        for number in 0..NAMES {
            let name = match number {
                0 => name.to_owned(),
                _ => format!("{name}-{number}"),
            };
            let found = find(&name)?;
            let last = number == NAMES - 1 && free.is_none();
            if found != 0 {
                // A failed request can leave replies, so use a new socket.
                let socket = Socket::open(libc::NETLINK_ROUTE).context(failed)?;
                silence(&socket, found, last)?;
            }
            if found == 0 || last {
                free.get_or_insert(name);
            }
        }
        let socket = Socket::open(libc::NETLINK_ROUTE).context(failed)?;
        let mut batch = Batch::new();
        let name = free.unwrap_or_default();
        batch.cable(&name, peer, mtu);
        if isolated {
            batch.isolate(&name);
        }
        match socket.run(&batch) {
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => (),
            result => return result.context(failed),
        }
    }
    bail!("{failed}: the name {name} stays in use")
}

// nf_tables. Every integer is big endian.
const NFT: u16 = 10 << 8;
const REGISTER: u32 = 1;
const NETWORK: u32 = 1;
const TRANSPORT: u32 = 2;
const PREROUTING: u32 = 0;
const QUEUE: u16 = 3 << 8;

/// struct nfgenmsg. The resource is the number of a queue or subsystem.
fn family(family: i32, resource: u16) -> [u8; 4] {
    let [high, low] = resource.to_be_bytes();
    [family as u8, 0, high, low]
}

/// One condition or action of a packet rule.
pub(super) enum Rule {
    FromBridge(bool),
    To(IpAddr, u8),
    Protocol(u8),
    /// The first packet of a TCP connection.
    Opens,
    /// An ICMP echo request of this family.
    Echo(i32),
    /// Wait in this queue.
    Hold(u16),
    /// Deliver to this local socket and keep both original addresses.
    Divert(SocketAddr),
    Accept,
    Drop,
}

impl Batch {
    fn integer(&mut self, kind: u16, value: u32) {
        self.attribute(kind, &value.to_be_bytes());
    }

    fn expression(&mut self, name: &str, fill: impl FnOnce(&mut Self)) {
        self.nest(1, |b| {
            b.text(1, name);
            b.nest(2, fill);
        });
    }

    fn load(&mut self, base: u32, offset: u32, len: u32) {
        self.expression("payload", |b| {
            for (kind, value) in [(1, REGISTER), (2, base), (3, offset), (4, len)] {
                b.integer(kind, value);
            }
        });
    }

    fn compare(&mut self, equal: bool, value: &[u8]) {
        self.expression("cmp", |b| {
            b.integer(1, REGISTER);
            b.integer(2, u32::from(!equal));
            b.nest(3, |b| b.attribute(1, value));
        });
    }

    fn meta(&mut self, key: u32) {
        self.expression("meta", |b| {
            b.integer(1, REGISTER);
            b.integer(2, key);
        });
    }

    fn mask(&mut self, mask: &[u8]) {
        self.expression("bitwise", |b| {
            b.integer(1, REGISTER);
            b.integer(2, REGISTER);
            b.integer(3, mask.len() as u32);
            b.nest(4, |b| b.attribute(1, mask));
            b.nest(5, |b| b.attribute(1, &vec![0; mask.len()]));
        });
    }

    fn load_value(&mut self, register: u32, value: &[u8]) {
        self.expression("immediate", |b| {
            b.integer(1, register);
            b.nest(2, |b| b.attribute(1, value));
        });
    }

    fn verdict(&mut self, code: u32) {
        self.expression("immediate", |b| {
            b.integer(1, 0);
            b.nest(2, |b| b.nest(2, |b| b.integer(1, code)));
        });
    }

    fn part(&mut self, rule: &Rule) {
        match *rule {
            Rule::FromBridge(expected) => {
                self.meta(4);
                self.compare(expected, &BRIDGE_INDEX.to_ne_bytes());
            }
            Rule::To(subnet, prefix) => {
                // Where the destination is in the header.
                let offset = if subnet.is_ipv4() { 16 } else { 24 };
                let mut value = raw(subnet).1;
                let bits = |index: usize| usize::from(prefix).saturating_sub(index * 8).min(8);
                let mask = |index| !(0xffu16 >> bits(index)) as u8;
                let mask: Vec<u8> = (0..value.len()).map(mask).collect();
                value.iter_mut().zip(&mask).for_each(|(v, m)| *v &= m);
                self.load(NETWORK, offset, value.len() as u32);
                self.mask(&mask);
                self.compare(true, &value);
            }
            Rule::Protocol(protocol) => {
                self.meta(16);
                self.compare(true, &[protocol]);
            }
            Rule::Opens => {
                self.part(&Rule::Protocol(libc::IPPROTO_TCP as u8));
                self.load(TRANSPORT, 13, 1);
                self.mask(&[0x17]);
                self.compare(true, &[2]);
            }
            Rule::Echo(family) => {
                let (protocol, request) = match family {
                    libc::AF_INET => (libc::IPPROTO_ICMP, 8),
                    _ => (libc::IPPROTO_ICMPV6, 128),
                };
                self.part(&Rule::Protocol(protocol as u8));
                self.load(TRANSPORT, 0, 1);
                self.compare(true, &[request]);
            }
            Rule::Hold(queue) => self.expression("queue", |b| {
                b.attribute(1, &queue.to_be_bytes());
                b.attribute(2, &1u16.to_be_bytes());
            }),
            Rule::Divert(socket) => {
                let family = match socket.ip() {
                    IpAddr::V4(ip) => {
                        self.load_value(REGISTER, &ip.octets());
                        libc::AF_INET
                    }
                    IpAddr::V6(ip) => {
                        self.load_value(REGISTER, &ip.octets());
                        libc::AF_INET6
                    }
                };
                self.load_value(REGISTER + 1, &socket.port().to_be_bytes());
                self.expression("tproxy", |b| {
                    b.integer(1, family as u32);
                    b.integer(2, REGISTER);
                    b.integer(3, REGISTER + 1);
                });
                self.verdict(1);
            }
            Rule::Accept => self.verdict(1),
            Rule::Drop => self.verdict(0),
        }
    }

    /// A prerouting chain. Chains with a lower priority number run first.
    fn chain(&mut self, kind: i32, name: &str, priority: i32, rules: &[Vec<Rule>]) {
        self.message(NFT | 3, CREATE | ACK, &family(kind, 0));
        self.text(1, "bolt");
        self.text(3, name);
        self.nest(4, |b| {
            b.integer(1, PREROUTING);
            b.integer(2, priority as u32);
        });
        self.text(7, "filter");
        for rule in rules {
            self.message(NFT | 6, CREATE | APPEND | ACK, &family(kind, 0));
            self.text(1, "bolt");
            self.text(2, name);
            self.nest(4, |b| rule.iter().for_each(|part| b.part(part)));
        }
    }
}

/// Install packet rules for traffic of one family that leaves the bridge's
/// own subnet.
pub(super) fn install_rules(kind: i32, chains: &[(&str, i32, Vec<Vec<Rule>>)]) -> io::Result<()> {
    let mut batch = Batch::new();
    batch.message(16, 0, &family(kind, NFT >> 8));
    batch.message(NFT, CREATE | ACK, &family(kind, 0));
    batch.text(1, "bolt");
    for (name, priority, rules) in chains {
        batch.chain(kind, name, *priority, rules);
    }
    batch.message(17, 0, &family(kind, NFT >> 8));
    Socket::open(libc::NETLINK_NETFILTER)?.run(&batch)
}

/// Packets that the kernel holds until this program decides about them.
pub(super) struct Queue(Socket, u16);

impl AsRawFd for Queue {
    fn as_raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

impl Queue {
    pub(super) fn open(kind: i32, number: u16, length: u32) -> io::Result<Self> {
        let socket = Socket::open(libc::NETLINK_NETFILTER)?;
        let mut batch = Batch::new();
        batch.message(QUEUE | 2, ACK, &family(kind, number));
        let [high, low] = (kind as u16).to_be_bytes();
        batch.attribute(1, &[1, 0, high, low]); // bind
        batch.message(QUEUE | 2, ACK, &family(kind, number));
        let [a, b, c, d] = 0xffffu32.to_be_bytes();
        batch.attribute(2, &[a, b, c, d, 2]); // copy whole packets
        batch.integer(3, length);
        // The queue replies to each message of a datagram separately.
        socket.run(&batch)?;
        Ok(Self(socket, number))
    }

    /// Read one held packet, or None once no more are waiting.
    pub(super) fn next<'a>(&self, buffer: &'a mut [u8]) -> io::Result<Option<(u32, &'a [u8])>> {
        // SAFETY: the kernel writes at most the stated length.
        let size = unsafe {
            libc::recv(
                self.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if size < 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::EAGAIN) => Ok(None),
                // A burst overflowed the socket. Clients send again.
                Some(libc::ENOBUFS | libc::EINTR) => Ok(Some((0, &[]))),
                _ => Err(error),
            };
        }
        let Some((kind, body)) = messages(&buffer[..size as usize]).next() else {
            return Ok(Some((0, &[])));
        };
        if kind != QUEUE {
            return Ok(Some((0, &[])));
        }
        let (mut id, mut packet) = (0, &[][..]);
        for (kind, value) in attributes(body.get(4..).unwrap_or_default()) {
            match kind {
                1 if value.len() >= 4 => {
                    id = u32::from_be_bytes(value[..4].try_into().unwrap());
                }
                10 => packet = value,
                _ => (),
            }
        }
        Ok(Some((id, packet)))
    }

    pub(super) fn decide(&self, id: u32, accept: bool) {
        if id == 0 {
            return;
        }
        let mut batch = Batch::new();
        batch.message(QUEUE | 1, 0, &family(libc::AF_UNSPEC, self.1));
        let mut verdict = [0; 8];
        verdict[..4].copy_from_slice(&u32::from(accept).to_be_bytes());
        verdict[4..].copy_from_slice(&id.to_be_bytes());
        batch.attribute(2, &verdict);
        // A lost verdict has the same effect as a lost packet.
        let _ = self.0.send(&batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_attributes_keep_exact_lengths_and_padding() {
        let mut batch = Batch::new();
        batch.message(9, ACK, &[1, 2, 3, 4]);
        batch.nest(7, |b| {
            b.text(1, "ab");
            b.attribute(2, &[9]);
        });
        batch.message(8, 0, &[]);
        let all: Vec<_> = messages(&batch.bytes).collect();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].0, all[1].0), (9, 8));
        assert_eq!(batch.acks, 1);
        let outer: Vec<_> = attributes(&all[0].1[4..]).collect();
        assert_eq!(outer.len(), 1);
        assert_eq!(outer[0].0, 7);
        let inner: Vec<_> = attributes(outer[0].1).collect();
        assert_eq!(inner, [(1, &b"ab\0"[..]), (2, &[9][..])]);
    }

    #[test]
    fn malformed_datagrams_end_iteration() {
        for bad in [&[][..], &[1; 3], &[255; 20], &[0; 16]] {
            assert_eq!(messages(bad).count(), 0);
        }
        assert_eq!(attributes(&[3, 0, 1, 0]).count(), 0);
        assert_eq!(attributes(&[9, 0, 1, 0, 5]).count(), 0);
    }
}
