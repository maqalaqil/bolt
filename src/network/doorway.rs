//! Host ports that lead into the network of a container that already runs.
//! One helper joins that network once and serves every port it receives
//! later, so ports can follow what happens inside the container, such as the
//! LoadBalancer services of `bolt k8s`.
use super::{
    api::enter,
    claim::Claim,
    control::{self, Order},
    guard_parent, isolate,
    ports::{Bound, Protocol},
    publish::Publisher,
    stream::Relay,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::{Duration, Instant},
};

const PROBE: Duration = Duration::from_millis(50);
const PROBE_LIMIT: Duration = Duration::from_secs(5);

/// The helper ends with this value, and with the process that made it.
pub(crate) struct Doorway {
    control: UnixStream,
    helper: libc::pid_t,
    // The child receives sockets only. Keep external host reservations here
    // until it acknowledges withdrawal of all ports for the service.
    claims: HashMap<Ipv4Addr, Vec<Claim>>,
}

impl Doorway {
    /// Start a helper in the network of the process behind `target`.
    /// Call it while the calling process has a single thread.
    pub(crate) fn open(target: OwnedFd) -> Result<Self> {
        let (ours, theirs) = UnixStream::pair().context("starting a port helper")?;
        let parent = std::process::id();
        // SAFETY: the caller has one thread. The child never returns to
        // caller code and closes every descriptor it does not need.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("starting a port helper");
        }
        if pid == 0 {
            drop(ours);
            let code = match serve(parent, target, theirs) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("bolt: port helper: {error:#}");
                    125
                }
            };
            // SAFETY: leaves the forked child without running destructors
            // that belong to the parent.
            unsafe { libc::_exit(code) }
        }
        Ok(Self {
            control: ours,
            helper: pid,
            claims: HashMap::new(),
        })
    }

    /// Serve these host sockets toward `service` inside the container. The
    /// target port of each socket is the port there.
    pub(crate) fn serve(&mut self, service: Ipv4Addr, ports: Vec<Bound>) -> Result<()> {
        control::open(&mut self.control, service, &ports)?;
        for claim in ports.into_iter().filter_map(|port| port.claim) {
            self.claims.entry(service).or_default().push(claim);
        }
        Ok(())
    }

    /// Close every port toward `service`.
    pub(crate) fn release(&mut self, service: Ipv4Addr) -> Result<()> {
        control::give(&mut self.control, &Order::Withdraw(service), &[])?;
        self.claims.remove(&service);
        Ok(())
    }
}

impl Drop for Doorway {
    fn drop(&mut self) {
        // SAFETY: our own unreaped child, so the PID still names it.
        unsafe {
            libc::kill(self.helper, libc::SIGKILL);
            libc::waitpid(self.helper, std::ptr::null_mut(), 0);
        }
    }
}

fn serve(parent: u32, target: OwnedFd, mut control: UnixStream) -> Result<()> {
    let mut keep = [target.as_raw_fd(), control.as_raw_fd()];
    keep.sort_unstable();
    isolate(parent, keep)?;
    if !enter(&target)? {
        return Ok(());
    }
    drop(target);
    crate::runtime::drop_capabilities()?;
    guard_parent(parent)?;
    let mut publisher = Publisher::new(Relay::default(), None);
    loop {
        let (order, sockets) = match control::take(&mut control) {
            Ok(taken) => taken,
            // The owner closed its end: nothing more to serve.
            Err(_) if gone(&control) => return Ok(()),
            Err(error) => return Err(error),
        };
        match order {
            Order::Open(service, ports) => {
                anyhow::ensure!(ports.len() == sockets.len(), "missing port sockets");
                if let Some((_, target, _)) = ports.iter().find(|p| p.2 == Protocol::Tcp) {
                    reachable(SocketAddr::from((service, *target)));
                }
                let bound = ports.into_iter().zip(sockets);
                let bound = bound.map(|((address, target, protocol), socket)| Bound {
                    address,
                    target,
                    protocol,
                    socket,
                    claim: None,
                });
                publisher.open(service, bound.collect())?;
            }
            Order::Withdraw(service) | Order::Release(service) => publisher.close(service),
            // Names and blinds belong to a network helper, not to these ports.
            Order::Name(..) | Order::Link(..) | Order::Servers(..) | Order::Blind(_) => (),
        }
        control.write_all(b"R")?;
    }
}

/// Wait until the container routes connections to this address. A program in
/// it, such as a service proxy, may set up the route only now, and the kernel
/// would send a client's lost first SYN again only after a second. Clients of
/// the host meanwhile wait in the listen queue. A refusal counts: a route
/// exists and nobody serves it yet.
fn reachable(address: SocketAddr) {
    let end = Instant::now() + PROBE_LIMIT;
    while Instant::now() < end {
        match TcpStream::connect_timeout(&address, PROBE) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
            _ => return,
        }
    }
}

/// True once the other end of the stream is closed.
fn gone(control: &UnixStream) -> bool {
    let mut byte = [0u8];
    // SAFETY: a live socket and a one-byte buffer.
    let size = unsafe {
        libc::recv(
            control.as_raw_fd(),
            byte.as_mut_ptr().cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    size == 0
}
