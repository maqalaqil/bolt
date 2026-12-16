//! Give a private bridge access to other machines without a packet-level
//! helper. The kernel delivers traffic for outside addresses to sockets in
//! the project's own namespace. This thread pairs each of them with a socket
//! in the host's namespace.
//!
//! A container's TCP request is held until the host's connection attempt has
//! finished. The container therefore sees the same success, refusal or
//! timeout as a program on the host.
use super::{
    host::{self, Host},
    netlink::{self, Queue, Rule},
    packet::{self, Flow, Packet},
    stream::{self, reset, set, watch, Relay},
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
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

fn sockaddr(address: SocketAddrV4) -> libc::sockaddr_in {
    // SAFETY: all-zero is valid for this plain structure.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    raw.sin_family = libc::AF_INET as _;
    raw.sin_port = address.port().to_be();
    raw.sin_addr.s_addr = u32::from(*address.ip()).to_be();
    raw
}

fn plain(raw: &libc::sockaddr_in) -> SocketAddrV4 {
    SocketAddrV4::new(
        Ipv4Addr::from(u32::from_be(raw.sin_addr.s_addr)),
        u16::from_be(raw.sin_port),
    )
}

const ADDRESS: libc::socklen_t = size_of::<libc::sockaddr_in>() as _;

fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn connect(socket: &impl AsRawFd, address: impl Into<SocketAddr>) -> io::Result<()> {
    let connect = |address: *const libc::sockaddr, size: usize| {
        // SAFETY: a live address of the stated size.
        check(unsafe { libc::connect(socket.as_raw_fd(), address, size as _) })
    };
    match address.into() {
        SocketAddr::V4(address) => {
            let raw = sockaddr(address);
            connect((&raw const raw).cast(), size_of_val(&raw))
        }
        SocketAddr::V6(address) => {
            // SAFETY: all-zero is valid for this plain structure.
            let mut raw: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            raw.sin6_family = libc::AF_INET6 as _;
            raw.sin6_port = address.port().to_be();
            raw.sin6_addr.s6_addr = address.ip().octets();
            raw.sin6_scope_id = address.scope_id();
            connect((&raw const raw).cast(), size_of_val(&raw))
        }
    }
}

fn local(socket: &OwnedFd) -> io::Result<SocketAddrV4> {
    let mut raw = sockaddr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
    let mut size = ADDRESS;
    // SAFETY: the kernel writes at most the stated size.
    check(unsafe { libc::getsockname(socket.as_raw_fd(), (&raw mut raw).cast(), &mut size) })?;
    Ok(plain(&raw))
}

/// A socket in this namespace that may use any address as its own.
fn transparent(kind: i32, address: SocketAddrV4) -> io::Result<OwnedFd> {
    // SAFETY: socket returns a new descriptor, bind reads a live address.
    unsafe {
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        let fd = libc::socket(libc::AF_INET, kind | flags, 0);
        check(fd)?;
        let socket = OwnedFd::from_raw_fd(fd);
        set(&socket, libc::SOL_IP, libc::IP_TRANSPARENT, 1)?;
        set(&socket, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
        let address = sockaddr(address);
        check(libc::bind(fd, (&raw const address).cast(), ADDRESS))?;
        Ok(socket)
    }
}

/// A socket that connects to a closed port of this machine can get that same
/// port as its own and then be connected to itself.
fn refuse_itself(socket: &OwnedFd, server: SocketAddrV4) -> io::Result<()> {
    if local(socket)? == server {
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

pub(super) struct Gateway {
    address: Ipv4Addr,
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
    pub(super) fn start(address: Ipv4Addr, prefix: u8, host: Host, relay: Relay) -> Result<()> {
        // Only diverted traffic arrives here. Containers cannot address the
        // loopback of this namespace themselves.
        let private = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        let streams = transparent(libc::SOCK_STREAM, private)?;
        // SAFETY: a bound stream socket.
        check(unsafe { libc::listen(streams.as_raw_fd(), 4096) })?;
        let datagrams = transparent(libc::SOCK_DGRAM, private)?;
        set(&datagrams, libc::SOL_IP, libc::IP_RECVORIGDSTADDR, 1)?;
        let raw = unsafe {
            // SAFETY: socket returns a new descriptor on success.
            let flags = libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
            let fd = libc::socket(libc::AF_INET, flags, libc::IPPROTO_RAW);
            check(fd)?;
            OwnedFd::from_raw_fd(fd)
        };
        let queue = Queue::open(HELD).context(MODULES)?;
        let inside = || Rule::To(address, prefix);
        let tcp = || Rule::Protocol(libc::IPPROTO_TCP as u8);
        let udp = Rule::Protocol(libc::IPPROTO_UDP as u8);
        netlink::install_rules(&[
            (
                "hold",
                -160,
                &[
                    &[Rule::FromBridge(false), Rule::Accept],
                    &[inside(), Rule::Accept],
                    &[Rule::Opens, Rule::Hold],
                    &[Rule::Echo, Rule::Hold],
                ],
            ),
            (
                "divert",
                -150,
                &[
                    &[Rule::FromBridge(false), Rule::Accept],
                    &[inside(), Rule::Accept],
                    &[Rule::Opens, Rule::Divert(local(&streams)?)],
                    &[tcp(), Rule::Accept],
                    &[udp, Rule::Divert(local(&datagrams)?)],
                    &[Rule::Drop],
                ],
            ),
        ])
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

    fn inject(&self, packet: &[u8], to: Ipv4Addr) {
        let to = sockaddr(SocketAddrV4::new(to, 0));
        // SAFETY: a complete IPv4 packet and a live address. Losing it has
        // the same effect as losing it on a real network.
        unsafe {
            libc::sendto(
                self.raw.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_DONTWAIT,
                (&raw const to).cast(),
                ADDRESS,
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
        if !packet::routable(*flow.server.ip())
            || self.opening.contains_key(&flow)
            || self.attempts.len() >= ATTEMPTS
        {
            return self.queue.decide(packet, false);
        }
        let Ok(socket) = self.host.socket(host::TCP) else {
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
        let first = connect(&attempt.socket, flow.server);
        let waiting = |error: &io::Error| {
            matches!(
                error.raw_os_error(),
                Some(libc::EINPROGRESS | libc::EALREADY)
            )
        };
        let result = match first {
            Err(error) if waiting(&error) => connect(&attempt.socket, flow.server),
            result => result,
        };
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
        let mut code = 0i32;
        let mut size = size_of::<i32>() as libc::socklen_t;
        // SAFETY: the kernel writes one integer and its size. Stop watching
        // here, because a relay thread takes the socket over.
        let result = unsafe {
            let fd = attempt.socket.as_raw_fd();
            libc::epoll_ctl(
                self.poll.as_raw_fd(),
                libc::EPOLL_CTL_DEL,
                fd,
                std::ptr::null_mut(),
            );
            check(libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut code).cast(),
                &mut size,
            ))
        }
        .and_then(|()| match code {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code)),
        });
        self.settle(attempt, result);
    }

    fn settle(&mut self, attempt: Attempt, result: io::Result<()>) {
        let (flow, client) = (attempt.flow, *attempt.flow.client.ip());
        let result = result.and_then(|()| refuse_itself(&attempt.socket, flow.server));
        let Err(error) = result else {
            // Notice a vanished server even if neither program sends data.
            for (level, name, value) in [
                (libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1),
                (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 120),
                (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 30),
            ] {
                let _ = set(&attempt.socket, level, name, value);
            }
            self.ready.insert(flow, (attempt.socket, Instant::now()));
            return self.queue.decide(attempt.packet, true);
        };
        self.queue.decide(attempt.packet, false);
        let code = match error.raw_os_error() {
            Some(libc::ECONNREFUSED | libc::ECONNRESET) => {
                return self.inject(&packet::refusal(&flow, attempt.sequence), client);
            }
            Some(libc::ENETUNREACH) => 0,
            Some(libc::EHOSTUNREACH) => 1,
            Some(libc::EACCES | libc::EPERM) => 13,
            // The container's own retries and timeout apply.
            _ => return,
        };
        let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_TCP, code);
        self.inject(&reply, client);
    }

    fn accept(&mut self) -> io::Result<()> {
        for _ in 0..64 {
            let mut raw = sockaddr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
            let mut size = ADDRESS;
            // SAFETY: the kernel writes one address and returns a new socket.
            let fd = unsafe {
                libc::accept4(
                    self.streams.as_raw_fd(),
                    (&raw mut raw).cast(),
                    &mut size,
                    libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(libc::EAGAIN) => Ok(()),
                    Some(libc::ECONNABORTED | libc::EINTR | libc::EPROTO) => continue,
                    Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
                        // Descriptors return as other connections end.
                        thread::sleep(Duration::from_millis(5));
                        Ok(())
                    }
                    _ => Err(error),
                };
            }
            // SAFETY: accept4 returned this new descriptor.
            let inside = unsafe { OwnedFd::from_raw_fd(fd) };
            let flow = Flow {
                client: plain(&raw),
                server: local(&inside)?,
            };
            let Some((outside, _)) = self.ready.remove(&flow) else {
                reset(&inside);
                continue;
            };
            let _ = set(&inside, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
            self.relay.join([inside, outside]);
        }
        Ok(())
    }

    fn converse(&mut self, flow: Flow, udp: bool) -> Option<u64> {
        if let Some(token) = self.tokens.get(&(flow, udp)) {
            return Some(*token);
        }
        if !packet::routable(*flow.server.ip()) {
            return None;
        }
        if self.conversations.len() >= CONVERSATIONS {
            let oldest = self.conversations.iter().min_by_key(|(_, c)| c.used);
            let oldest = oldest.map(|(token, _)| *token);
            self.forget(oldest?);
        }
        let kind = if udp { host::UDP } else { host::PING };
        let outside = self.host.socket(kind).ok()?;
        let opened = connect(&outside, flow.server);
        // Pings have no ports to mix up.
        let opened = opened.and_then(|()| match udp {
            true => refuse_itself(&outside, flow.server),
            false => Ok(()),
        });
        if let Err(error) = opened {
            let code = match error.raw_os_error() {
                Some(libc::ECONNREFUSED) => 3,
                Some(libc::EHOSTUNREACH) => 1,
                _ => 0,
            };
            if udp {
                let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_UDP, code);
                self.inject(&reply, *flow.client.ip());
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
        let (flow, client) = (c.flow, *c.flow.client.ip());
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
            let code = match error.raw_os_error() {
                Some(libc::ECONNREFUSED) => 3,
                Some(libc::EHOSTUNREACH) => 1,
                Some(libc::ENETUNREACH) => 0,
                _ => return,
            };
            let reply = packet::unreachable(self.address, &flow, libc::IPPROTO_UDP, code);
            self.inject(&reply, client);
        }
    }
}

const MODULES: &str =
    "outbound networks need the kernel's nf_tables, nft_tproxy and nft_queue modules";

fn send(socket: &OwnedFd, data: &[u8]) {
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
    let mut client = sockaddr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
    let mut control = [0u64; 16];
    let mut part = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: every pointer refers to a live buffer of the stated size, and
    // the control buffer is aligned for its headers.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_name = (&raw mut client).cast();
        message.msg_namelen = ADDRESS;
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
            if entry.cmsg_level == libc::SOL_IP && entry.cmsg_type == libc::IP_ORIGDSTADDR {
                let raw = libc::CMSG_DATA(header).cast::<libc::sockaddr_in>();
                server = Some(plain(&raw.read_unaligned()));
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
        let flow = server.map(|server| Flow {
            client: plain(&client),
            server,
        });
        Ok(Some((size as usize, flow)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn a_connection_to_itself_counts_as_refused() {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        // SAFETY: socket returns a new descriptor, bind reads a live address.
        let socket = unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            check(fd).unwrap();
            let socket = OwnedFd::from_raw_fd(fd);
            let raw = sockaddr(address);
            check(libc::bind(fd, (&raw const raw).cast(), ADDRESS)).unwrap();
            socket
        };
        let own = local(&socket).unwrap();
        // Nothing listens there, but the kernel reports success.
        connect(&socket, own).unwrap();
        let error = refuse_itself(&socket, own).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ECONNREFUSED));

        let listener = TcpListener::bind(address).unwrap();
        let SocketAddr::V4(server) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let client = TcpStream::connect(server).unwrap();
        refuse_itself(&client.into(), server).unwrap();
    }
}
