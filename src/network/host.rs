//! Host sockets for a helper that lives in a private network. A socket keeps
//! the network namespace of the thread that created it, so one thread stays
//! in the host's namespace and keeps a few unconnected sockets ready.
use super::address::Raw;
use anyhow::{Context, Result};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    os::fd::{FromRawFd, OwnedFd},
    sync::{mpsc, Arc, Mutex},
    thread,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Kind(i32, i32, i32);

pub(super) const TCP: Kind = Kind(libc::AF_INET, libc::SOCK_STREAM, 0);
pub(super) const UDP: Kind = Kind(libc::AF_INET, libc::SOCK_DGRAM, 0);
pub(super) const PING: Kind = Kind(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP);

impl Kind {
    /// The same transport for an address of either family.
    pub(super) fn reach(self, address: IpAddr) -> Self {
        match (address, self.2) {
            (IpAddr::V4(_), _) => self,
            (IpAddr::V6(_), libc::IPPROTO_ICMP) => {
                Self(libc::AF_INET6, self.1, libc::IPPROTO_ICMPV6)
            }
            (IpAddr::V6(_), _) => Self(libc::AF_INET6, self.1, self.2),
        }
    }
}

const READY: usize = 32;
const LOW: usize = 16;

enum Request {
    Refill,
    Open(Kind, mpsc::Sender<io::Result<OwnedFd>>),
    Address(mpsc::Sender<io::Result<Ipv4Addr>>),
}

#[derive(Default)]
struct Stock {
    ready: [Vec<OwnedFd>; 2],
    refilling: bool,
}

#[derive(Clone)]
pub(super) struct Host {
    requests: mpsc::Sender<Request>,
    stock: Arc<Mutex<Stock>>,
}

fn open(kind: Kind) -> io::Result<OwnedFd> {
    let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    // SAFETY: socket returns a new descriptor on success.
    let fd = unsafe { libc::socket(kind.0, kind.1 | flags, kind.2) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The address of this machine that other machines see. Connecting a
/// datagram socket selects the route and sends nothing.
fn own_address() -> io::Result<Ipv4Addr> {
    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        socket.local_addr()
    });
    match route.map(|address| address.ip()) {
        Ok(IpAddr::V4(ip)) if !ip.is_loopback() => Ok(ip),
        // Without a default route, use any interface but loopback.
        _ => interface_address().ok_or_else(|| io::Error::from_raw_os_error(libc::ENETUNREACH)),
    }
}

fn interface_address() -> Option<Ipv4Addr> {
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: the list stays allocated until freeifaddrs. Each address is
    // read according to its family.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return None;
        }
        let mut found = None;
        let mut next = first;
        while let Some(entry) = next.as_ref().filter(|_| found.is_none()) {
            next = entry.ifa_next;
            let up = entry.ifa_flags & libc::IFF_UP as u32 != 0;
            found = match entry.ifa_addr.as_ref() {
                Some(address) if up && i32::from(address.sa_family) == libc::AF_INET => {
                    Raw::read(entry.ifa_addr).and_then(|address| match address {
                        SocketAddr::V4(address) => Some(*address.ip()),
                        SocketAddr::V6(_) => None,
                    })
                }
                _ => None,
            }
            .filter(|ip| !ip.is_loopback());
        }
        libc::freeifaddrs(first);
        found
    }
}

impl Host {
    /// Start in the host's network namespace, before the caller leaves it.
    pub(super) fn start() -> Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let stock = Arc::new(Mutex::new(Stock::default()));
        let host = Self {
            requests,
            stock: Arc::clone(&stock),
        };
        thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || {
                // Creating and connecting sockets needs no privilege here.
                if let Err(error) = super::unprivileged() {
                    eprintln!("bolt: restricting host sockets: {error:#}");
                    std::process::exit(125);
                }
                for request in incoming {
                    match request {
                        Request::Open(kind, reply) => {
                            let _ = reply.send(open(kind));
                        }
                        Request::Address(reply) => {
                            let _ = reply.send(own_address());
                        }
                        Request::Refill => refill(&stock),
                    }
                }
            })
            .context("starting the host socket thread")?;
        let _ = host.requests.send(Request::Refill);
        Ok(host)
    }

    pub(super) fn socket(&self, kind: Kind) -> io::Result<OwnedFd> {
        if let Some(slot) = [TCP, UDP].iter().position(|k| *k == kind) {
            let mut stock = self.stock.lock().unwrap();
            let socket = stock.ready[slot].pop();
            if stock.ready[slot].len() < LOW && !stock.refilling {
                stock.refilling = true;
                let _ = self.requests.send(Request::Refill);
            }
            if let Some(socket) = socket {
                return Ok(socket);
            }
        }
        self.ask(|reply| Request::Open(kind, reply))
    }

    /// The host's own address. It can change, so ask for each connection.
    pub(super) fn address(&self) -> io::Result<Ipv4Addr> {
        self.ask(Request::Address)
    }

    fn ask<T>(
        &self,
        request: impl FnOnce(mpsc::Sender<io::Result<T>>) -> Request,
    ) -> io::Result<T> {
        let (reply, answer) = mpsc::channel();
        let closed = || io::Error::other("host socket thread stopped");
        self.requests.send(request(reply)).map_err(|_| closed())?;
        answer.recv().map_err(|_| closed())?
    }
}

fn refill(stock: &Mutex<Stock>) {
    for (slot, kind) in [TCP, UDP].into_iter().enumerate() {
        let missing = READY.saturating_sub(stock.lock().unwrap().ready[slot].len());
        // Without free descriptors the next caller gets the exact error.
        let fresh: Vec<_> = (0..missing).map_while(|_| open(kind).ok()).collect();
        stock.lock().unwrap().ready[slot].extend(fresh);
    }
    stock.lock().unwrap().refilling = false;
}
