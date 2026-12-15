//! The long-lived API server stays in its original namespaces. A container
//! and its optional relay get one private pair of user and network namespaces.
use super::{bring_up_loopback, guard_parent, isolate, relay_loop, Kind, Mode, Port, Session};
use anyhow::{ensure, Context, Result};
use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};

impl Mode {
    pub(crate) fn enable_api_loopback(&mut self) -> Result<()> {
        ensure!(
            self.requested.is_none() && self.ports.is_empty(),
            "conflicting network configuration"
        );
        self.requested = Some(Kind::ApiLoopback);
        Ok(())
    }

    // Called in the freshly cloned child after writing both ID maps.
    #[inline]
    pub(crate) fn configure_api_loopback(&self) -> Result<()> {
        if self.requested == Some(Kind::ApiLoopback) {
            bring_up_loopback()?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Bindings {
    listeners: Vec<(TcpListener, SocketAddrV4)>,
    assigned: Vec<(u16, u16)>,
}

/// Each mapping is (host port, container port). Reserve every fixed host
/// port before requesting ephemeral ones. RAII closes all on any failure.
pub(crate) fn bind_api_ports(requests: &[(u16, u16)], mode: &Mode) -> Result<Bindings> {
    // Bind the host side only on localhost. An internal bridge forwards to
    // eth0, preserving the privacy of listeners bound only to the job's lo.
    let address = match mode.kind() {
        Kind::ApiLoopback => Ipv4Addr::LOCALHOST,
        Kind::Bridge => {
            mode.api_endpoint()
                .context("missing internal bridge address")?
                .0
        }
        _ => anyhow::bail!("cannot publish from this network"),
    };
    ensure!(requests.len() <= 32, "at most 32 published ports");
    let mut ports = Vec::with_capacity(requests.len());
    for &(host, target) in requests {
        ensure!(target != 0, "expected a nonzero container port");
        ports.push(Port { host, target });
    }
    let mut listeners = Vec::with_capacity(ports.len());
    for dynamic in [false, true] {
        for port in &mut ports {
            if (port.host == 0) == dynamic {
                listeners.push(port.bind(address)?);
            }
        }
    }
    let assigned = ports
        .into_iter()
        .map(|port| (port.host, port.target))
        .collect();
    Ok(Bindings {
        listeners,
        assigned,
    })
}

impl Bindings {
    pub(crate) fn assigned(&self) -> Vec<(u16, u16)> {
        self.assigned.clone()
    }

    /// Consume the host descriptors once the container crossed its exec
    /// barrier. Session::check reports a failed join or an early relay exit.
    pub(crate) fn start(self, pidfd: &OwnedFd) -> Result<Session> {
        let mut session = Session::default();
        if self.listeners.is_empty() {
            return Ok(session);
        }
        let target = pidfd
            .try_clone()
            .context("pinning container for TCP relay")?;
        let listeners = self.listeners;
        session.spawn("API TCP relay", move |parent| {
            // Discard the daemon socket, other clients, logs, pidfds and
            // volume leases before entering the job's namespaces.
            let mut keep: Vec<_> = listeners.iter().map(|(fd, _)| fd.as_raw_fd()).collect();
            keep.push(target.as_raw_fd());
            keep.sort_unstable();
            isolate(parent, keep)?;
            let original = fs::metadata("/proc/self/ns/net")?;
            // SAFETY: the daemon provided a pidfd, never a PID or path from
            // a client. Linux 5.8+ must join both namespaces atomically.
            let flags = crate::runtime::identity::namespace_flag() | libc::CLONE_NEWNET;
            if unsafe { libc::setns(target.as_raw_fd(), flags) } < 0 {
                let err = io::Error::last_os_error();
                // Exit can discard the target namespaces before waitpid
                // observes the exit. Keep only this helper alive until the
                // pidfd confirms it, so the daemon never kills a finishing job.
                if err.raw_os_error() == Some(libc::ESRCH) {
                    let mut fd = libc::pollfd {
                        fd: target.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: target stays open and fd is the sole poll entry.
                    // Bound the wait in case a host policy synthesizes ESRCH.
                    if unsafe { libc::poll(&mut fd, 1, 1000) } > 0
                        && fd.revents & (libc::POLLIN | libc::POLLHUP) != 0
                    {
                        return Ok(());
                    }
                }
                return Err(err).context("joining private TCP network");
            }
            drop(target);
            let current = fs::metadata("/proc/self/ns/net")?;
            ensure!(
                (original.dev(), original.ino()) != (current.dev(), current.ino()),
                "TCP relay did not enter a private network"
            );
            // Joining the user namespace grants capabilities there. No
            // relay worker needs any. Re-arm the parent guard after setns.
            crate::runtime::drop_capabilities()?;
            guard_parent(parent)?;
            // Never consume a byte of host input until all checks passed.
            relay_loop(listeners)
        })?;
        session.check()?;
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_loopback_cannot_reuse_or_reconfigure_the_daemon_network() -> Result<()> {
        let mut mode = Mode::default();
        mode.enable_api_loopback()?;
        assert_eq!(mode.clone_flags()?, libc::CLONE_NEWNET);
        assert!(!mode.bridged());
        assert!(mode.resolver().is_none());
        assert!(mode.enable_api_loopback().is_err());
        assert!(crate::network::validate([&mode]).is_err());
        assert!(Mode::default().set("bolt-loopback").is_err());
        Ok(())
    }

    #[test]
    fn bindings_are_local_bounded_and_retained_until_drop() -> Result<()> {
        let mut mode = Mode::default();
        assert!(bind_api_ports(&[(0, 80)], &mode).is_err());
        mode.enable_api_loopback()?;
        let bind = |ports: &[(u16, u16)]| bind_api_ports(ports, &mode);
        assert!(bind(&[(0, 0)]).is_err());
        assert!(bind(&[(0, 80); 33]).is_err());
        let sockets = bind(&[(0, 8080), (0, 9090)])?;
        let ports = sockets.assigned();
        assert_ne!(ports[0].0, ports[1].0);
        assert_eq!((ports[0].1, ports[1].1), (8080, 9090));
        for (listener, target) in &sockets.listeners {
            assert_eq!(listener.local_addr()?.ip(), Ipv4Addr::LOCALHOST);
            assert_eq!(*target.ip(), Ipv4Addr::LOCALHOST);
        }
        assert!(bind(&[(ports[0].0, 80)]).is_err());
        drop(sockets);
        // Even a partial bind must not leak the first listener.
        assert!(bind(&[(ports[0].0, 8080), (ports[0].0, 9090)]).is_err());
        let bound = bind(&[(0, 9090), (ports[0].0, 8080)])?;
        assert_eq!(bound.assigned()[1], ports[0]);
        Ok(())
    }
}
