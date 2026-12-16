//! Pass DNS queries for outside names to the host's resolvers without a
//! thread per query, and remember answers for as long as they are valid.
use super::{
    address::connect,
    dns::{Query, TIMEOUT},
    resolv::Upstream,
    stream::watch,
};
use std::{
    collections::HashMap,
    net::{SocketAddr, UdpSocket},
    os::fd::{AsRawFd, OwnedFd},
    sync::Arc,
    time::{Duration, Instant},
};

const PENDING: usize = 1024;
const IDLE: usize = 16;
const ENTRIES: usize = 2048;
const LARGEST: usize = 4096;
const LONGEST: Duration = Duration::from_secs(300);

/// An answer and the positions of its time-to-live fields.
struct Entry {
    answer: Vec<u8>,
    lives: Vec<usize>,
    since: Instant,
    until: Instant,
}

/// Everything but the ID has to be the same, including the spelling.
fn key(query: &Query) -> &[u8] {
    &query.wire[2..]
}

#[derive(Default)]
struct Cache(HashMap<Vec<u8>, Entry>);

impl Cache {
    fn find(&self, query: &Query, now: Instant) -> Option<Vec<u8>> {
        let entry = self.0.get(key(query)).filter(|e| now < e.until)?;
        let age = now.duration_since(entry.since).as_secs() as u32;
        let mut answer = entry.answer.clone();
        answer[..2].copy_from_slice(&query.wire[..2]);
        for &at in &entry.lives {
            let life = number(&answer, at)?.saturating_sub(age);
            answer[at..at + 4].copy_from_slice(&life.to_be_bytes());
        }
        Some(answer)
    }

    fn keep(&mut self, query: &Query, answer: &[u8], now: Instant) {
        let Some((life, lives)) = lifetime(answer, query.end) else {
            return;
        };
        if self.0.len() >= ENTRIES {
            self.0.retain(|_, entry| now < entry.until);
            if self.0.len() >= ENTRIES {
                self.0.clear();
            }
        }
        let entry = Entry {
            answer: answer.to_vec(),
            lives,
            since: now,
            until: now + Duration::from_secs(life.into()).min(LONGEST),
        };
        self.0.insert(key(query).to_vec(), entry);
    }
}

fn short(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn number(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn skip_name(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *data.get(at)? {
            0 => return Some(at + 1),
            // A pointer always ends a name.
            length if length >= 0xc0 => return Some(at + 2),
            length if length < 64 => at += 1 + usize::from(length),
            _ => return None,
        }
    }
}

/// How long a complete answer stays valid, or None if it must not be kept.
/// A missing name or type is valid for as long as its zone says (RFC 2308).
fn lifetime(answer: &[u8], question: usize) -> Option<(u32, Vec<usize>)> {
    const OPT: u16 = 41;
    const SOA: u16 = 6;
    let (truncated, code) = (answer.get(2)? & 2 != 0, answer.get(3)? & 15);
    if answer.len() > LARGEST || truncated || !matches!(code, 0 | 3) {
        return None;
    }
    let answers = short(answer, 6)?;
    let records = u32::from(answers) + u32::from(short(answer, 8)?) + u32::from(short(answer, 10)?);
    let mut negative = answers == 0 || code == 3;
    let (mut at, mut life, mut lives) = (question, u32::MAX, Vec::new());
    for _ in 0..records {
        at = skip_name(answer, at)?;
        let kind = short(answer, at)?;
        let size = usize::from(short(answer, at + 8)?);
        let end = at + 10 + size;
        answer.get(at..end)?;
        if kind != OPT {
            life = life.min(number(answer, at + 4)?);
            lives.push(at + 4);
        }
        if kind == SOA && size >= 20 {
            life = life.min(number(answer, end - 4)?);
            negative = false;
        }
        at = end;
    }
    (!negative && life > 0 && life < u32::MAX && at == answer.len()).then_some((life, lives))
}

struct Pending {
    query: Query,
    client: SocketAddr,
    servers: Arc<[SocketAddr]>,
    server: usize,
    socket: OwnedFd,
    deadline: Instant,
}

/// Replies go to the named client.
pub(super) type Reply = (Vec<u8>, SocketAddr);

pub(super) struct Forwarder<'a> {
    upstream: &'a Upstream,
    poll: &'a OwnedFd,
    next: u64,
    servers: Arc<[SocketAddr]>,
    checked: Option<Instant>,
    pending: HashMap<u64, Pending>,
    /// Connected sockets of resolvers on this machine. Queries that cross a
    /// network get a new socket, whose random port makes forgery harder.
    idle: Vec<(SocketAddr, OwnedFd)>,
    cache: Cache,
}

impl<'a> Forwarder<'a> {
    /// Tokens for `poll` start at `first`.
    pub(super) fn new(upstream: &'a Upstream, poll: &'a OwnedFd, first: u64) -> Self {
        Self {
            upstream,
            poll,
            next: first,
            servers: Arc::new([]),
            checked: None,
            pending: HashMap::new(),
            idle: Vec::new(),
            cache: Cache::default(),
        }
    }

    /// Follow the host's settings. Answers of previous servers may be wrong.
    fn refresh(&mut self, now: Instant) {
        let fresh = |at: Instant| now.duration_since(at) < Duration::from_secs(1);
        if self.checked.is_some_and(fresh) {
            return;
        }
        self.checked = Some(now);
        let servers = self.upstream.servers();
        if *servers != *self.servers {
            self.servers = servers.into();
            self.cache = Cache::default();
            self.idle.clear();
        }
    }

    /// Returns an answer that needs no server. `own` are servers that only this client uses, so their answers are
    /// not remembered for others.
    pub(super) fn ask(
        &mut self,
        query: Query,
        client: SocketAddr,
        own: Option<Arc<[SocketAddr]>>,
    ) -> Option<Reply> {
        let now = Instant::now();
        self.refresh(now);
        if own.is_none() {
            if let Some(answer) = self.cache.find(&query, now) {
                return Some((answer, client));
            }
        }
        if self.pending.len() >= PENDING {
            return None;
        }
        let servers = own.unwrap_or_else(|| Arc::clone(&self.servers));
        self.send(query, client, servers, 0)
    }

    fn connected(&mut self, server: SocketAddr) -> std::io::Result<OwnedFd> {
        if let Some(index) = self.idle.iter().position(|(s, _)| *s == server) {
            return Ok(self.idle.swap_remove(index).1);
        }
        let socket = self.upstream.socket(server, false)?;
        connect(&socket, server)?;
        Ok(socket)
    }

    /// Try the servers in order, starting at `first`.
    fn send(
        &mut self,
        query: Query,
        client: SocketAddr,
        servers: Arc<[SocketAddr]>,
        first: usize,
    ) -> Option<Reply> {
        for server in first..servers.len() {
            let Ok(socket) = self.connected(servers[server]) else {
                continue;
            };
            let token = self.next;
            let socket = UdpSocket::from(socket);
            if socket.send(&query.wire).is_err() {
                continue;
            }
            let socket = OwnedFd::from(socket);
            if watch(self.poll, socket.as_raw_fd(), token, libc::EPOLLIN).is_err() {
                continue;
            }
            self.next += 1;
            let pending = Pending {
                query,
                client,
                servers,
                server,
                socket,
                deadline: Instant::now() + TIMEOUT,
            };
            self.pending.insert(token, pending);
            return None;
        }
        Some((query.reply(&[], 2, true), client)) // SERVFAIL
    }

    pub(super) fn receive(&mut self, token: u64, buffer: &mut [u8]) -> Option<Reply> {
        let pending = self.pending.get(&token)?;
        // SAFETY: the kernel writes at most the stated length.
        let size = unsafe {
            libc::recv(
                pending.socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if size < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return None;
            }
            return self.retry(token);
        }
        let answer = &buffer[..size as usize];
        // Keep waiting if this is a forged or an outdated answer.
        if !pending.query.answered_by(answer) {
            return None;
        }
        let pending = self.release(token)?;
        if answer[3] & 15 == 2 && pending.server + 1 < pending.servers.len() {
            let next = pending.server + 1;
            return self.send(pending.query, pending.client, pending.servers, next);
        }
        if Arc::ptr_eq(&pending.servers, &self.servers) {
            self.cache.keep(&pending.query, answer, Instant::now());
        }
        let server = pending.servers[pending.server];
        if server.ip().is_loopback() && self.idle.len() < IDLE {
            self.idle.push((server, pending.socket));
        }
        Some((answer.to_vec(), pending.client))
    }

    fn release(&mut self, token: u64) -> Option<Pending> {
        let pending = self.pending.remove(&token)?;
        // SAFETY: both descriptors are live. The event is ignored.
        unsafe {
            libc::epoll_ctl(
                self.poll.as_raw_fd(),
                libc::EPOLL_CTL_DEL,
                pending.socket.as_raw_fd(),
                std::ptr::null_mut(),
            );
        }
        Some(pending)
    }

    fn retry(&mut self, token: u64) -> Option<Reply> {
        let pending = self.release(token)?;
        let next = pending.server + 1;
        self.send(pending.query, pending.client, pending.servers, next)
    }

    /// Give up on servers that did not answer in time.
    pub(super) fn expire(&mut self) -> Vec<Reply> {
        let now = Instant::now();
        let late = |p: &Pending| p.deadline <= now;
        let tokens = self.pending.iter().filter(|(_, p)| late(p));
        let tokens: Vec<u64> = tokens.map(|(token, _)| *token).collect();
        tokens.into_iter().filter_map(|t| self.retry(t)).collect()
    }

    pub(super) fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUESTION: &[u8] = b"\x12\x34\x01\x00\0\x01\0\0\0\0\0\0\x03web\x04test\0\0\x01\0\x01";

    fn answer(counts: [u8; 2], code: u8, records: &[&[u8]]) -> Vec<u8> {
        let mut wire = QUESTION.to_vec();
        (wire[2], wire[3]) = (0x81, 0x80 | code);
        (wire[7], wire[9]) = (counts[0], counts[1]);
        wire.extend(records.concat());
        wire
    }

    const A: &[u8] = b"\xc0\x0c\0\x01\0\x01\0\0\0\x3c\0\x04\x01\x02\x03\x04";
    const ALIAS: &[u8] = b"\xc0\x0c\0\x05\0\x01\0\0\0\x0a\0\x02\xc0\x0c";
    const SOA: &[u8] =
        b"\0\0\x06\0\x01\0\0\x0e\x10\0\x16\0\0\0\0\0\x01\0\0\0\x02\0\0\0\x03\0\0\0\x04\0\0\0\x05";

    #[test]
    fn answers_are_valid_for_their_shortest_record() {
        let life = |wire: &[u8]| lifetime(wire, QUESTION.len()).map(|(life, _)| life);
        assert_eq!(life(&answer([1, 0], 0, &[A])), Some(60));
        assert_eq!(life(&answer([2, 0], 0, &[ALIAS, A])), Some(10));
        // The zone's record limits how long a missing name is remembered.
        assert_eq!(life(&answer([0, 1], 3, &[SOA])), Some(5));
        assert_eq!(life(&answer([0, 1], 0, &[SOA])), Some(5));
        for refused in [
            answer([0, 0], 0, &[]),
            answer([0, 0], 3, &[]),
            answer([1, 0], 2, &[A]),
            answer([2, 0], 0, &[A]),
            answer([1, 0], 0, &[&A[..10]]),
            answer([1, 0], 0, &[A, b"x"]),
        ] {
            assert_eq!(life(&refused), None, "{refused:?}");
        }
        let mut truncated = answer([1, 0], 0, &[A]);
        truncated[2] |= 2;
        assert_eq!(life(&truncated), None);
    }

    #[test]
    fn cached_answers_age_and_expire() {
        let mut cache = Cache::default();
        let start = Instant::now();
        let mut query = Query::parse(QUESTION).unwrap();
        cache.keep(&query, &answer([1, 0], 0, &[A]), start);
        query.wire[0] = 0x99;
        let later = start + Duration::from_secs(20);
        let found = cache.find(&query, later).unwrap();
        assert_eq!(found[0], 0x99);
        assert!(found.ends_with(b"\0\0\0\x28\0\x04\x01\x02\x03\x04"));
        assert!(cache
            .find(&query, start + Duration::from_secs(60))
            .is_none());
        // Another type or flag is another question.
        query.wire[3] = 0x10;
        assert!(cache.find(&query, later).is_none());
    }

    #[test]
    fn a_silent_or_failing_server_is_followed_by_the_next_one() {
        let local = || {
            let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let address = socket.local_addr().unwrap();
            (socket, address)
        };
        let (failing, first) = local();
        let (working, second) = local();
        let closed = local().1;
        let upstream = Upstream::fixed(vec![first, closed, second]);
        let poll = super::super::stream::poller().unwrap();
        let mut forwarder = Forwarder::new(&upstream, &poll, 10);
        let client: SocketAddr = "10.0.2.32:5000".parse().unwrap();
        let query = || Query::parse(QUESTION).unwrap();
        assert!(forwarder.ask(query(), client, None).is_none());
        let mut buffer = vec![0; LARGEST];
        let (size, peer) = failing.recv_from(&mut buffer).unwrap();
        assert_eq!(&buffer[..size], QUESTION);
        // A forged answer is ignored.
        let mut forged = answer([1, 0], 0, &[A]);
        forged[0] ^= 1;
        failing.send_to(&forged, peer).unwrap();
        failing.send_to(&answer([0, 0], 2, &[]), peer).unwrap();
        let expected = answer([1, 0], 0, &[A]);
        let reply = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut buffer = [0; 512];
                let (_, peer) = working.recv_from(&mut buffer).unwrap();
                working.send_to(&expected, peer).unwrap();
            });
            let mut events = [libc::epoll_event { events: 0, u64: 0 }; 4];
            loop {
                let count = super::super::stream::wait(&poll, &mut events, 3000).unwrap();
                assert_ne!(count, 0);
                for event in &events[..count] {
                    if let Some(reply) = forwarder.receive(event.u64, &mut buffer) {
                        return reply;
                    }
                }
            }
        });
        assert_eq!(reply, (expected.clone(), client));
        // The next one needs no server.
        assert_eq!(
            forwarder.ask(query(), client, None),
            Some((expected, client))
        );
        assert!(!forwarder.waiting());
    }
}
