//! Host sockets for a helper that lives in a private network. A socket keeps
//! the network namespace of the thread that created it, so one thread stays
//! in the host's namespace and keeps a few unconnected sockets ready.
use anyhow::{Context, Result};
use std::{
    io,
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
    /// The same transport for a resolver with an IPv6 address.
    pub(super) fn v6(self) -> Self {
        Self(libc::AF_INET6, self.1, self.2)
    }
}

const READY: usize = 32;
const LOW: usize = 16;

enum Request {
    Refill,
    Open(Kind, mpsc::Sender<io::Result<OwnedFd>>),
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
        let (reply, answer) = mpsc::channel();
        let closed = || io::Error::other("host socket thread stopped");
        self.requests
            .send(Request::Open(kind, reply))
            .map_err(|_| closed())?;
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
