//! Carry published host ports into a private network. One thread accepts
//! the connections and datagrams for every service of the network.
use super::{
    address::{self, connect},
    bridge,
    datagram::{self, Received},
    outbound::{send, transparent},
    packet,
    ports::{Bound, Protocol},
    stream::{self, reset, set, watch, Relay},
    subnet::Subnet,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    os::fd::{AsRawFd, OwnedFd},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const WAKE: u64 = 0;
const CONVERSATIONS: usize = 4096;
const CONNECT: Duration = Duration::from_secs(10);
const UNANSWERED: Duration = Duration::from_secs(30);
const ANSWERED: Duration = Duration::from_secs(180);

enum Change {
    Open(Ipv4Addr, Vec<Bound>),
    Close(Ipv4Addr, mpsc::Sender<()>),
}

struct Shared {
    wake: OwnedFd,
    changes: Mutex<Vec<Change>>,
}

/// The published ports of one network. Their thread starts with the first.
pub(super) struct Publisher {
    relay: Relay,
    real: Option<Subnet>,
    shared: Option<Arc<Shared>>,
}

impl Publisher {
    /// With `real`, services in this subnet see their clients' addresses.
    /// Replies have to return through the calling thread's network namespace.
    pub(super) fn new(relay: Relay, real: Option<Subnet>) -> Self {
        Self {
            relay,
            real,
            shared: None,
        }
    }

    fn change(&self, shared: &Shared, change: Change) {
        shared.changes.lock().unwrap().push(change);
        stream::raise(&shared.wake);
    }

    /// Serve these sockets. Services are known by their address.
    pub(super) fn open(&mut self, service: Ipv4Addr, ports: Vec<Bound>) -> Result<()> {
        if self.shared.is_none() {
            let mut doors = Doors::new(self.relay.clone(), self.real)?;
            let shared = Arc::clone(&doors.shared);
            thread::Builder::new()
                .stack_size(256 << 10)
                .spawn(move || {
                    let error = doors.serve().expect_err("a publisher never finishes");
                    eprintln!("bolt: published ports: {error}");
                    std::process::exit(125);
                })
                .context("starting the publisher")?;
            self.shared = Some(shared);
        }
        let shared = self.shared.as_ref().expect("started above");
        self.change(shared, Change::Open(service, ports));
        Ok(())
    }

    /// Returns once the ports are free again. Connections of the service may
    /// still deliver its last data.
    pub(super) fn close(&self, service: Ipv4Addr) {
        if let Some(shared) = &self.shared {
            let (done, wait) = mpsc::channel();
            self.change(shared, Change::Close(service, done));
            let _ = wait.recv();
        }
    }
}

/// Serve a fixed set of ports on the calling thread.
/// Both ends already decided how to cut their data into packets. Waiting for
/// an acknowledgement here would add 40 ms to a message sent in two parts.
pub(super) fn immediate(socket: &OwnedFd) {
    let _ = set(socket, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
}

pub(super) fn serve(services: Vec<(Ipv4Addr, Vec<Bound>)>, real: Option<Subnet>) -> Result<()> {
    let mut doors = Doors::new(Relay::default(), real)?;
    for (service, ports) in services {
        for port in ports {
            doors.open(service, port)?;
        }
    }
    Ok(doors.serve()?)
}

enum Entry {
    Listener {
        service: Ipv4Addr,
        target: SocketAddrV4,
        socket: OwnedFd,
    },
    /// Waits for the service to accept.
    Connecting {
        service: Ipv4Addr,
        client: OwnedFd,
        server: OwnedFd,
        since: Instant,
    },
    Datagrams {
        service: Ipv4Addr,
        target: SocketAddrV4,
        socket: OwnedFd,
    },
    /// The service's side of one UDP client.
    Conversation {
        service: Ipv4Addr,
        key: Key,
        server: OwnedFd,
        used: Instant,
        answered: bool,
    },
}

/// Host socket, client and the host address that it used.
type Key = (u64, SocketAddr, IpAddr);

impl Entry {
    fn service(&self) -> Ipv4Addr {
        match self {
            Self::Listener { service, .. }
            | Self::Connecting { service, .. }
            | Self::Datagrams { service, .. }
            | Self::Conversation { service, .. } => *service,
        }
    }
}

/// True for clients whose replies return through the bridge.
fn outside(subnet: Subnet, client: Ipv4Addr) -> bool {
    packet::routable(client) && !subnet.contains(client)
}

struct Doors {
    shared: Arc<Shared>,
    relay: Relay,
    real: Option<Subnet>,
    poll: OwnedFd,
    next: u64,
    entries: HashMap<u64, Entry>,
    conversations: HashMap<Key, u64>,
    buffer: Vec<u8>,
}

impl Doors {
    fn new(relay: Relay, real: Option<Subnet>) -> Result<Self> {
        bridge::raise_descriptor_limit();
        let wake = stream::signal().context("creating a publisher signal")?;
        let poll = stream::poller()?;
        watch(&poll, wake.as_raw_fd(), WAKE, libc::EPOLLIN)?;
        Ok(Self {
            shared: Arc::new(Shared {
                wake,
                changes: Mutex::default(),
            }),
            relay,
            real,
            poll,
            next: WAKE + 1,
            entries: HashMap::new(),
            conversations: HashMap::new(),
            buffer: vec![0; 65536],
        })
    }

    fn serve(&mut self) -> io::Result<()> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 128];
        let mut swept = Instant::now();
        loop {
            let timed = self
                .entries
                .values()
                .any(|e| matches!(e, Entry::Connecting { .. } | Entry::Conversation { .. }));
            let count = stream::wait(&self.poll, &mut events, if timed { 2000 } else { -1 })?;
            for event in &events[..count] {
                let token = event.u64;
                self.handle(token)?;
            }
            let now = Instant::now();
            if timed && now.duration_since(swept) > Duration::from_secs(2) {
                swept = now;
                self.sweep(now);
            }
        }
    }

    fn handle(&mut self, token: u64) -> io::Result<()> {
        if token == WAKE {
            self.apply();
            return Ok(());
        }
        match self.entries.get(&token) {
            Some(Entry::Listener { .. }) => self.accept(token),
            Some(Entry::Connecting { .. }) => {
                self.connected(token);
                Ok(())
            }
            Some(Entry::Datagrams { .. }) => self.datagrams(token),
            Some(Entry::Conversation { .. }) => {
                self.answers(token);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn insert(&mut self, entry: Entry, fd: i32, events: i32) -> io::Result<u64> {
        let token = self.next;
        watch(&self.poll, fd, token, events)?;
        self.next += 1;
        self.entries.insert(token, entry);
        Ok(token)
    }

    fn remove(&mut self, token: u64) -> Option<Entry> {
        let entry = self.entries.remove(&token)?;
        if let Entry::Conversation { key, .. } = &entry {
            self.conversations.remove(key);
        }
        Some(entry)
    }

    fn apply(&mut self) {
        stream::lower(&self.shared.wake);
        let changes = std::mem::take(&mut *self.shared.changes.lock().unwrap());
        for change in changes {
            match change {
                Change::Close(service, done) => {
                    let of = |e: &Entry| e.service() == service;
                    let gone = self.entries.iter().filter(|(_, e)| of(e));
                    let gone: Vec<u64> = gone.map(|(token, _)| *token).collect();
                    for token in gone {
                        match self.remove(token) {
                            Some(Entry::Connecting { client, .. }) => reset(&client),
                            Some(Entry::Listener { socket, .. }) => {
                                // A forked helper can still hold the same listener.
                                // Unregister and stop it before acknowledging close.
                                let _ = stream::forget(&self.poll, &socket);
                                // SAFETY: this listener is no longer served.
                                unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
                            }
                            _ => (),
                        }
                    }
                    self.relay.close(service);
                    let _ = done.send(());
                }
                Change::Open(service, ports) => {
                    for port in ports {
                        if let Err(error) = self.open(service, port) {
                            eprintln!("bolt: publishing a port: {error}");
                        }
                    }
                }
            }
        }
    }

    fn open(&mut self, service: Ipv4Addr, port: Bound) -> io::Result<()> {
        let target = SocketAddrV4::new(service, port.target);
        let (fd, socket) = (port.socket.as_raw_fd(), port.socket);
        let entry = match port.protocol {
            Protocol::Tcp => Entry::Listener {
                service,
                target,
                socket,
            },
            Protocol::Udp => Entry::Datagrams {
                service,
                target,
                socket,
            },
        };
        self.insert(entry, fd, libc::EPOLLIN).map(drop)
    }

    /// A socket towards a service. It carries the client's address if the
    /// service can reply to that address through this namespace.
    fn toward(&self, kind: i32, client: IpAddr) -> io::Result<OwnedFd> {
        match client {
            IpAddr::V4(ip) if self.real.is_some_and(|subnet| outside(subnet, ip)) => {
                transparent(kind, SocketAddrV4::new(ip, 0))
            }
            _ => address::socket(libc::AF_INET, kind, 0),
        }
    }

    fn sweep(&mut self, now: Instant) {
        let late = |entry: &Entry| match entry {
            Entry::Connecting { since, .. } => now.duration_since(*since) > CONNECT,
            Entry::Conversation { used, answered, .. } => {
                now.duration_since(*used) > if *answered { ANSWERED } else { UNANSWERED }
            }
            _ => false,
        };
        let gone = self.entries.iter().filter(|(_, e)| late(e));
        let gone: Vec<u64> = gone.map(|(token, _)| *token).collect();
        for token in gone {
            if let Some(Entry::Connecting { client, .. }) = self.remove(token) {
                reset(&client);
            }
        }
    }

    fn accept(&mut self, token: u64) -> io::Result<()> {
        for _ in 0..64 {
            let Some(Entry::Listener {
                service,
                target,
                socket,
            }) = self.entries.get(&token)
            else {
                return Ok(());
            };
            let (service, target) = (*service, *target);
            let Some((client, address)) = address::accept(socket)? else {
                return Ok(());
            };
            let Ok(server) = self.toward(libc::SOCK_STREAM, address.ip()) else {
                reset(&client);
                continue;
            };
            for socket in [&client, &server] {
                immediate(socket);
            }
            if let Err(error) = connect(&server, target) {
                if error.raw_os_error() != Some(libc::EINPROGRESS) {
                    reset(&client);
                    continue;
                }
            }
            let fd = server.as_raw_fd();
            let entry = Entry::Connecting {
                service,
                client,
                server,
                since: Instant::now(),
            };
            self.insert(entry, fd, libc::EPOLLOUT)?;
        }
        Ok(())
    }

    fn connected(&mut self, token: u64) {
        let Some(Entry::Connecting {
            service,
            client,
            server,
            ..
        }) = self.remove(token)
        else {
            return;
        };
        // A relay thread takes the socket over.
        let _ = stream::forget(&self.poll, &server);
        match address::connected(&server) {
            Ok(()) => {
                // Notice a vanished client even if neither program sends data.
                stream::keep_alive(&client);
                self.relay.join([client, server], Some(service));
            }
            Err(_) => reset(&client),
        }
    }

    /// Datagrams from clients.
    fn datagrams(&mut self, token: u64) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut result = Ok(());
        for _ in 0..64 {
            let Some(Entry::Datagrams { socket, .. }) = self.entries.get(&token) else {
                break;
            };
            match datagram::receive(socket, &mut buffer) {
                Ok(Some(Received { size, from, to })) => {
                    if let Some(token) = self.converse((token, from, to)) {
                        if let Some(Entry::Conversation { server, used, .. }) =
                            self.entries.get_mut(&token)
                        {
                            *used = Instant::now();
                            send(server, &buffer[..size]);
                        }
                    }
                }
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

    fn converse(&mut self, key: Key) -> Option<u64> {
        if let Some(token) = self.conversations.get(&key) {
            return Some(*token);
        }
        let Some(Entry::Datagrams {
            service, target, ..
        }) = self.entries.get(&key.0)
        else {
            return None;
        };
        let (service, target) = (*service, *target);
        if self.conversations.len() >= CONVERSATIONS {
            let used = |token: &u64| match self.entries.get(token) {
                Some(Entry::Conversation { used, .. }) => Some(*used),
                _ => None,
            };
            let oldest = self.conversations.values().min_by_key(|t| used(t)).copied();
            self.remove(oldest?);
        }
        let server = self.toward(libc::SOCK_DGRAM, key.1.ip()).ok()?;
        connect(&server, target).ok()?;
        let fd = server.as_raw_fd();
        let entry = Entry::Conversation {
            service,
            key,
            server,
            used: Instant::now(),
            answered: false,
        };
        let token = self.insert(entry, fd, libc::EPOLLIN).ok()?;
        self.conversations.insert(key, token);
        Some(token)
    }

    /// Datagrams from a service to one client.
    fn answers(&mut self, token: u64) {
        let mut buffer = std::mem::take(&mut self.buffer);
        for _ in 0..64 {
            let Some(Entry::Conversation {
                key,
                server,
                used,
                answered,
                ..
            }) = self.entries.get_mut(&token)
            else {
                break;
            };
            let Ok(size) = datagram::read(server, &mut buffer) else {
                break;
            };
            (*used, *answered) = (Instant::now(), true);
            let (door, client, local) = *key;
            if let Some(Entry::Datagrams { socket, .. }) = self.entries.get(&door) {
                datagram::reply(socket, &buffer[..size], client, local);
            }
        }
        self.buffer = buffer;
    }
}
