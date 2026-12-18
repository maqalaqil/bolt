//! Connect a running container to a network and disconnect it again. The
//! daemon never changes namespaces. A short-lived process does it instead.
use super::{
    bridge::{self, Cable, RESOLVER},
    control::Order,
    isolate,
    netlink::{self, Batch},
    project::Endpoint,
    Mode,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
};

/// A running container that its caller has not reaped yet.
pub(crate) struct Target<'a> {
    pub(crate) pid: libc::pid_t,
    pub(crate) handle: &'a OwnedFd,
}

/// Run a task in a process of its own and wait for its result.
fn errand(keep: &[&OwnedFd], task: impl FnOnce() -> Result<()>) -> Result<()> {
    // The TCP fast path reads the container's routes again after this.
    struct Change;
    impl Drop for Change {
        fn drop(&mut self) {
            super::bypass::networks_change();
        }
    }
    super::bypass::networks_change();
    let _change = Change;
    let (mut report, mut sender) = UnixStream::pair()?;
    let parent = std::process::id();
    // SAFETY: the daemon is single threaded. The child never returns.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error()).context("starting a network task");
    }
    if pid == 0 {
        let mut keep: Vec<i32> = keep.iter().map(|fd| fd.as_raw_fd()).collect();
        keep.push(sender.as_raw_fd());
        keep.sort_unstable();
        keep.dedup();
        let result = isolate(parent, keep).and_then(|()| task());
        if let Err(error) = &result {
            let _ = sender.write_all(format!("{error:#}").as_bytes());
        }
        unsafe { libc::_exit(i32::from(result.is_err())) }
    }
    drop(sender);
    let mut message = String::new();
    let read = report.read_to_string(&mut message);
    let mut status = 0;
    // SAFETY: our own direct, unreaped child.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error).context("waiting for a network task");
        }
    }
    read?;
    ensure!(status == 0, "{message}");
    Ok(())
}

/// Where the container's outside traffic and DNS queries go.
fn same_home(before: &[Cable], after: &[Cable]) -> bool {
    fn device(cables: &[Cable]) -> Option<&str> {
        bridge::home(cables, Cable::rank).map(|cable| cable.device.as_str())
    }
    device(before) == device(after)
}

fn enter(network: &OwnedFd, container: &OwnedFd, plug: impl FnOnce() -> Result<()>) -> Result<()> {
    let flags = crate::runtime::identity::namespace_flag() | libc::CLONE_NEWNET;
    bridge::join(network, flags).context("joining the network")?;
    plug()?;
    bridge::join(container, libc::CLONE_NEWNET).context("joining the container's network")
}

/// Remove what `bridge::route` added. Not all of them exist.
fn forget_routes() {
    for remove in [
        |batch: &mut Batch| batch.forget_route(RESOLVER.into(), 32),
        |batch: &mut Batch| batch.forget_route(Ipv4Addr::UNSPECIFIED.into(), 0),
        |batch: &mut Batch| batch.forget_route(Ipv6Addr::UNSPECIFIED.into(), 0),
    ] {
        let mut batch = Batch::new();
        remove(&mut batch);
        let _ = netlink::configure(&batch);
    }
}

impl Mode {
    /// Join a network to which `endpoint` is already assigned. Returns true
    /// if the container's published ports have to move there.
    pub(crate) fn connect(&mut self, endpoint: Endpoint, running: Option<&Target>) -> Result<bool> {
        let before = self.cables()?;
        if running.is_some() {
            endpoint.claim()?;
            self.look_away();
        }
        self.networks_mut().push(endpoint);
        self.name_devices();
        self.refresh_kind();
        let Some(target) = running else {
            return Ok(false);
        };
        let after = self.cables()?;
        let moved = !same_home(&before, &after);
        let (owner, cable) = self.last_cable()?;
        let result = errand(&[&owner, target.handle], || {
            enter(&owner, target.handle, || cable.plug(target.pid))?;
            let mut batch = Batch::new();
            cable.enable(&mut batch)?;
            netlink::configure(&batch)?;
            if moved {
                forget_routes();
                let mut batch = Batch::new();
                bridge::route(&mut batch, &after, true)?;
                netlink::configure(&batch)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            self.networks_mut().pop();
            self.refresh_kind();
            self.look_around()?;
            return Err(error).context("connecting the container");
        }
        if moved {
            self.withdraw(&before);
        }
        if let Some(endpoint) = self.networks().last() {
            endpoint.activate()?;
        }
        self.look_around()?;
        Ok(moved)
    }

    /// Leave a network. Returns true if published ports have to move.
    pub(crate) fn disconnect(&mut self, index: usize, running: Option<&Target>) -> Result<bool> {
        let before = self.cables()?;
        let Some(target) = running else {
            self.networks_mut().remove(index);
            self.refresh_kind();
            return Ok(false);
        };
        let mut after = self.cables()?;
        let cable = after.remove(index);
        let moved = !same_home(&before, &after);
        let owner = self.owner_of(index)?;
        errand(&[&owner, target.handle], || {
            enter(&owner, target.handle, || Ok(()))?;
            cable.unplug()?;
            if moved {
                forget_routes();
                let mut batch = Batch::new();
                bridge::route(&mut batch, &after, true)?;
                netlink::configure(&batch)?;
            }
            Ok(())
        })
        .context("disconnecting the container")?;
        self.look_away();
        // Dropping the endpoint releases its names, ports and address.
        drop(self.networks_mut().remove(index));
        self.refresh_kind();
        self.look_around()?;
        Ok(moved)
    }

    fn withdraw(&self, before: &[Cable]) {
        let Some(home) = bridge::home(before, Cable::rank) else {
            return;
        };
        let old = self.networks().iter().find(|e| e.device() == home.device);
        let Some((project, address)) = old.and_then(Endpoint::membership) else {
            return;
        };
        for order in [Order::Withdraw(address), Order::Blind(address)] {
            if let Err(error) = project.tell(&order) {
                eprintln!("bolt: moving a container to another network: {error:#}");
            }
        }
    }

    fn owner_of(&self, index: usize) -> Result<OwnedFd> {
        match self.networks().get(index).and_then(Endpoint::owner) {
            Some(owner) => Ok(owner.try_clone()?),
            None => bail!("the container's network is unavailable"),
        }
    }

    fn last_cable(&self) -> Result<(OwnedFd, Cable)> {
        let index = self.networks().len() - 1;
        let cable = self.cables()?.pop().context("missing network")?;
        Ok((self.owner_of(index)?, cable))
    }
}
