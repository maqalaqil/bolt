//! Give a private bridge access to other machines without a packet-level
//! helper. The kernel delivers traffic for outside addresses to sockets in
//! the project's own namespace. This thread pairs each of them with a socket
//! in the host's namespace.
//!
//! A container's TCP request is held until the host's connection attempt has
//! finished. The container therefore sees the same success, refusal or
//! timeout as a program on the host.
use super::{
    address::{self, check, connect, Raw},
    bridge::RESOLVER,
    host::{self, Host},
    netlink::{self, Queue, Rule},
    packet::{self, Failure, Flow, Packet},
    stream::{self, reset, set, watch, Relay},
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    os::fd::{AsRawFd, OwnedFd},
    thread,
    time::{Duration, Instant},
};

const HELD: u32 = 4096;
const ATTEMPTS: usize = 4096;
const CONVERSATIONS: usize = 4096;
const DATAGRAM: usize = 65535;
/// Unclaimed connections end when the container gave up in the meantime.
const CLAIM: Duration = Duration::from_secs(10);
const UNANSWERED: Duration = Duration::from_secs(30);
const ANSWERED: Duration = Duration::from_secs(180);

const QUEUE: u64 = 0;
const STREAMS: u64 = 1;
const DATAGRAMS: u64 = 2;
const FIRST: u64 = 4;

fn family(address: IpAddr) -> i32 {
    match address {
        IpAddr::V4(_) => libc::AF_INET,
        IpAddr::V6(_) => libc::AF_INET6,
    }
}

/// A socket in this namespace that may use any address as its own. Without
/// a port, the kernel chooses one when the socket connects. A socket on the
/// loopback never connects, so it gets its port at once.
pub(super) fn transparent(kind: i32, address: SocketAddr) -> io::Result<OwnedFd> {
    let socket = address::socket(family(address.ip()), kind, 0)?;
    if address.is_ipv4() {
        set(&socket, libc::SOL_IP, libc::IP_TRANSPARENT, 1)?;
    } else {
        set(&socket, libc::SOL_IPV6, libc::IPV6_TRANSPARENT, 1)?;
        set(&socket, libc::SOL_IPV6, libc::IPV6_V6ONLY, 1)?;
    }
    set(&socket, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    if address.port() == 0 && !address.ip().is_loopback() && address.is_ipv4() {
        set(&socket, libc::SOL_IP, libc::IP_BIND_ADDRESS_NO_PORT, 1)?;
    }
    address::bind(&socket, address)?;
    Ok(socket)
}

/// A socket that connects to a closed port of this machine can get that same
/// port as its own and then be connected to itself.
fn refuse_itself(socket: &OwnedFd) -> io::Result<()> {
    if address::local(socket)? == address::peer(socket)? {
        return Err(io::Error::from_raw_os_error(libc::ECONNREFUSED));
    }
    Ok(())
}

struct Attempt {
    flow: Flow,
    sequence: u32,
    packet: u32,
    socket: OwnedFd,
}

/// One UDP or ping exchange. Pings have no socket inside the project.
struct Conversation {
    flow: Flow,
    outside: OwnedFd,
    inside: Option<OwnedFd>,
    used: Instant,
    answered: bool,
}

impl Conversation {
    fn expired(&self, now: Instant) -> bool {
        let limit = if self.answered { ANSWERED } else { UNANSWERED };
        now.duration_since(self.used) > limit
    }
}

/// Serves one address family.
pub(super) struct Gateway {
    address: IpAddr,
    host: Host,
    relay: Relay,
    poll: OwnedFd,
    queue: Queue,
    streams: OwnedFd,
    datagrams: OwnedFd,
    raw: OwnedFd,
    next: u64,
    attempts: HashMap<u64, Attempt>,
    opening: HashMap<Flow, u64>,
    ready: HashMap<Flow, (OwnedFd, Instant)>,
    conversations: HashMap<u64, Conversation>,
    tokens: HashMap<(Flow, bool), u64>,
    buffer: Vec<u8>,
}

impl Gateway {
    /// Prepare everything in the project's namespace, then serve in a thread.
    /// With `door`, the bridge's address leads to services of the host.
    pub(super) fn start(
        (address, prefix): (IpAddr, u8),
        door: bool,
        host: Host,
        relay: Relay,
    ) -> Result<()> {
        let family = family(address);
        // Only diverted traffic arrives here. Containers cannot address the
        // loopback of this namespace themselves.
        let (private, number): (IpAddr, u16) = match address {
            IpAddr::V4(_) => (Ipv4Addr::LOCALHOST.into(), 0),
            IpAddr::V6(_) => (Ipv6Addr::LOCALHOST.into(), 1),
        };
        let private = SocketAddr::new(private, 0);
        let streams = transparent(libc::SOCK_STREAM, private)?;
        // SAFETY: a bound stream socket.
        check(unsafe { libc::listen(streams.as_raw_fd(), 4096) })?;
        let datagrams = transparent(libc::SOCK_DGRAM, private)?;
        if address.is_ipv4() {
            set(&datagrams, libc::SOL_IP, libc::IP_RECVORIGDSTADDR, 1)?;
        } else {
            set(&datagrams, libc::SOL_IPV6, libc::IPV6_RECVORIGDSTADDR, 1)?;
        }
        let raw = address::socket(family, libc::SOCK_RAW, libc::IPPROTO_RAW)?;
        let queue = Queue::open(family, number, HELD).context(MODULES)?;
        // Traffic that stays on the bridge, besides the resolver's. IPv6 finds
        // neighbors through the last two.
        let inside = match address {
            IpAddr::V4(_) => vec![(address, prefix), (RESOLVER.into(), 32)],
            IpAddr::V6(_) => vec![
                (address, prefix),
                (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0).into(), 10),
                (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0).into(), 8),
            ],
        };
        let inside = || {
            let stay = |(to, prefix): &(IpAddr, u8)| vec![Rule::To(*to, *prefix), Rule::Accept];
            inside.iter().map(stay)
        };
        let gateway = || Rule::To(address, 32);
        let tcp = || Rule::Protocol(libc::IPPROTO_TCP as u8);
        let udp = || Rule::Protocol(libc::IPPROTO_UDP as u8);
        let stream = address::local(&streams)?;
        let datagram = address::local(&datagrams)?;
        let mut hold = vec![vec![Rule::FromBridge(false), Rule::Accept]];
        let mut divert = vec![vec![Rule::FromBridge(false), Rule::Accept]];
        if door {
            hold.push(vec![gateway(), Rule::Opens, Rule::Hold(number)]);
            divert.push(vec![gateway(), Rule::Opens, Rule::Divert(stream)]);
            divert.push(vec![gateway(), udp(), Rule::Divert(datagram)]);
        }
        hold.extend(inside());
        hold.extend([
            vec![Rule::Opens, Rule::Hold(number)],
            vec![Rule::Echo(family), Rule::Hold(number)],
        ]);
        divert.extend(inside());
        divert.extend([
            vec![Rule::Opens, Rule::Divert(stream)],
            vec![tcp(), Rule::Accept],
            vec![udp(), Rule::Divert(datagram)],
            vec![Rule::Drop],
        ]);
        netlink::install_rules(family, &[("hold", -160, hold), ("divert", -150, divert)])
            .context(MODULES)?;
        let poll = stream::poller()?;
        for (fd, token) in [
            (queue.as_raw_fd(), QUEUE),
            (streams.as_raw_fd(), STREAMS),
            (datagrams.as_raw_fd(), DATAGRAMS),
        ] {
            watch(&poll, fd, token, libc::EPOLLIN)?;
        }
        let mut gateway = Self {
            address,
            host,
            relay,
            poll,
            queue,
            streams,
            datagrams,
            raw,
            next: FIRST,
            attempts: HashMap::new(),
            opening: HashMap::new(),
            ready: HashMap::new(),
            conversations: HashMap::new(),
            tokens: HashMap::new(),
            buffer: vec![0; DATAGRAM + 512],
        };
        thread::Builder::new()
            .spawn(move || {
                let error = gateway.serve().expect_err("a gateway never finishes");
                eprintln!("bolt: outbound network: {error}");
                std::process::exit(125);
            })
            .context("starting the outbound network")?;
        Ok(())
    }

    /// Where the host has to connect for a container's destination. The
    /// bridge's own address stands for the host. Its loopback stays private.
    fn destination(&self, server: SocketAddr) -> io::Result<SocketAddr> {
        if server.ip() != self.address || server.is_ipv6() {
            return Ok(server);
        }
        let ip = self.host.address()?;
        Ok(SocketAddrV4::new(ip, server.port()).into())
    }

    fn token(&mut self) -> u64 {
        // The low bit separates the two sockets of one conversation.
        self.next += 2;
        self.next
    }

    fn serve(&mut self) -> io::Result<()> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 128];
        let mut swept = Instant::now();
        let mut eager = false;
        loop {
            let idle = self.ready.is_empty() && self.conversations.is_empty();
            let timeout = if idle { -1 } else { 2000 };
            let count = stream::attend(&self.poll, &mut events, &mut eager, timeout)?;
            for event in &events[..count] {
                // The structure is packed on x86-64, so copy its field.
                let token = event.u64;
                match token {
                    QUEUE => self.held()?,
                    STREAMS => self.accept()?,
                    DATAGRAMS => self.datagrams()?,
                    token if self.attempts.contains_key(&token) => self.connected(token),
                    token => self.exchange(token),
                }
            }
            let now = Instant::now();
            if now.duration_since(swept) > Duration::from_secs(2) {
                swept = now;
                self.ready
                    .retain(|_, (_, since)| now.duration_since(*since) < CLAIM);
                let expired: Vec<u64> = self
                    .conversations
                    .iter()
                    .filter(|(_, c)| c.expired(now))
                    .map(|(token, _)| *token)
                    .collect();
                for token in expired {
                    self.forget(token);
                }
            }
        }
    }

    fn inject(&self, packet: &[u8], to: IpAddr) {
        let to = Raw::new(SocketAddr::new(to, 0));
        // SAFETY: a complete IP packet and a live address. Losing it has
        // the same effect as losing it on a real network.
        unsafe {
            libc::sendto(
                self.raw.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_DONTWAIT,
                to.as_ptr(),
                to.size(),
            );
        }
    }

    fn held(&mut self) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut result = Ok(());
        for _ in 0..64 {
            match self.queue.next(&mut buffer) {
                Ok(Some((id, data))) => match packet::parse(data) {
                    Some(Packet::Open { flow, sequence }) => self.open(id, flow, sequence),
                    Some(Packet::Echo { flow, body }) => {
                        self.ping(flow, body);
                        self.queue.decide(id, false);
                    }
                    None => self.queue.decide(id, false),
                },
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.buffer = buffer;
        result
    }

    fn open(&mut self, packet: u32, flow: Flow, sequence: u32) {
        if self.ready.contains_key(&flow) {
            return self.queue.decide(packet, true);
        }
        // A repeated request adds nothing while the first one is held.
        if !packet::reachable(flow.server.ip())
            || self.opening.contains_key(&flow)
            || self.attempts.len() >= ATTEMPTS
        {
            return self.queue.decide(packet, false);
        }
        let Ok(socket) = self.host.socket(host::TCP.reach(flow.server.ip())) else {
            return self.queue.decide(packet, false);
        };
        let _ = set(&socket, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
        let attempt = Attempt {
            flow,
            sequence,
            packet,
            socket,
        };
        // A server on this machine has usually answered before the first call
        // returns. The second call reports how that attempt ended.
        let waiting = |error: &io::Error| {
            matches!(
                error.raw_os_error(),
                Some(libc::EINPROGRESS | libc::EALREADY)
            )
        };
        let result = self.destination(flow.server).and_then(|server| {
            match connect(&attempt.socket, server) {
                Err(error) if waiting(&error) => connect(&attempt.socket, server),
                result => result,
            }
        });
        if !result.as_ref().is_err_and(waiting) {
            return self.settle(attempt, result);
        }
        let token = self.token();
        let fd = attempt.socket.as_raw_fd();
        if let Err(error) = watch(&self.poll, fd, token, libc::EPOLLOUT | libc::EPOLLET) {
            return self.settle(attempt, Err(error));
        }
        self.opening.insert(flow, token);
        self.attempts.insert(token, attempt);
    }

    fn connected(&mut self, token: u64) {
        let Some(attempt) = self.attempts.remove(&token) else {
            return;
        };
        self.opening.remove(&attempt.flow);
        // A relay thread takes the socket over.
        let _ = stream::forget(&self.poll, &attempt.socket);
        let result = address::connected(&attempt.socket);
        self.settle(attempt, result);
    }

    fn settle(&mut self, attempt: Attempt, result: io::Result<()>) {
        let (flow, client) = (attempt.flow, attempt.flow.client.ip());
        let result = result.and_then(|()| refuse_itself(&attempt.socket));
        let Err(error) = result else {
            // Notice a vanished server even if neither program sends data.
            stream::keep_alive(&attempt.socket);
            self.ready.insert(flow, (attempt.socket, Instant::now()));
            return self.queue.decide(attempt.packet, true);
        };
        self.queue.decide(attempt.packet, false);
        let failure = match error.raw_os_error() {
            Some(libc::ECONNREFUSED | libc::ECONNRESET) => {
                return self.inject(&packet::refusal(&flow, attempt.sequence), client);
            }
            // The host has no address of this family, or no route.
            Some(libc::ENETUNREACH | libc::EADDRNOTAVAIL) => Failure::Network,
            Some(libc::EHOSTUNREACH) => Failure::Host,
            Some(libc::EACCES | libc::EPERM) => Failure::Prohibited,
            // The container's own retries and timeout apply.
            _ => return,
        };
        let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_TCP, failure);
        self.inject(&reply, client);
    }

    fn accept(&mut self) -> io::Result<()> {
        for _ in 0..64 {
            let Some((inside, client)) = address::accept(&self.streams)? else {
                break;
            };
            let Ok(server) = address::local(&inside) else {
                continue;
            };
            let flow = Flow { client, server };
            let Some((outside, _)) = self.ready.remove(&flow) else {
                reset(&inside);
                continue;
            };
            let _ = set(&inside, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
            self.relay.join([inside, outside], None);
        }
        Ok(())
    }

    fn converse(&mut self, flow: Flow, udp: bool) -> Option<u64> {
        if let Some(token) = self.tokens.get(&(flow, udp)) {
            return Some(*token);
        }
        if !packet::reachable(flow.server.ip()) {
            return None;
        }
        if self.conversations.len() >= CONVERSATIONS {
            let oldest = self.conversations.iter().min_by_key(|(_, c)| c.used);
            let oldest = oldest.map(|(token, _)| *token);
            self.forget(oldest?);
        }
        let kind = if udp { host::UDP } else { host::PING };
        let outside = self.host.socket(kind.reach(flow.server.ip())).ok()?;
        let opened = self.destination(flow.server).and_then(|server| {
            connect(&outside, server)?;
            // Pings have no ports to mix up.
            match udp {
                true => refuse_itself(&outside),
                false => Ok(()),
            }
        });
        if let Err(error) = opened {
            let failure = match error.raw_os_error() {
                Some(libc::ECONNREFUSED) => Failure::Port,
                Some(libc::EHOSTUNREACH) => Failure::Host,
                _ => Failure::Network,
            };
            if udp {
                let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_UDP, failure);
                self.inject(&reply, flow.client.ip());
            }
            return None;
        }
        let inside = if udp {
            let inside = transparent(libc::SOCK_DGRAM, flow.server).ok()?;
            connect(&inside, flow.client).ok()?;
            Some(inside)
        } else {
            None
        };
        let token = self.token();
        watch(&self.poll, outside.as_raw_fd(), token, libc::EPOLLIN).ok()?;
        if let Some(inside) = &inside {
            watch(&self.poll, inside.as_raw_fd(), token + 1, libc::EPOLLIN).ok()?;
        }
        self.tokens.insert((flow, udp), token);
        self.conversations.insert(
            token,
            Conversation {
                flow,
                outside,
                inside,
                used: Instant::now(),
                answered: false,
            },
        );
        Some(token)
    }

    fn forget(&mut self, token: u64) {
        if let Some(c) = self.conversations.remove(&token) {
            self.tokens.remove(&(c.flow, c.inside.is_some()));
        }
    }

    fn ping(&mut self, flow: Flow, body: &[u8]) {
        if let Some(token) = self.converse(flow, false) {
            if let Some(c) = self.conversations.get_mut(&token) {
                c.used = Instant::now();
                send(&c.outside, body);
            }
        }
    }

    /// Only the first datagrams of a conversation arrive here. Its connected
    /// socket receives the rest.
    fn datagrams(&mut self) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut result = Ok(());
        for _ in 0..64 {
            match receive(&self.datagrams, &mut buffer) {
                Ok(Some((size, Some(flow)))) => {
                    if let Some(token) = self.converse(flow, true) {
                        send(&self.conversations[&token].outside, &buffer[..size]);
                    }
                }
                Ok(Some(_)) => (),
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.buffer = buffer;
        result
    }

    fn exchange(&mut self, token: u64) {
        let outward = token & 1 == 1;
        let Some(c) = self.conversations.get_mut(&(token & !1)) else {
            return;
        };
        c.used = Instant::now();
        c.answered |= !outward;
        let (flow, client) = (c.flow, c.flow.client.ip());
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut failure = None;
        let mut replies = Vec::new();
        for _ in 0..64 {
            let from = if outward {
                c.inside.as_ref()
            } else {
                Some(&c.outside)
            };
            let Some(from) = from else { break };
            // SAFETY: the kernel writes at most the stated length.
            let size = unsafe {
                libc::recv(
                    from.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    DATAGRAM,
                    libc::MSG_DONTWAIT,
                )
            };
            if size < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::WouldBlock {
                    failure = Some(error);
                }
                break;
            }
            let data = &buffer[..size as usize];
            match (&c.inside, outward) {
                (_, true) => send(&c.outside, data),
                (Some(inside), false) => send(inside, data),
                (None, false) => replies.extend(packet::echo_reply(&flow, data)),
            }
        }
        let udp = c.inside.is_some();
        self.buffer = buffer;
        for reply in replies {
            self.inject(&reply, client);
        }
        if let Some(error) = failure.filter(|_| udp && !outward) {
            let failure = match error.raw_os_error() {
                Some(libc::ECONNREFUSED) => Failure::Port,
                Some(libc::EHOSTUNREACH) => Failure::Host,
                Some(libc::ENETUNREACH) => Failure::Network,
                _ => return,
            };
            let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_UDP, failure);
            self.inject(&reply, client);
        }
    }
}

const MODULES: &str =
    "outbound networks need the kernel's nf_tables, nft_tproxy and nft_queue modules";

pub(super) fn send(socket: &OwnedFd, data: &[u8]) {
    // SAFETY: the live buffer is passed with its exact length. A datagram
    // that does not fit into the socket's buffer is lost, as on any network.
    unsafe {
        libc::send(
            socket.as_raw_fd(),
            data.as_ptr().cast(),
            data.len(),
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        );
    }
}

/// Read a diverted datagram with its sender and original destination.
fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> io::Result<Option<(usize, Option<Flow>)>> {
    let mut client = Raw::empty();
    let mut control = [0u64; 16];
    let mut part = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: every pointer refers to a live buffer of the stated size, and
    // the control buffer is aligned for its headers.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_namelen = client.size();
        message.msg_name = client.parts().0.cast();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&control) as _;
        let size = libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_DONTWAIT);
        if size < 0 {
            let error = io::Error::last_os_error();
            return match error.kind() {
                io::ErrorKind::WouldBlock => Ok(None),
                io::ErrorKind::Interrupted => Ok(Some((0, None))),
                _ => Err(error),
            };
        }
        let mut server = None;
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while let Some(entry) = header.as_ref() {
            let original = [
                (libc::SOL_IP, libc::IP_ORIGDSTADDR),
                (libc::SOL_IPV6, libc::IPV6_ORIGDSTADDR),
            ];
            if original.contains(&(entry.cmsg_level, entry.cmsg_type)) {
                server = Raw::read(libc::CMSG_DATA(header).cast());
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
        let ends = client.get().zip(server);
        let flow = ends.map(|(client, server)| Flow { client, server });
        Ok(Some((size as usize, flow)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::{TcpListener, TcpStream},
        os::fd::FromRawFd,
    };

    #[test]
    fn a_connection_to_itself_counts_as_refused() {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        // SAFETY: socket returns a new descriptor. It blocks, so connecting
        // reports the final result.
        let socket = unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            check(fd).unwrap();
            OwnedFd::from_raw_fd(fd)
        };
        address::bind(&socket, address).unwrap();
        let own = address::local(&socket).unwrap();
        // Nothing listens there, but the kernel reports success.
        connect(&socket, own).unwrap();
        let error = refuse_itself(&socket).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ECONNREFUSED));

        let listener = TcpListener::bind(address).unwrap();
        let server = listener.local_addr().unwrap();
        let client = TcpStream::connect(server).unwrap();
        refuse_itself(&client.into()).unwrap();
    }
}
