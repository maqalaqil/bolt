//! Ports on this machine's loopback addresses that lead to services of the
//! cluster. The sockets open here, in the host's network, and a helper inside
//! the node's network connects each client to the service's cluster address,
//! where the node's own proxy takes over as for any pod.
use super::services::{Port, Ports, Protocol};
use crate::network::{
    doorway::Doorway,
    ports::{self, Request},
};
use anyhow::{Context, Result};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{FromRawFd, OwnedFd},
};

pub(super) struct Doors(Doorway);

impl Doors {
    /// Enter the network of the node's first process. Call it while this
    /// process has a single thread.
    pub(super) fn new(pid: u32) -> Result<Self> {
        let pid = libc::pid_t::try_from(pid).context("invalid process number")?;
        // SAFETY: integer arguments only. The caller checks afterwards that
        // the node still runs with this process, so the number was not reused.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("finding the node's process");
        }
        // SAFETY: pidfd_open returned a new descriptor that nothing else owns.
        let target = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Self(Doorway::open(target)?))
    }
}

fn request(address: IpAddr, port: Port) -> Request {
    Request {
        address: Some(address),
        host: (port.number, port.number),
        target: port.number,
        protocol: match port.protocol {
            Protocol::Tcp => ports::Protocol::Tcp,
            Protocol::Udp => ports::Protocol::Udp,
        },
    }
}

impl Ports for Doors {
    fn open(&mut self, service: Ipv4Addr, port: Port) -> Result<(), String> {
        let message = |error: anyhow::Error| format!("{error:#}");
        let mut bound = ports::bind(&[request(Ipv4Addr::LOCALHOST.into(), port)])
            .map_err(message)?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        // "localhost" can also mean ::1. A host without IPv6 lacks it, and
        // the port stays usable through 127.0.0.1.
        if let Ok(more) = ports::bind(&[request(Ipv6Addr::LOCALHOST.into(), port)]) {
            bound.extend(more.into_iter().flatten());
        }
        self.0.serve(service, &bound).map_err(message)
    }

    fn close(&mut self, service: Ipv4Addr) {
        if let Err(error) = self.0.release(service) {
            eprintln!("bolt: closing the ports of {service}: {error:#}");
        }
    }
}
