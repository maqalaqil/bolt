//! The long-lived API server stays in its original namespaces. A container
//! and its optional relay get one private pair of user and network namespaces.
use super::{
    bring_up_loopback, guard_parent, isolate,
    ports::{self, Assigned, Bound, Protocol, Request},
    publish, Kind, Mode, Session,
};
use anyhow::{ensure, Context, Result};
use std::{
    fs, io,
    net::Ipv4Addr,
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

/// Host ports of one container, open since before its start.
#[derive(Debug)]
pub(crate) struct Bindings(Vec<Bound>);

pub(crate) fn bind_api_ports(requests: &[Request], mode: &Mode) -> Result<Bindings> {
    ensure!(
        matches!(
            mode.kind(),
            Kind::ApiLoopback | Kind::Bridge | Kind::Outbound
        ),
        "cannot publish from this network"
    );
    let mut bindings = Bindings(ports::bind(requests)?.into_iter().flatten().collect());
    // An immediate removal can cancel startup before a relay is running.
    // Reserve the shutdown handle before another child can inherit the socket.
    for port in &mut bindings.0 {
        if let (Protocol::Tcp, Some(claim)) = (port.protocol, &mut port.claim) {
            claim.mirror(&port.socket)?;
        }
    }
    Ok(bindings)
}

impl Bindings {
    pub(crate) fn assigned(&self) -> Vec<Assigned> {
        self.0.iter().map(Bound::assigned).collect()
    }

    /// Hand the sockets over once the container has crossed its exec
    /// barrier. A bridge's helper serves all of its members. A container
    /// with a private loopback gets its own helper, and Session::check
    /// reports a failed join or an early exit.
    pub(crate) fn start(mut self, mode: &Mode, pidfd: &OwnedFd) -> Result<Session> {
        let mut session = Session::default();
        let shared = !self.0.is_empty() && mode.serve_ports(&self.0)?;
        for port in &mut self.0 {
            if let Some(mut claim) = port.claim.take() {
                // A dedicated relay exits before this session releases its
                // claims. A shared bridge instead withdraws its own listeners
                // by control message and must stay available for other jobs.
                if shared {
                    claim.handoff();
                }
                session.1.push(claim);
            }
        }
        if self.0.is_empty() || shared {
            return Ok(session);
        }
        let target = pidfd.try_clone().context("pinning a container's network")?;
        session.spawn("port relay", move |parent| {
            // Discard the daemon socket, other clients, logs, pidfds and
            // volume leases before entering the job's namespaces.
            let mut keep: Vec<_> = self.0.iter().map(|p| p.socket.as_raw_fd()).collect();
            keep.push(target.as_raw_fd());
            keep.sort_unstable();
            isolate(parent, keep)?;
            if !enter(&target)? {
                return Ok(());
            }
            drop(target);
            // Joining the user namespace grants capabilities there. No
            // relay worker needs any. Re-arm the parent guard after setns.
            crate::runtime::drop_capabilities()?;
            guard_parent(parent)?;
            // Never consume a byte of host input until all checks passed.
            publish::serve(vec![(Ipv4Addr::LOCALHOST, self.0)], None)
        })?;
        session.check()?;
        Ok(session)
    }
}

/// Join a container's network. False if the container has exited.
pub(super) fn enter(container: &OwnedFd) -> Result<bool> {
    let original = fs::metadata("/proc/self/ns/net")?;
    // SAFETY: the daemon provided a pidfd, never a PID or path from a
    // client. Linux 5.8+ must join both namespaces atomically.
    let flags = crate::runtime::identity::namespace_flag() | libc::CLONE_NEWNET;
    if unsafe { libc::setns(container.as_raw_fd(), flags) } < 0 {
        let err = io::Error::last_os_error();
        // Exit can discard the target namespaces before waitpid observes
        // the exit. Keep only this helper alive until the pidfd confirms
        // it, so the daemon never kills a finishing job.
        if err.raw_os_error() == Some(libc::ESRCH) {
            let mut fd = libc::pollfd {
                fd: container.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: the pidfd stays open and is the sole poll entry.
            // Bound the wait in case a host policy synthesizes ESRCH.
            if unsafe { libc::poll(&mut fd, 1, 1000) } > 0
                && fd.revents & (libc::POLLIN | libc::POLLHUP) != 0
            {
                return Ok(false);
            }
        }
        return Err(err).context("joining a container's network");
    }
    let current = fs::metadata("/proc/self/ns/net")?;
    ensure!(
        (original.dev(), original.ino()) != (current.dev(), current.ino()),
        "the helper did not enter a private network"
    );
    Ok(true)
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
    fn only_private_networks_can_publish() -> Result<()> {
        let requests = ports::parse("0:80")?;
        let mut mode = Mode::default();
        assert!(bind_api_ports(&requests, &mode).is_err());
        mode.enable_api_loopback()?;
        let assigned = bind_api_ports(&requests, &mode)?.assigned();
        assert_eq!(assigned[0].target, 80);
        assert_ne!(assigned[0].host.port(), 0);
        Ok(())
    }
}
