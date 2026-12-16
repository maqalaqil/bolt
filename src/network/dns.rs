//! Private IPv4 service discovery. Local UDP lookups stay on the listener
//! thread. TCP clients share a bounded set of worker threads.
use super::{
    address::connect,
    control::{self, Order},
    forward::{Forwarder, Reply},
    names::Names,
    ports::Bound,
    publish::Publisher,
    resolv::Upstream,
    stream::{self, watch},
};
use anyhow::{Context, Result};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{Arc, RwLock},
    thread,
    time::Duration,
};

const MAX_QUERY: usize = 4096;
const MAX_WORKERS: usize = 16;
/// Addresses that fit into one plain datagram next to the longest name.
const MAX_ANSWERS: usize = 14;
const MAX_WIDE: usize = 8;
/// Question types.
const A: u16 = 1;
const AAAA: u16 = 28;
pub(super) const TIMEOUT: Duration = Duration::from_secs(2);

const DATAGRAM: u64 = 0;
const STREAM: u64 = 1;
const CONTROL: u64 = 2;
const FIRST: u64 = 3;

pub(super) struct Query {
    pub(super) wire: Vec<u8>,
    name: String,
    /// Where the question ends.
    pub(super) end: usize,
}

impl Query {
    // One ordinary Internet question, optionally followed by one EDNS0 OPT.
    // The first name has no earlier suffix to point at, so no compression
    // pointers need to be followed. Keep the original spelling in the reply.
    pub(super) fn parse(packet: &[u8]) -> Option<Self> {
        if !(12..=MAX_QUERY).contains(&packet.len())
            || packet[2] & !1 != 0
            || packet[3] & !0x30 != 0
            || packet[4..10] != [0, 1, 0, 0, 0, 0]
        {
            return None;
        }
        let mut pos = 12;
        let mut name = String::new();
        loop {
            let len = *packet.get(pos)? as usize;
            pos += 1;
            if len > 63 || pos > 12 + 255 {
                return None;
            }
            if len == 0 {
                break;
            }
            let label = packet.get(pos..pos + len)?;
            if !label
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(b))
            {
                return None;
            }
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(std::str::from_utf8(label).ok()?);
            pos += len;
        }
        name.make_ascii_lowercase();
        let end = pos + 4;
        if packet.get(pos + 2..end)? != [0, 1] {
            return None;
        }
        let extra = &packet[end..];
        let valid_extra = match &packet[10..12] {
            [0, 0] => extra.is_empty(),
            [0, 1] => {
                extra.len() >= 11
                    && extra[..3] == [0, 0, 41]
                    && extra[6] == 0
                    && extra.len() == 11 + u16::from_be_bytes([extra[9], extra[10]]) as usize
            }
            _ => false,
        };
        if !valid_extra {
            return None;
        }
        Some(Self {
            wire: packet.to_vec(),
            name,
            end,
        })
    }

    /// Answer with addresses of the family that the question asks for.
    pub(super) fn reply(&self, addresses: &[IpAddr], code: u8, recursive: bool) -> Vec<u8> {
        let mut out = self.wire[..self.end].to_vec();
        // Authoritative for the local service set. Echo RD and advertise
        // recursion only when a project explicitly requested an upstream.
        out[2] |= if code == 2 { 0x80 } else { 0x84 };
        out[3] = code | if recursive { 0x80 } else { 0 };
        let kind = u16::from_be_bytes([out[self.end - 4], out[self.end - 3]]);
        let wanted = |ip: &&IpAddr| kind == if ip.is_ipv4() { A } else { AAAA };
        let addresses: Vec<&IpAddr> = addresses.iter().filter(wanted).collect();
        let count = addresses.len();
        // Programs use the first address. Let queries start at different ones.
        let start = usize::from(self.wire[1]) % count.max(1);
        let ordered = addresses.iter().cycle().skip(start).take(count);
        for ip in ordered.take(if kind == A { MAX_ANSWERS } else { MAX_WIDE }) {
            out[7] += 1;
            // Pointer to QNAME, the type, IN, one-second TTL, the address.
            let size = if kind == A { 4 } else { 16 };
            out.extend_from_slice(&[0xc0, 12, 0, kind as u8, 0, 1, 0, 0, 0, 1, 0, size]);
            match ip {
                IpAddr::V4(ip) => out.extend_from_slice(&ip.octets()),
                IpAddr::V6(ip) => out.extend_from_slice(&ip.octets()),
            }
        }
        if self.end < self.wire.len() {
            out.extend_from_slice(&[0, 0, 41, 16, 0, 0, 0, 0, 0, 0, 0]);
        }
        out
    }

    fn local(&self, names: &Names, client: Ipv4Addr, recursive: bool) -> Option<Vec<u8>> {
        let addresses = if self.name == "localhost" || self.name.ends_with(".localhost") {
            vec![Ipv4Addr::LOCALHOST.into()]
        } else if let Some(addresses) = names.find(&self.name, client) {
            let wide = addresses.iter().filter_map(|ip| names.wide(ip));
            let own = addresses.iter().map(|ip| IpAddr::from(*ip));
            own.chain(wide.map(IpAddr::from)).collect()
        } else if recursive {
            return None;
        } else {
            return Some(self.reply(&[], 3, false)); // NXDOMAIN
        };
        Some(self.reply(&addresses, 0, recursive))
    }

    /// Ask over TCP on a worker thread.
    fn forward(&self, upstream: &Upstream, servers: &[SocketAddr]) -> Vec<u8> {
        for server in servers {
            match exchange(&self.wire, upstream, *server) {
                Ok(answer) if self.answered_by(&answer) => return answer,
                _ => (),
            }
        }
        self.reply(&[], 2, true) // SERVFAIL
    }

    // A connected socket pins both endpoints. Also match the ID, opcode,
    // question count, name, type and class before passing a response on.
    pub(super) fn answered_by(&self, p: &[u8]) -> bool {
        p.len() >= self.end
            && p[..2] == self.wire[..2]
            && p[2] & 0xf8 == 0x80
            && p[4..6] == [0, 1]
            && p[12..self.end - 4].eq_ignore_ascii_case(&self.wire[12..self.end - 4])
            && p[self.end - 4..self.end] == self.wire[self.end - 4..self.end]
    }
}

fn frame(stream: &mut TcpStream, max: usize) -> io::Result<Vec<u8>> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let size = u16::from_be_bytes(len) as usize;
    if !(12..=max).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut packet = vec![0; size];
    stream.read_exact(&mut packet)?;
    Ok(packet)
}

fn send(stream: &mut TcpStream, packet: &[u8]) -> io::Result<()> {
    stream.write_all(&(packet.len() as u16).to_be_bytes())?;
    stream.write_all(packet)
}

fn exchange(packet: &[u8], upstream: &Upstream, server: SocketAddr) -> io::Result<Vec<u8>> {
    let mut socket = TcpStream::from(upstream.socket(server, true)?);
    // A blocking connect honors the write timeout.
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    connect(&socket, server)?;
    send(&mut socket, packet)?;
    frame(&mut socket, u16::MAX as usize)
}

struct Server {
    names: RwLock<Names>,
    upstream: Option<Upstream>,
    udp: UdpSocket,
}

impl Server {
    fn lookup(&self, query: &Query, client: SocketAddr) -> Option<Vec<u8>> {
        let IpAddr::V4(client) = client.ip() else {
            return None;
        };
        let names = self.names.read().unwrap();
        let outbound = self.upstream.as_ref().is_some_and(Upstream::outbound);
        let forwards = outbound || names.servers(client.into()).is_some();
        query.local(&names, client, forwards)
    }

    /// The servers that a member chose for itself.
    fn chosen(&self, client: SocketAddr) -> Option<Arc<[SocketAddr]>> {
        self.names.read().unwrap().servers(client.ip())
    }

    fn send(&self, reply: Option<Reply>) {
        if let Some((answer, client)) = reply {
            let _ = self.udp.send_to(&answer, client);
        }
    }

    fn datagrams(&self, forwarder: &mut Option<Forwarder>, packet: &mut [u8]) -> Result<()> {
        for _ in 0..64 {
            let (size, client) = match self.udp.recv_from(packet) {
                Ok(pair) => pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if transient(&e) => continue,
                Err(e) => return Err(e).context("receiving project DNS datagram"),
            };
            let Some(query) = Query::parse(&packet[..size]) else {
                continue;
            };
            self.send(match (self.lookup(&query, client), &mut *forwarder) {
                (Some(reply), _) => Some((reply, client)),
                (None, Some(forwarder)) => forwarder.ask(query, client, self.chosen(client)),
                (None, None) => None,
            });
        }
        Ok(())
    }

    // Only the API daemon retains the other end of this stream. Replace
    // one address atomically and acknowledge before allowing a new start.
    fn follow(&self, control: &mut UnixStream, publisher: &mut Publisher) -> Result<()> {
        let (order, sockets) = control::take(control)?;
        let names = || self.names.write().unwrap();
        match order {
            Order::Name(ip, wide, entries, viewer) => {
                let mut names = names();
                names.set(ip, entries, viewer);
                names.widen(ip, wide);
            }
            Order::Link(ip, entries, viewer) => names().link(ip, entries, viewer),
            Order::Servers(ip, servers) => names().serve(ip, servers),
            Order::Blind(ip) => names().blind(ip),
            Order::Open(ip, ports) => {
                anyhow::ensure!(ports.len() == sockets.len(), "missing port sockets");
                let bound = ports.into_iter().zip(sockets);
                let bound = bound.map(|((address, target, protocol), socket)| Bound {
                    address,
                    target,
                    protocol,
                    socket,
                });
                publisher.open(ip, bound.collect())?;
            }
            Order::Release(ip) => {
                names().set(ip, Vec::new(), None);
                names().blind(ip);
                publisher.close(ip);
            }
            Order::Withdraw(ip) => publisher.close(ip),
        }
        control.write_all(b"R")?;
        Ok(())
    }

    // The listener is the only producer. Each worker holds exactly one
    // additional Arc until it exits, including on a failed thread launch.
    fn dispatch(self: &Arc<Self>, work: impl FnOnce(&Self) + Send + 'static) {
        if Arc::strong_count(self) <= MAX_WORKERS {
            let server = Arc::clone(self);
            let _ = thread::Builder::new().spawn(move || work(&server));
        }
    }

    fn tcp(&self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.set_nodelay(true)?;
        let client = stream.peer_addr()?;
        for _ in 0..32 {
            let Some(query) = Query::parse(&frame(&mut stream, MAX_QUERY)?) else {
                break;
            };
            if let Some(reply) = self.lookup(&query, client) {
                send(&mut stream, &reply)?;
            } else if let Some(upstream) = &self.upstream {
                let servers = self.chosen(client);
                let servers = servers.unwrap_or_else(|| upstream.servers().into());
                send(&mut stream, &query.forward(upstream, &servers))?;
            }
        }
        Ok(())
    }
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
    )
}

pub(super) fn serve(
    address: Ipv4Addr,
    names: Names,
    upstream: Option<Upstream>,
    mut ready: UnixStream,
    mut publisher: Option<Publisher>,
) -> Result<()> {
    let udp = UdpSocket::bind((address, 53)).context("binding project DNS (UDP)")?;
    let tcp = TcpListener::bind((address, 53)).context("binding project DNS (TCP)")?;
    udp.set_nonblocking(true)?;
    tcp.set_nonblocking(true)?;
    let poll = stream::poller()?;
    for (fd, token) in [(udp.as_raw_fd(), DATAGRAM), (tcp.as_raw_fd(), STREAM)] {
        watch(&poll, fd, token, libc::EPOLLIN)?;
    }
    if publisher.is_some() {
        watch(&poll, ready.as_raw_fd(), CONTROL, libc::EPOLLIN)?;
    }
    let server = Arc::new(Server {
        names: RwLock::new(names),
        upstream,
        udp,
    });
    let upstream = server.upstream.as_ref();
    let mut forwarder = upstream.map(|upstream| Forwarder::new(upstream, &poll, FIRST));
    ready.write_all(b"R")?;
    let mut packet = vec![0; u16::MAX as usize];
    let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
    loop {
        let waiting = forwarder.as_ref().is_some_and(Forwarder::waiting);
        let timeout = if waiting { 250 } else { -1 };
        let count = stream::wait(&poll, &mut events, timeout)?;
        for event in &events[..count] {
            match event.u64 {
                CONTROL => {
                    let publisher = publisher.as_mut().expect("watched only with a publisher");
                    server.follow(&mut ready, publisher)?;
                }
                STREAM => match tcp.accept() {
                    Ok((stream, _)) => server.dispatch(move |s| {
                        let _ = s.tcp(stream);
                    }),
                    Err(e) if transient(&e) => (),
                    Err(e) => return Err(e).context("accepting project DNS connection"),
                },
                DATAGRAM => server.datagrams(&mut forwarder, &mut packet)?,
                token => {
                    let answer = forwarder.as_mut();
                    server.send(answer.and_then(|f| f.receive(token, &mut packet)));
                }
            }
        }
        if waiting {
            let late = forwarder.as_mut().map(Forwarder::expire);
            late.into_iter()
                .flatten()
                .for_each(|r| server.send(Some(r)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &[u8] = b"\x12\x34\x01\x20\0\x01\0\0\0\0\0\0\x03WeB\x03api\0\0\x01\0\x01";
    const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 10);

    #[test]
    fn local_records_preserve_question_and_never_fall_through() {
        let names = Names::new([("web.api".to_owned(), IP)]);
        let none = Names::default();
        let mut query = Query::parse(WEB).unwrap();
        let answer = query.local(&names, IP, true).unwrap();
        assert_eq!(&answer[..8], &[0x12, 0x34, 0x85, 0x80, 0, 1, 0, 1]);
        assert_eq!(&answer[12..WEB.len()], &WEB[12..]);
        assert!(answer.ends_with(&IP.octets()));
        assert_eq!(query.local(&none, IP, false).unwrap()[3], 3);
        assert!(query.local(&none, IP, true).is_none());
        query.name = "localhost".to_owned();
        assert!(query
            .local(&names, IP, true)
            .unwrap()
            .ends_with(&Ipv4Addr::LOCALHOST.octets()));

        let mut aaaa = WEB.to_vec();
        aaaa[WEB.len() - 3] = 28;
        aaaa[11] = 1;
        aaaa.extend_from_slice(&[0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        let query = Query::parse(&aaaa).unwrap();
        let answer = query.local(&names, IP, true).unwrap();
        assert_eq!(&answer[3..12], &[0x80, 0, 1, 0, 0, 0, 0, 0, 1]);
        assert_eq!(answer.len(), aaaa.len());

        let mut names = names;
        let wide: std::net::Ipv6Addr = "fd00::a".parse().unwrap();
        names.widen(IP, Some(wide));
        let answer = query.local(&names, IP, true).unwrap();
        assert_eq!((answer[7], answer.len()), (1, aaaa.len() + 28));
        let record = &answer[WEB.len()..WEB.len() + 28];
        assert_eq!(record[2..4], [0, 28]);
        assert!(record.ends_with(&wide.octets()));
        let answer = Query::parse(WEB).unwrap().local(&names, IP, true).unwrap();
        assert_eq!((answer[7], answer.len()), (1, WEB.len() + 16));
    }

    #[test]
    fn containers_that_share_a_name_take_turns() {
        let ips: Vec<_> = (1..=20).map(|n| Ipv4Addr::new(10, 0, 2, n)).collect();
        let ips: Vec<IpAddr> = ips.into_iter().map(IpAddr::V4).collect();
        let first = |id: u8, ips: &[IpAddr]| {
            let mut wire = WEB.to_vec();
            wire[1] = id;
            let answer = Query::parse(&wire).unwrap().reply(ips, 0, true);
            assert_eq!(usize::from(answer[7]), ips.len().min(MAX_ANSWERS));
            assert_eq!(answer.len(), WEB.len() + 16 * usize::from(answer[7]));
            answer[WEB.len() + 15]
        };
        assert_eq!([0, 1, 2, 3].map(|id| first(id, &ips[..3])), [1, 2, 3, 1]);
        assert_eq!(first(19, &ips), 20);
    }

    #[test]
    fn rejects_truncation_compression_and_non_queries() {
        for end in 0..WEB.len() {
            assert!(Query::parse(&WEB[..end]).is_none());
        }
        for (index, value) in [
            (2, 0x81),
            (5, 2),
            (11, 1),
            (12, 0xc0),
            (13, b'.'),
            (WEB.len() - 1, 2),
        ] {
            let mut bad = WEB.to_vec();
            bad[index] = value;
            assert!(Query::parse(&bad).is_none());
        }
        let mut long = WEB[..12].to_vec();
        for _ in 0..4 {
            long.push(63);
            long.extend_from_slice(&[b'a'; 63]);
        }
        long.extend_from_slice(&[0, 0, 1, 0, 1]);
        assert!(Query::parse(&long).is_none());
        assert!(Query::parse(&[0; MAX_QUERY + 1]).is_none());
    }

    #[test]
    fn tcp_forwarding_checks_the_id_and_question() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let peer = Upstream::fixed(vec![listener.local_addr().unwrap()]);
        let worker = thread::spawn(move || {
            for index in [None, Some(0), Some(13), Some(WEB.len() - 3)] {
                let (mut stream, _) = listener.accept().unwrap();
                assert_eq!(frame(&mut stream, MAX_QUERY).unwrap(), WEB);
                let mut reply = Query::parse(WEB).unwrap().reply(&[IP.into()], 0, true);
                if let Some(i) = index {
                    reply[i] ^= 1;
                }
                send(&mut stream, &reply).unwrap();
            }
        });
        let query = Query::parse(WEB).unwrap();
        let servers = peer.servers();
        assert!(query.forward(&peer, &servers).ends_with(&IP.octets()));
        for _ in 0..3 {
            assert_eq!(query.forward(&peer, &servers)[3] & 15, 2);
        }
        worker.join().unwrap();
    }

    #[test]
    fn tcp_accepts_multiple_framed_requests_and_bounds_lengths() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(TIMEOUT)).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let worker = thread::spawn(move || {
            let server = Server {
                names: RwLock::new(Names::new([("web.api".to_owned(), IP)])),
                upstream: None,
                udp: UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            };
            server.tcp(stream).unwrap_err().kind()
        });
        for _ in 0..2 {
            send(&mut client, WEB).unwrap();
            assert!(frame(&mut client, MAX_QUERY)
                .unwrap()
                .ends_with(&IP.octets()));
        }
        client.write_all(&[0xff, 0xff]).unwrap();
        assert_eq!(worker.join().unwrap(), io::ErrorKind::InvalidData);
    }
}
