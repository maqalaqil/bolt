//! Containers without a network of their own. They use the host's, or that of
//! another container.
use super::{resolv, Kind, Mode};
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    os::fd::{AsFd, OwnedFd},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Share {
    Host,
    /// The client's name for the other container, then `container:ID`.
    Container(String),
}

/// The other container, found again before each start.
pub(crate) struct Lender {
    pub(crate) pidfd: OwnedFd,
    pub(crate) resolver: Option<String>,
    pub(crate) hosts: Option<String>,
}

#[derive(Default)]
pub(super) struct Shared {
    with: Option<Share>,
    lender: Option<Lender>,
}

impl Mode {
    pub(crate) fn share(&mut self, with: Share) -> Result<()> {
        ensure!(
            self.requested.is_none() && self.ports.is_empty(),
            "conflicting network configuration"
        );
        self.requested = Some(match with {
            Share::Host => Kind::Host,
            Share::Container(_) => Kind::Shared,
        });
        self.shared.with = Some(with);
        Ok(())
    }

    /// Replace the client's name for the other container.
    pub(crate) fn share_again(&mut self, with: Share) {
        self.requested = None;
        // Nothing else was requested, so this cannot conflict.
        let _ = self.share(with);
    }

    pub(crate) fn shared(&self) -> Option<&Share> {
        self.shared.with.as_ref()
    }

    pub(crate) fn borrow_from(&mut self, lender: Lender) {
        self.shared.lender = Some(lender);
    }

    /// The process whose network and user namespaces a job joins.
    pub(crate) fn lender(&self) -> Result<Option<&OwnedFd>> {
        if self.kind() != Kind::Shared {
            return Ok(None);
        }
        let lender = self.shared.lender.as_ref();
        lender
            .map(|lender| Some(&lender.pidfd))
            .context("the other container is not running")
    }

    /// Namespaces that a command joins besides those of every container. The
    /// network of another container is never that of the caller.
    pub(crate) fn join_flags(&self) -> Result<i32> {
        match self.kind() {
            Kind::Shared => Ok(libc::CLONE_NEWNET),
            _ => self.clone_flags(),
        }
    }

    /// True if the job's processes see the host's own network devices.
    pub(crate) fn on_host(&self) -> bool {
        self.kind() == Kind::Host
    }

    pub(super) fn shared_hosts(&self) -> Option<String> {
        self.shared.lender.as_ref()?.hosts.clone()
    }

    /// The host's own file, including servers on its loopback.
    pub(super) fn shared_resolver(&self) -> Option<String> {
        if self.on_host() {
            let file = fs::read_to_string(resolv::HOST_FILE).unwrap_or_default();
            return Some(resolv::merge(&file, &self.dns));
        }
        self.shared.lender.as_ref()?.resolver.clone()
    }
}

impl Lender {
    pub(crate) fn new(pidfd: &OwnedFd, mode: &Mode, hostname: &str) -> Result<Self> {
        // The other container's namespace is no longer its own.
        super::reuse::lent(pidfd);
        Ok(Self {
            pidfd: pidfd.as_fd().try_clone_to_owned()?,
            resolver: mode.resolver(),
            hosts: mode.hosts_file(hostname),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_uses_one_network_at_most() {
        let mut mode = Mode::default();
        mode.share(Share::Host).unwrap();
        assert!(mode.on_host() && !mode.owns_namespace());
        assert_eq!(mode.clone_flags().unwrap(), 0);
        assert!(mode.lender().unwrap().is_none());
        assert!(mode.share(Share::Container("a".into())).is_err());

        let mut mode = Mode::default();
        mode.share(Share::Container("a".into())).unwrap();
        // Never start in another network while the other container is gone.
        assert!(mode.lender().is_err());
        assert!(mode.enable_api_loopback().is_err());
        assert!(Mode::default().lender().unwrap().is_none());
    }
}
