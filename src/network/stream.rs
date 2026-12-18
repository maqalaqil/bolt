//! Join pairs of connected TCP sockets. Small messages are copied, bulk data
//! moves through a pipe without entering this process's memory.
use anyhow::{Context, Result};
use std::{
    io,
    net::Ipv4Addr,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const BUFFER: usize = 64 << 10;
const PIPE: usize = 1 << 20;
// Bytes one direction may move before other connections get a turn.
const TURN: usize = 8 << 20;
const THREADS: usize = 8;
/// Waking a sleeping thread takes longer than many replies. While replies
/// arrive within this time, a worker looks for the next one before it sleeps.
const PATIENCE: Duration = Duration::from_micros(50);
/// How long a stopped service's last data may take to reach its clients.
const LAST_WORDS: Duration = Duration::from_secs(10);

pub(super) fn set(fd: &OwnedFd, level: i32, name: i32, value: i32) -> io::Result<()> {
    set_raw(fd, level, name, &value)
}

fn set_raw<T>(fd: &OwnedFd, level: i32, name: i32, value: &T) -> io::Result<()> {
    // SAFETY: the kernel reads exactly the size of this plain value.
    let result = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            level,
            name,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as _,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Close with a reset, as the failed peer of a direct connection would.
pub(super) fn reset(fd: &OwnedFd) {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    let _ = set_raw(fd, libc::SOL_SOCKET, libc::SO_LINGER, &linger);
}

pub(super) fn keep_alive(socket: &OwnedFd) {
    for (level, name, value) in [
        (libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1),
        (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 120),
        (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 30),
    ] {
        let _ = set(socket, level, name, value);
    }
}

pub(super) fn watch(poll: &OwnedFd, fd: i32, token: u64, events: i32) -> io::Result<()> {
    let mut event = libc::epoll_event {
        events: events as u32,
        u64: token,
    };
    // SAFETY: both descriptors and the event stay live during the call.
    if unsafe { libc::epoll_ctl(poll.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &mut event) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Stop watching a socket that stays open.
pub(super) fn forget(poll: &OwnedFd, socket: &OwnedFd) -> io::Result<()> {
    let none = std::ptr::null_mut();
    // SAFETY: both descriptors are live. Removal needs no event.
    super::address::check(unsafe {
        libc::epoll_ctl(
            poll.as_raw_fd(),
            libc::EPOLL_CTL_DEL,
            socket.as_raw_fd(),
            none,
        )
    })
}

pub(super) fn poller() -> io::Result<OwnedFd> {
    // SAFETY: epoll_create1 returns a new descriptor on success.
    let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Wait for events and return how many slots the kernel filled.
pub(super) fn wait(
    poll: &OwnedFd,
    events: &mut [libc::epoll_event],
    timeout: i32,
) -> io::Result<usize> {
    // SAFETY: the kernel fills at most the stated number of events.
    let count = unsafe {
        libc::epoll_wait(
            poll.as_raw_fd(),
            events.as_mut_ptr(),
            events.len() as _,
            timeout,
        )
    };
    if count < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(0);
        }
        return Err(error);
    }
    Ok(count as usize)
}

struct Worker {
    poll: OwnedFd,
    wake: OwnedFd,
    inbox: Mutex<Vec<Order>>,
    load: AtomicUsize,
}

enum Order {
    /// The second socket belongs to this service, if any.
    Join([OwnedFd; 2], Option<Ipv4Addr>),
    /// The service has stopped. Deliver its last data, then close.
    Close(Ipv4Addr),
}

/// A descriptor that wakes a thread from its wait.
pub(super) fn signal() -> io::Result<OwnedFd> {
    // SAFETY: eventfd returns a new descriptor on success.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    super::address::check(fd)?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn raise(signal: &OwnedFd) {
    let one = 1u64;
    // SAFETY: an eventfd accepts exactly one live 64-bit counter.
    unsafe { libc::write(signal.as_raw_fd(), (&raw const one).cast(), 8) };
}

pub(super) fn lower(signal: &OwnedFd) {
    let mut counter = 0u64;
    // SAFETY: an eventfd returns exactly one 64-bit counter.
    unsafe { libc::read(signal.as_raw_fd(), (&raw mut counter).cast(), 8) };
}

impl Worker {
    fn order(&self, order: Order) {
        self.inbox.lock().unwrap().push(order);
        raise(&self.wake);
    }

    fn start() -> Result<Arc<Self>> {
        let worker = Arc::new(Self {
            wake: signal().context("creating a relay signal")?,
            poll: poller()?,
            inbox: Mutex::default(),
            load: AtomicUsize::new(0),
        });
        let wake = worker.wake.as_raw_fd();
        watch(&worker.poll, wake, u64::MAX, libc::EPOLLIN | libc::EPOLLET)?;
        let own = Arc::clone(&worker);
        thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                let error = super::unprivileged()
                    .and_then(|()| Ok(own.run()?))
                    .expect_err("a relay worker never finishes");
                eprintln!("bolt: network relay: {error:#}");
                std::process::exit(125);
            })
            .context("starting a relay thread")?;
        Ok(worker)
    }
}

/// The threads that carry every connection of one helper process. They start
/// as connections need them.
#[derive(Clone)]
pub(super) struct Relay {
    workers: Arc<Mutex<Vec<Arc<Worker>>>>,
    limit: usize,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            workers: Arc::default(),
            // This reads several files, too many for every connection.
            limit: thread::available_parallelism().map_or(1, |n| n.get().min(THREADS)),
        }
    }
}

impl Relay {
    fn worker(&self) -> Result<Arc<Worker>> {
        let mut workers = self.workers.lock().unwrap();
        let idlest = workers
            .iter()
            .min_by_key(|w| w.load.load(Ordering::Relaxed))
            .cloned();
        match idlest {
            Some(worker)
                if workers.len() >= self.limit || worker.load.load(Ordering::Relaxed) == 0 =>
            {
                Ok(worker)
            }
            idlest => match (Worker::start(), idlest) {
                (Ok(worker), _) => {
                    workers.push(Arc::clone(&worker));
                    Ok(worker)
                }
                // One more connection on a busy thread is better than none.
                (Err(_), Some(worker)) => Ok(worker),
                (Err(error), None) => Err(error),
            },
        }
    }

    /// Carry data between two connected, nonblocking sockets until both
    /// directions have ended.
    pub(super) fn join(&self, pair: [OwnedFd; 2], service: Option<Ipv4Addr>) {
        let worker = match self.worker() {
            Ok(worker) => worker,
            Err(error) => {
                eprintln!("bolt: network relay: {error:#}");
                return pair.iter().for_each(reset);
            }
        };
        worker.load.fetch_add(1, Ordering::Relaxed);
        worker.order(Order::Join(pair, service));
    }

    /// End the connections of a service that has stopped. Connections that
    /// join later belong to the next service with the same address.
    pub(super) fn close(&self, service: Ipv4Addr) {
        for worker in self.workers.lock().unwrap().iter() {
            worker.order(Order::Close(service));
        }
    }
}

type Pipe = [OwnedFd; 2];

fn pipe() -> io::Result<Pipe> {
    let mut fds = [-1; 2];
    // SAFETY: pipe2 initializes both descriptors on success.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        // A smaller pipe also works when the account's limit is reached.
        libc::fcntl(fds[1], libc::F_SETPIPE_SZ, PIPE as i32);
        Ok(fds.map(|fd| OwnedFd::from_raw_fd(fd)))
    }
}

/// One direction of a connection. Edge-triggered readiness is remembered
/// until a call reports that it would block.
#[derive(Default)]
struct Lane {
    readable: bool,
    writable: bool,
    /// More than data was reported: an end, an error or an urgent byte. A
    /// short read then does not prove that nothing is left to read.
    special: bool,
    ended: bool,
    closed: bool,
    bulk: bool,
    streak: usize,
    copied: Vec<u8>,
    piped: Option<(Pipe, usize)>,
}

enum Step {
    Moved(usize),
    Blocked,
}

fn outcome(size: isize) -> io::Result<Option<usize>> {
    if size >= 0 {
        return Ok(Some(size as usize));
    }
    let error = io::Error::last_os_error();
    match error.kind() {
        io::ErrorKind::WouldBlock => Ok(None),
        // Nothing here blocks, so an interrupted call made no progress.
        io::ErrorKind::Interrupted => Ok(None),
        _ => Err(error),
    }
}

fn splice(from: &OwnedFd, to: &OwnedFd, len: usize, more: bool) -> io::Result<Option<usize>> {
    let more = if more { libc::SPLICE_F_MORE } else { 0 };
    // SAFETY: live descriptors and no offsets.
    outcome(unsafe {
        libc::splice(
            from.as_raw_fd(),
            std::ptr::null_mut(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            len,
            libc::SPLICE_F_MOVE | libc::SPLICE_F_NONBLOCK | more,
        )
    })
}

/// Buffers that a worker shares between connections while none is stalled.
struct Scratch {
    buffer: Vec<u8>,
    pipes: Vec<Pipe>,
}

impl Lane {
    fn send(&mut self, to: &OwnedFd, data: &[u8]) -> io::Result<usize> {
        // SAFETY: the live buffer is passed with its exact length.
        let size = unsafe {
            libc::send(
                to.as_raw_fd(),
                data.as_ptr().cast(),
                data.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        let sent = outcome(size)?;
        self.writable = sent.is_some();
        Ok(sent.unwrap_or(0))
    }

    /// Deliver what an earlier step could not.
    fn flush(&mut self, to: &OwnedFd, scratch: &mut Scratch) -> io::Result<bool> {
        if !self.copied.is_empty() {
            let pending = std::mem::take(&mut self.copied);
            let sent = self.send(to, &pending)?;
            if sent < pending.len() {
                self.copied = pending[sent..].to_vec();
                return Ok(false);
            }
        }
        if let Some((pipe, mut left)) = self.piped.take() {
            while left > 0 {
                let Some(size) = splice(&pipe[0], to, left, false)? else {
                    self.writable = false;
                    self.piped = Some((pipe, left));
                    return Ok(false);
                };
                left -= size;
            }
            scratch.pipes.push(pipe);
        }
        Ok(true)
    }

    fn step(&mut self, from: &OwnedFd, to: &OwnedFd, scratch: &mut Scratch) -> io::Result<Step> {
        if self.closed || (!self.writable && !self.ended) {
            return Ok(Step::Blocked);
        }
        if !self.flush(to, scratch)? {
            return Ok(Step::Blocked);
        }
        if self.ended {
            self.closed = true;
            // SAFETY: a live socket. Failure means that the peer is gone.
            unsafe { libc::shutdown(to.as_raw_fd(), libc::SHUT_WR) };
            return Ok(Step::Blocked);
        }
        if !self.readable {
            return Ok(Step::Blocked);
        }
        if self.bulk {
            return self.move_pages(from, to, scratch);
        }
        // SAFETY: the kernel writes at most the stated length.
        let size = unsafe {
            libc::recv(
                from.as_raw_fd(),
                scratch.buffer.as_mut_ptr().cast(),
                BUFFER,
                0,
            )
        };
        let Some(size) = outcome(size)? else {
            self.readable = false;
            return Ok(Step::Blocked);
        };
        if size == 0 {
            self.ended = true;
            return Ok(Step::Moved(0));
        }
        if size == BUFFER {
            self.bulk = true;
        } else if !self.special {
            // The buffer had room for more, so later data is a new event.
            self.readable = false;
        }
        let sent = self.send(to, &scratch.buffer[..size])?;
        if sent < size {
            self.copied = scratch.buffer[sent..size].to_vec();
        }
        Ok(Step::Moved(size))
    }

    fn move_pages(
        &mut self,
        from: &OwnedFd,
        to: &OwnedFd,
        scratch: &mut Scratch,
    ) -> io::Result<Step> {
        let pipe = match scratch.pipes.pop() {
            Some(pipe) => pipe,
            None => pipe()?,
        };
        let Some(size) = splice(from, &pipe[1], PIPE, false)? else {
            scratch.pipes.push(pipe);
            self.readable = false;
            // Go back to copying once messages are small again.
            self.bulk = std::mem::take(&mut self.streak) >= BUFFER;
            return Ok(Step::Blocked);
        };
        if size == 0 {
            scratch.pipes.push(pipe);
            self.ended = true;
            return Ok(Step::Moved(0));
        }
        self.streak += size;
        self.piped = Some((pipe, size));
        self.flush(to, scratch)?;
        Ok(Step::Moved(size))
    }
}

struct Pair {
    sockets: [OwnedFd; 2],
    lanes: [Lane; 2],
    service: Option<Ipv4Addr>,
    /// Set once the service has stopped.
    deadline: Option<Instant>,
}

impl Pair {
    fn ready(&mut self, side: usize, events: i32) {
        let failed = libc::EPOLLHUP | libc::EPOLLERR;
        if events & (libc::EPOLLIN | libc::EPOLLRDHUP | failed) != 0 {
            self.lanes[side].readable = true;
        }
        if events & (libc::EPOLLRDHUP | libc::EPOLLPRI | failed) != 0 {
            self.lanes[side].special = true;
        }
        if events & (libc::EPOLLOUT | failed) != 0 {
            self.lanes[1 - side].writable = true;
        }
    }

    /// Move data until both directions block. True asks for another turn.
    fn advance(&mut self, scratch: &mut Scratch) -> io::Result<bool> {
        let mut again = false;
        for (index, lane) in self.lanes.iter_mut().enumerate() {
            let (from, to) = (&self.sockets[index], &self.sockets[1 - index]);
            let mut moved = 0;
            while let Step::Moved(size) = lane.step(from, to, scratch)? {
                moved += size;
                if moved >= TURN {
                    again = true;
                    break;
                }
            }
        }
        Ok(again)
    }

    fn finished(&self) -> bool {
        // Nobody reads what a client still sends to a stopped service.
        let [to_service, from_service] = &self.lanes;
        from_service.closed && (to_service.closed || self.deadline.is_some())
    }
}

/// Wait for events, without sleeping at first if that paid off last time.
pub(super) fn attend(
    poll: &OwnedFd,
    events: &mut [libc::epoll_event],
    eager: &mut bool,
    timeout: i32,
) -> io::Result<usize> {
    let start = Instant::now();
    while *eager {
        let count = wait(poll, events, 0)?;
        if count > 0 {
            return Ok(count);
        }
        *eager = start.elapsed() < PATIENCE;
        thread::yield_now();
    }
    let start = Instant::now();
    let count = wait(poll, events, timeout)?;
    *eager = start.elapsed() < PATIENCE;
    Ok(count)
}

impl Worker {
    fn run(&self) -> io::Result<()> {
        let mut pairs: Vec<Option<Pair>> = Vec::new();
        let mut free = Vec::new();
        let mut busy: Vec<usize> = Vec::new();
        let mut scratch = Scratch {
            buffer: vec![0; BUFFER],
            pipes: Vec::new(),
        };
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
        let mut eager = false;
        // Connections of stopped services.
        let mut closing = 0usize;
        loop {
            let count = if !busy.is_empty() {
                wait(&self.poll, &mut events, 0)?
            } else if closing > 0 {
                wait(&self.poll, &mut events, 1000)?
            } else {
                attend(&self.poll, &mut events, &mut eager, -1)?
            };
            let mut turn = std::mem::take(&mut busy);
            let mut ended = Vec::new();
            if closing > 0 {
                let now = Instant::now();
                let late = |p: &Pair| p.deadline.is_some_and(|end| end < now);
                for (index, slot) in pairs.iter_mut().enumerate() {
                    if let Some(pair) = slot.take_if(|p| late(p)) {
                        pair.sockets.iter().for_each(reset);
                        ended.push(index);
                        closing -= 1;
                        self.load.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
            let mut arrivals = false;
            for event in &events[..count] {
                let token = event.u64;
                if token == u64::MAX {
                    arrivals = true;
                    continue;
                }
                let (index, side) = ((token >> 1) as usize, (token & 1) as usize);
                if let Some(pair) = &mut pairs[index] {
                    pair.ready(side, event.events as i32);
                    if !turn.contains(&index) {
                        turn.push(index);
                    }
                }
            }
            for index in turn {
                let Some(pair) = &mut pairs[index] else {
                    continue;
                };
                match pair.advance(&mut scratch) {
                    Ok(again) if !pair.finished() => {
                        if again {
                            busy.push(index);
                        }
                        continue;
                    }
                    Ok(_) => (),
                    Err(_) => pair.sockets.iter().for_each(reset),
                }
                closing -= usize::from(pair.deadline.is_some());
                pairs[index] = None;
                ended.push(index);
                self.load.fetch_sub(1, Ordering::Relaxed);
            }
            scratch.pipes.truncate(4);
            // Slots are reused only after this turn's events are handled.
            free.append(&mut ended);
            if arrivals {
                lower(&self.wake);
                for order in std::mem::take(&mut *self.inbox.lock().unwrap()) {
                    match order {
                        Order::Join(sockets, service) => {
                            self.adopt(sockets, service, &mut pairs, &mut free);
                        }
                        Order::Close(service) => {
                            let end = Instant::now() + LAST_WORDS;
                            for (index, pair) in pairs.iter_mut().enumerate() {
                                let Some(pair) = pair else { continue };
                                if pair.service == Some(service) && pair.deadline.is_none() {
                                    pair.deadline = Some(end);
                                    closing += 1;
                                    busy.push(index);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn adopt(
        &self,
        sockets: [OwnedFd; 2],
        service: Option<Ipv4Addr>,
        pairs: &mut Vec<Option<Pair>>,
        free: &mut Vec<usize>,
    ) {
        let index = free.pop().unwrap_or_else(|| {
            pairs.push(None);
            pairs.len() - 1
        });
        let events =
            libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLPRI | libc::EPOLLRDHUP | libc::EPOLLET;
        let added = (0..2).try_for_each(|side| {
            let token = (index as u64) << 1 | side as u64;
            watch(&self.poll, sockets[side].as_raw_fd(), token, events)
        });
        if added.is_err() {
            sockets.iter().for_each(reset);
            free.push(index);
            self.load.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        pairs[index] = Some(Pair {
            sockets,
            lanes: Default::default(),
            service,
            deadline: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpListener, TcpStream},
        time::Duration,
    };

    fn connection() -> (TcpStream, OwnedFd) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let (server, _) = listener.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        (client, server.into())
    }

    fn joined(relay: &Relay) -> (TcpStream, TcpStream) {
        let ((left, a), (right, b)) = (connection(), connection());
        relay.join([a, b], None);
        (left, right)
    }

    /// Both ends delay their acknowledgements on purpose. A published port
    /// whose relay waits for them adds 40 ms to every message that arrives in
    /// two parts.
    #[test]
    fn the_relay_never_waits_for_acknowledgements() {
        const ROUNDS: u32 = 25;
        fn expect(socket: &mut TcpStream, message: &[u8]) {
            let mut got = Vec::new();
            while got.len() < message.len() {
                let off = 0i32;
                // SAFETY: the option is one integer that outlives the call.
                let set = unsafe {
                    libc::setsockopt(
                        socket.as_raw_fd(),
                        libc::IPPROTO_TCP,
                        libc::TCP_QUICKACK,
                        (&raw const off).cast(),
                        size_of::<i32>() as libc::socklen_t,
                    )
                };
                assert_eq!(set, 0);
                let mut part = [0; 64];
                let n = socket.read(&mut part).unwrap();
                assert!(n > 0, "the relay closed the connection");
                got.extend_from_slice(&part[..n]);
            }
            assert_eq!(got, message);
        }
        fn send(socket: &mut TcpStream, parts: [&[u8]; 2]) {
            socket.write_all(parts[0]).unwrap();
            // Lets the relay pass on the first part by itself.
            thread::sleep(Duration::from_millis(1));
            socket.write_all(parts[1]).unwrap();
        }
        let relay = Relay::default();
        let ((mut client, a), (mut server, b)) = (connection(), connection());
        for socket in [&a, &b] {
            super::super::publish::immediate(socket);
        }
        relay.join([a, b], None);
        client.set_nodelay(true).unwrap();
        server.set_nodelay(true).unwrap();
        let start = Instant::now();
        let service = thread::spawn(move || {
            for _ in 0..ROUNDS {
                expect(&mut server, b"GET /page");
                send(&mut server, [b"head ", b"body"]);
            }
        });
        for _ in 0..ROUNDS {
            send(&mut client, [b"GET ", b"/page"]);
            expect(&mut client, b"head body");
        }
        let spent = start.elapsed();
        service.join().unwrap();
        // One direction alone would add 40 ms to each round.
        assert!(spent < Duration::from_millis(40) * ROUNDS, "{spent:?}");
    }

    #[test]
    fn messages_and_half_closed_streams_cross_in_both_directions() {
        let relay = Relay::default();
        let (mut left, mut right) = joined(&relay);
        let mut buffer = [0; 5];
        for _ in 0..3 {
            left.write_all(b"hello").unwrap();
            right.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"hello");
            right.write_all(b"reply").unwrap();
            left.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"reply");
        }
        left.write_all(b"last").unwrap();
        left.shutdown(Shutdown::Write).unwrap();
        let mut rest = String::new();
        right.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "last");
        right.write_all(b"after").unwrap();
        drop(right);
        rest.clear();
        left.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "after");
    }

    #[test]
    fn data_around_an_urgent_byte_and_before_an_end_arrives() {
        let relay = Relay::default();
        for _ in 0..50 {
            let (mut left, mut right) = joined(&relay);
            left.write_all(b"before").unwrap();
            // SAFETY: a live socket and one live byte.
            let sent =
                unsafe { libc::send(left.as_raw_fd(), b"!".as_ptr().cast(), 1, libc::MSG_OOB) };
            assert_eq!(sent, 1);
            left.write_all(b"after").unwrap();
            let mut data = [0; 11];
            right.read_exact(&mut data).unwrap();
            assert_eq!(&data, b"beforeafter");
            left.write_all(b"end").unwrap();
            drop(left);
            let mut rest = String::new();
            right.read_to_string(&mut rest).unwrap();
            assert_eq!(rest, "end");
        }
    }

    #[test]
    fn bulk_data_survives_slow_readers_and_concurrent_streams() {
        let relay = Relay::default();
        let streams: Vec<_> = (0..4u8)
            .map(|seed| {
                let (mut left, mut right) = joined(&relay);
                let byte = move |i: usize| (i.wrapping_mul(31) >> 3) as u8 ^ seed;
                const TOTAL: usize = 24 << 20;
                let writer = thread::spawn(move || {
                    let data: Vec<u8> = (0..TOTAL).map(byte).collect();
                    for part in data.chunks(700_001) {
                        left.write_all(part).unwrap();
                    }
                });
                thread::spawn(move || {
                    let mut data = Vec::new();
                    let mut part = vec![0; 300_007];
                    loop {
                        let size = right.read(&mut part).unwrap();
                        if size == 0 {
                            break;
                        }
                        data.extend_from_slice(&part[..size]);
                        if data.len() % 5 == 0 {
                            thread::sleep(Duration::from_micros(200));
                        }
                    }
                    writer.join().unwrap();
                    assert_eq!(data.len(), TOTAL);
                    assert!(data.iter().enumerate().all(|(i, b)| *b == byte(i)));
                })
            })
            .collect();
        for stream in streams {
            stream.join().unwrap();
        }
    }

    #[test]
    fn a_reset_reaches_the_other_peer() {
        let relay = Relay::default();
        let (left, mut right) = joined(&relay);
        let left = OwnedFd::from(left);
        reset(&left);
        drop(left);
        let error = right.read(&mut [0]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }
}
