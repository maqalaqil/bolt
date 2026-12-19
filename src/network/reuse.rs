//! Reuse the network namespaces of finished containers.
//!
//! Linux tears down an ended network namespace while it holds the lock that
//! every new interface, address and route also needs. Under steady load,
//! starts wait for that teardown. A namespace that a finished container left
//! clean can serve the next container of the same network instead, and then
//! nothing is torn down at all.
//!
//! A helper process checks each namespace off the start path. It deletes the
//! container's interfaces, and then compares everything else in the namespace
//! with a namespace that was just made: links, addresses, routes, rules,
//! neighbours, queueing disciplines, IPsec states and policies, nftables and
//! legacy tables, every readable `net.*` setting and every kind of socket
//! that the kernel lists per namespace. Any difference, or any doubt, and the
//! namespace is dropped as before. Only containers with the default
//! privileges on IPv4 bridge networks take part.
use anyhow::{Context, Result};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    hash::{Hash, Hasher},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixDatagram,
    },
    sync::OnceLock,
};

mod clean;
pub(super) mod conntrack;
mod dump;
mod state;
#[cfg(test)]
mod tests;

/// Clean namespaces kept for one network.
const EACH: usize = 8;
/// Clean namespaces kept for all networks of the server.
const MOST: usize = 32;

/// The server's end of the channel to the helper.
static HELPER: OnceLock<UnixDatagram> = OnceLock::new();

thread_local! {
    /// Namespaces of running containers, by the PID of their first process.
    static RUNNING: RefCell<HashMap<libc::pid_t, Kept>> = RefCell::new(HashMap::new());
    /// Clean namespaces, by network.
    static READY: RefCell<HashMap<u64, Vec<Reused>>> = RefCell::new(HashMap::new());
}

/// Start the helper. Call while the process has a single thread, in the user
/// namespace that owns the networks of containers.
pub(crate) fn enable() -> Result<()> {
    let (server, helper) = UnixDatagram::pair()?;
    // SAFETY: a single-threaded process; the child never returns.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error()).context("starting the namespace helper");
    }
    if pid == 0 {
        drop(server);
        clean::serve(helper);
    }
    drop(helper);
    server.set_nonblocking(true)?;
    let _ = HELPER.set(server);
    Ok(())
}

/// A container's claim to reuse: the network it may share namespaces with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Plan {
    key: u64,
}

impl Plan {
    /// Only for containers with the default privileges, all of whose
    /// networks are IPv4 bridges. `networks` names each network with what
    /// identifies it, such as its subnet.
    pub(crate) fn new(default_privileges: bool, networks: &[(String, String)]) -> Option<Self> {
        if !privileges_allow(default_privileges) || networks.is_empty() || HELPER.get().is_none() {
            return None;
        }
        let mut sorted = networks.to_vec();
        sorted.sort();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        sorted.hash(&mut hasher);
        Some(Self {
            key: hasher.finish(),
        })
    }

    /// A tested namespace of the same network, if one is ready. Never waits.
    pub(crate) fn take(&self) -> Option<Reused> {
        drain();
        READY.with_borrow_mut(|ready| ready.get_mut(&self.key)?.pop())
    }

    /// Keep a handle of the container's network namespace while it runs:
    /// the reused one, or else the one of its first process.
    pub(crate) fn pin(&self, pid: libc::pid_t, reused: Option<Reused>) {
        let namespace = match reused {
            Some(reused) => reused.namespace,
            None => match File::open(format!("/proc/{pid}/ns/net")) {
                Ok(namespace) => namespace.into(),
                Err(_) => return,
            },
        };
        let kept = Kept {
            key: self.key,
            namespace,
        };
        RUNNING.with_borrow_mut(|running| {
            if running.len() < RUNNING_MOST {
                running.insert(pid, kept);
            }
        });
    }
}

/// A clean namespace, and the number its first new device gets.
pub(crate) struct Reused {
    pub(crate) namespace: OwnedFd,
    pub(crate) first: u32,
}

/// More running containers than any server holds.
const RUNNING_MOST: usize = 4096;

/// Another process may use the container's namespace, or its networks
/// changed: never reuse it.
pub(crate) fn forget(pid: libc::pid_t) {
    RUNNING.with_borrow_mut(|running| running.remove(&pid));
}

/// Another container joins the network of the one behind `pidfd`.
pub(crate) fn lent(pidfd: &impl AsRawFd) {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()));
    let pid = info.ok().and_then(|info| {
        let line = info.lines().find_map(|line| line.strip_prefix("Pid:"))?;
        line.trim().parse().ok()
    });
    match pid {
        Some(pid) => forget(pid),
        // Not knowing which, forget all.
        None => RUNNING.with_borrow_mut(HashMap::clear),
    }
}

/// The claim of a container on the networks of `mode`: only IPv4 bridge
/// networks of the API, all of them.
pub(crate) fn plan(mode: &super::Mode, default_privileges: bool) -> Option<Plan> {
    let networks: Option<Vec<(String, String)>> = mode
        .networks()
        .iter()
        .map(|endpoint| {
            let (_, subnet) = endpoint.address()?;
            Some((endpoint.network().to_owned(), format!("{subnet:?}")))
        })
        .collect();
    Plan::new(default_privileges, &networks?)
}

/// Containers with more privileges than the default take part in tests of
/// debug builds, so that the checks alone stand between them.
pub(super) fn test_any() -> bool {
    cfg!(debug_assertions) && std::env::var_os("BOLT_TEST_REUSE_ANY").is_some()
}

/// Whether privileges let a container take part.
fn privileges_allow(default: bool) -> bool {
    default || test_any()
}

struct Kept {
    key: u64,
    namespace: OwnedFd,
}

/// The first process of a container has been reaped: no process is left in
/// its namespaces. Hand its network namespace to the helper for checks.
pub(crate) fn ended(pid: libc::pid_t) {
    let Some(kept) = RUNNING.with_borrow_mut(|running| running.remove(&pid)) else {
        return;
    };
    let Some(helper) = HELPER.get() else {
        return;
    };
    // A full channel drops the namespace, which the kernel then removes.
    let _ = send(helper, kept.key, 0, kept.namespace.as_raw_fd());
}

/// Collect the namespaces that the helper found clean.
fn drain() {
    let Some(helper) = HELPER.get() else {
        return;
    };
    while let Ok((key, first, namespace)) = receive(helper) {
        READY.with_borrow_mut(|ready| {
            let all: usize = ready.values().map(Vec::len).sum();
            let list = ready.entry(key).or_default();
            if list.len() < EACH && all < MOST {
                list.push(Reused { namespace, first });
            }
        });
    }
}

/// Send a key and a number with a descriptor as one datagram.
fn send(socket: &UnixDatagram, key: u64, number: u32, fd: RawFd) -> io::Result<()> {
    let mut data = [0u8; DATA];
    data[..8].copy_from_slice(&key.to_ne_bytes());
    data[8..].copy_from_slice(&number.to_ne_bytes());
    let mut control = Control([0; CONTROL]);
    let mut part = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: the buffers outlive the call; the control buffer holds one
    // header with one descriptor.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as _;
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            (&raw const fd).cast::<u8>(),
            libc::CMSG_DATA(header),
            size_of::<RawFd>(),
        );
        if libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Receive a key and a number with a descriptor. Datagrams without all
/// three are refused.
fn receive(socket: &UnixDatagram) -> io::Result<(u64, u32, OwnedFd)> {
    let mut data = [0u8; DATA];
    let mut control = Control([0; CONTROL]);
    let mut part = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: the kernel writes at most the stated sizes. Every delivered
    // descriptor is adopted once.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = CONTROL as _;
        let size = libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC);
        if size < 0 {
            return Err(io::Error::last_os_error());
        }
        let header = libc::CMSG_FIRSTHDR(&message);
        let carries = !header.is_null()
            && (*header).cmsg_level == libc::SOL_SOCKET
            && (*header).cmsg_type == libc::SCM_RIGHTS
            && (*header).cmsg_len as usize >= libc::CMSG_LEN(size_of::<RawFd>() as u32) as usize;
        if !carries {
            return Err(io::Error::from_raw_os_error(libc::EBADMSG));
        }
        let mut fd: RawFd = -1;
        std::ptr::copy_nonoverlapping(
            libc::CMSG_DATA(header),
            (&raw mut fd).cast::<u8>(),
            size_of::<RawFd>(),
        );
        let namespace = OwnedFd::from_raw_fd(fd);
        if size as usize != data.len() || message.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADMSG));
        }
        let key = u64::from_ne_bytes(data[..8].try_into().unwrap_or_default());
        let number = u32::from_ne_bytes(data[8..].try_into().unwrap_or_default());
        Ok((key, number, namespace))
    }
}

const DATA: usize = 12;
const CONTROL: usize = 64;

#[repr(C, align(8))]
struct Control([u8; CONTROL]);
