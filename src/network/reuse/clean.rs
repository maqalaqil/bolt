//! The helper that checks the namespaces of finished containers.
use super::{dump::table, receive, send, state::State};
use crate::network::netlink::{attributes, configure, Batch};
use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeSet,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixDatagram,
    },
};

const LOOPBACK: u32 = 1;
const IFLA_LINKINFO: u16 = 18;
const IFLA_INFO_KIND: u16 = 1;

/// Run the helper until the server ends. Never returns.
pub(super) fn serve(channel: UnixDatagram) -> ! {
    // SAFETY: plain system calls in a fresh single-threaded child.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        libc::dup2(channel.as_raw_fd(), 3);
        libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32);
        libc::prctl(libc::PR_SET_NAME, c"bolt-netns".as_ptr());
    }
    std::mem::forget(channel);
    // SAFETY: descriptor 3 is the channel, duplicated above.
    let channel = unsafe { UnixDatagram::from_raw_fd(3) };
    if let Err(error) = run(&channel) {
        eprintln!("bolt: reusing network namespaces: {error:#}");
    }
    // SAFETY: end the child without running the parent's exit handlers.
    unsafe { libc::_exit(0) }
}

fn run(channel: &UnixDatagram) -> Result<()> {
    // A namespace of its own, which it may return to: the server's may
    // belong to a user namespace that it cannot enter.
    // SAFETY: plain system call.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error()).context("making the own network");
    }
    let home = File::open("/proc/thread-self/ns/net").context("opening the own network")?;
    let fresh = Fresh::measure(&home)?;
    while let Ok((key, _, namespace)) = receive(channel) {
        if fresh.clean(&home, &namespace)? {
            // A full channel drops it.
            let _ = send(channel, key, fresh.first, namespace.as_raw_fd());
        }
    }
    Ok(())
}

/// The state of a namespace that was just made, as a container finds it.
pub(super) struct Fresh {
    state: State,
    /// The number of the first device that a container adds.
    pub(super) first: u32,
    /// Settings that differ even between two fresh namespaces.
    volatile: BTreeSet<String>,
}

impl Fresh {
    /// Make two namespaces and compare them, then return to `home`.
    pub(super) fn measure(home: &File) -> Result<Self> {
        let mut first = made(home)?;
        let second = made(home)?;
        let volatile = first.differing_settings(&second);
        first.without(&volatile);
        let index = |link: &Vec<u8>| {
            link.get(4..8)
                .map_or(0, |b| u32::from_ne_bytes(b.try_into().unwrap_or_default()))
        };
        let devices = first.links.iter().map(index).max().unwrap_or(LOOPBACK);
        Ok(Self {
            state: first,
            first: devices + 1,
            volatile,
        })
    }

    /// Clean the namespace and compare it with a fresh one. Returns to
    /// `home` in every case; failing that, the helper must end.
    pub(super) fn clean(&self, home: &File, namespace: &OwnedFd) -> Result<bool> {
        if entered(namespace)? {
            if super::test_any() {
                eprintln!("bolt: not reusing a network namespace: a process joined it");
            }
            return Ok(false);
        }
        enter(namespace.as_raw_fd()).context("entering a finished network")?;
        let verdict = self.check();
        enter(home.as_raw_fd()).context("returning to the own network")?;
        let reason = match verdict {
            Ok(None) => return Ok(true),
            Ok(Some(part)) => part,
            Err(error) => format!("{error:#}"),
        };
        if super::test_any() {
            eprintln!("bolt: not reusing a network namespace: {reason}");
        }
        Ok(false)
    }

    /// Why the current namespace cannot be reused, if it cannot.
    pub(super) fn check(&self) -> Result<Option<String>> {
        remove_cables()?;
        let mut state = State::read()?;
        state.without(&self.volatile);
        Ok(state.difference(&self.state))
    }
}

/// A namespace as a container finds it once Bolt set it up: loopback is up
/// and every user may listen on low ports.
fn made(home: &File) -> Result<State> {
    // SAFETY: plain system call.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error()).context("making a network namespace");
    }
    let mut batch = Batch::new();
    batch.enable(LOOPBACK);
    let state = configure(&batch)
        .and_then(|()| crate::network::allow_low_ports())
        .and_then(|()| Ok(State::read()?));
    enter(home.as_raw_fd()).context("returning to the own network")?;
    state
}

/// Delete every veth cable: those Bolt plugged in, and any the container
/// made. Other kinds of devices stay, for the comparison.
fn remove_cables() -> Result<()> {
    let links = table(libc::NETLINK_ROUTE, libc::RTM_GETLINK, &[0; 16])?;
    for (_, body) in &links {
        let Some(index) = body.get(4..8) else {
            bail!("a short link message");
        };
        let index = u32::from_ne_bytes(index.try_into()?);
        if index == LOOPBACK || kind(body).as_deref() != Some(b"veth".as_slice()) {
            continue;
        }
        let mut batch = Batch::new();
        batch.remove(index);
        // Both ends of a pair in this namespace go with the first.
        if let Err(error) = configure(&batch) {
            let gone = error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
                == Some(libc::ENODEV);
            if !gone {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// The kind of a link, from its link information.
fn kind(body: &[u8]) -> Option<Vec<u8>> {
    let (_, info) = attributes(body.get(16..)?).find(|(kind, _)| *kind == IFLA_LINKINFO)?;
    let (_, kind) = attributes(info).find(|(kind, _)| *kind == IFLA_INFO_KIND)?;
    Some(kind.strip_suffix(b"\0").unwrap_or(kind).to_vec())
}

/// Whether any thread that this process can see is in the namespace. A
/// process outside of the container may have joined it.
fn entered(namespace: &OwnedFd) -> Result<bool> {
    let wanted = std::fs::read_link(format!("/proc/self/fd/{}", namespace.as_raw_fd()))?;
    let own = std::process::id().to_string();
    for process in std::fs::read_dir("/proc")?.flatten() {
        let name = process.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let Ok(threads) = std::fs::read_dir(process.path().join("task")) else {
            continue;
        };
        for thread in threads.flatten() {
            // A thread that ended meanwhile is in no namespace.
            if std::fs::read_link(thread.path().join("ns/net")).is_ok_and(|n| n == wanted) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn enter(namespace: i32) -> io::Result<()> {
    // SAFETY: a namespace descriptor and its type.
    if unsafe { libc::setns(namespace, libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
