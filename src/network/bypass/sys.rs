//! System calls of the TCP fast path: descriptors of other processes, socket
//! options and connecting with a deadline.
use std::{
    collections::HashSet,
    ffi::CString,
    fs, io,
    net::{Ipv4Addr, SocketAddrV4},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::MetadataExt,
    },
};

pub(super) fn check(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

pub(super) fn owned(result: libc::c_long) -> io::Result<OwnedFd> {
    // SAFETY: a new descriptor that nothing else owns.
    check(result).map(|fd| unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

pub(super) fn pidfd_open(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: documented arguments.
    owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) })
}

pub(super) fn pidfd_getfd(process: &OwnedFd, target: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: documented arguments; the result is a new descriptor.
    owned(unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), target, 0) })
}

pub(super) fn option(socket: &OwnedFd, level: i32, name: i32) -> Option<i32> {
    let mut value = 0i32;
    let mut size = size_of::<i32>() as libc::socklen_t;
    // SAFETY: the buffer holds one integer and its size is stated.
    let got = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            level,
            name,
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (got == 0).then_some(value)
}

pub(super) fn set_option(socket: &OwnedFd, level: i32, name: i32, value: i32) -> io::Result<()> {
    // SAFETY: one integer of the stated size.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            (&raw const value).cast(),
            size_of::<i32>() as libc::socklen_t,
        )
    };
    check(set.into()).map(drop)
}

/// An IPv4 TCP socket that neither has an address nor listens.
pub(super) fn unbound_tcp(socket: &OwnedFd) -> bool {
    let is = |level, name, want| option(socket, level, name) == Some(want);
    if !(is(libc::SOL_SOCKET, libc::SO_DOMAIN, libc::AF_INET)
        && is(libc::SOL_SOCKET, libc::SO_TYPE, libc::SOCK_STREAM)
        && is(libc::SOL_SOCKET, libc::SO_PROTOCOL, libc::IPPROTO_TCP)
        && is(libc::SOL_SOCKET, libc::SO_ACCEPTCONN, 0))
    {
        return false;
    }
    // SAFETY: all-zero is a valid address buffer.
    let mut name: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: the buffer and its size are stated.
    let got = unsafe { libc::getsockname(socket.as_raw_fd(), (&raw mut name).cast(), &mut size) };
    got == 0 && name.sin_port == 0 && name.sin_addr.s_addr == 0
}

/// The inode of the network namespace that a socket belongs to.
pub(super) fn namespace_of(socket: &OwnedFd) -> io::Result<u64> {
    const SIOCGSKNS: libc::c_ulong = 0x894c;
    // SAFETY: the ioctl returns a new descriptor of the namespace.
    let namespace = owned(unsafe { libc::ioctl(socket.as_raw_fd(), SIOCGSKNS as _) }.into())?;
    Ok(fs::File::from(namespace).metadata()?.ino())
}

/// Read the caller's IPv4 address once. The checks and the connection both
/// use this copy, so later changes in the caller's memory have no effect.
pub(super) fn destination(
    pid: libc::pid_t,
    address: u64,
    size: u64,
) -> io::Result<Option<SocketAddrV4>> {
    const SIZE: usize = size_of::<libc::sockaddr_in>();
    if (size as usize) < SIZE {
        return Ok(None);
    }
    // SAFETY: all-zero is a valid address.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let local = libc::iovec {
        iov_base: (&raw mut raw).cast(),
        iov_len: SIZE,
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: SIZE,
    };
    // SAFETY: the local buffer has the stated size; the kernel checks the
    // remote range against the other process.
    let read = unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) };
    if read != SIZE as isize || raw.sin_family as i32 != libc::AF_INET {
        return Ok(None);
    }
    Ok(Some(SocketAddrV4::new(
        Ipv4Addr::from(u32::from_be(raw.sin_addr.s_addr)),
        u16::from_be(raw.sin_port),
    )))
}

/// True if the host would send traffic for this address from its outside
/// interface. Connecting a UDP socket only chooses a route.
pub(super) fn routed_through(addresses: &HashSet<Ipv4Addr>, destination: Ipv4Addr) -> bool {
    let Ok(probe) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
        return false;
    };
    if probe.connect((destination, 9)).is_err() {
        return false;
    }
    match probe.local_addr() {
        Ok(std::net::SocketAddr::V4(local)) => addresses.contains(local.ip()),
        _ => false,
    }
}

pub(super) fn open_tcp() -> io::Result<OwnedFd> {
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: socket returns a new descriptor on success.
    owned(unsafe { libc::socket(libc::AF_INET, kind, 0) }.into())
}

pub(super) fn bind_to_device(socket: &OwnedFd, device: &CString) -> io::Result<()> {
    let name = device.as_bytes_with_nul();
    // SAFETY: a NUL-terminated name of the stated size.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            name.as_ptr().cast(),
            name.len() as libc::socklen_t,
        )
    };
    check(set.into()).map(drop)
}

/// Options that programs commonly set before they connect. Only values that
/// differ from a fresh socket are copied.
pub(super) const COPIED: [(i32, i32); 11] = [
    (libc::SOL_SOCKET, libc::SO_REUSEADDR),
    (libc::SOL_SOCKET, libc::SO_KEEPALIVE),
    (libc::SOL_SOCKET, libc::SO_RCVBUF),
    (libc::SOL_SOCKET, libc::SO_SNDBUF),
    (libc::SOL_SOCKET, libc::SO_PRIORITY),
    (libc::IPPROTO_IP, libc::IP_TOS),
    (libc::IPPROTO_TCP, libc::TCP_NODELAY),
    (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE),
    (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL),
    (libc::IPPROTO_TCP, libc::TCP_KEEPCNT),
    (libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT),
];

pub(super) fn copy_options(from: &OwnedFd, to: &OwnedFd) {
    for (level, name) in COPIED {
        let (Some(value), Some(fresh)) = (option(from, level, name), option(to, level, name))
        else {
            continue;
        };
        if value != fresh {
            // The kernel doubles buffer sizes when they are set.
            let value = match name {
                libc::SO_RCVBUF | libc::SO_SNDBUF => value / 2,
                _ => value,
            };
            let _ = set_option(to, level, name, value);
        }
    }
}

/// Start connecting. True if the attempt already ended successfully.
pub(super) fn start_connect(socket: &OwnedFd, to: SocketAddrV4) -> io::Result<bool> {
    // SAFETY: all-zero is valid for this plain structure.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    raw.sin_family = libc::AF_INET as _;
    raw.sin_port = to.port().to_be();
    raw.sin_addr.s_addr = u32::from(*to.ip()).to_be();
    let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: a live address of the stated size.
    if unsafe { libc::connect(socket.as_raw_fd(), (&raw const raw).cast(), size) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINPROGRESS) {
        return Err(error);
    }
    Ok(false)
}

/// Wait up to `milliseconds` for a started attempt. None while it goes on.
pub(super) fn outcome(socket: &OwnedFd, milliseconds: i32) -> Option<io::Result<()>> {
    let mut poll = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one live entry.
    if unsafe { libc::poll(&mut poll, 1, milliseconds) } <= 0 {
        return None;
    }
    Some(match option(socket, libc::SOL_SOCKET, libc::SO_ERROR) {
        Some(0) => Ok(()),
        Some(code) => Err(io::Error::from_raw_os_error(code)),
        None => Err(io::Error::last_os_error()),
    })
}

/// Connect and wait until the attempt ends, or the caller stops waiting.
#[cfg(test)]
pub(super) fn connect_and_wait(
    socket: &OwnedFd,
    to: SocketAddrV4,
    waiting: impl Fn() -> bool,
) -> io::Result<()> {
    if start_connect(socket, to)? {
        return Ok(());
    }
    loop {
        if let Some(result) = outcome(socket, 1000) {
            return result;
        }
        if !waiting() {
            return Err(io::Error::from_raw_os_error(libc::ECONNABORTED));
        }
    }
}

/// Wait until the filter has a report, or until no process uses it. False
/// once every process of the container has ended.
pub(super) fn reported(listener: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one live entry.
        let ready = unsafe { libc::poll(&mut poll, 1, -1) };
        if ready > 0 {
            return poll.revents & libc::POLLIN != 0;
        }
        if ready < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

pub(super) fn flags_of(socket: &OwnedFd) -> io::Result<i32> {
    // SAFETY: F_GETFL takes no argument.
    check(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) }.into()).map(|f| f as i32)
}

pub(super) fn set_blocking(socket: &OwnedFd, blocking: bool) -> io::Result<()> {
    let flags = flags_of(socket)?;
    let flags = if blocking {
        flags & !libc::O_NONBLOCK
    } else {
        flags | libc::O_NONBLOCK
    };
    // SAFETY: F_SETFL with file status flags.
    check(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFL, flags) }.into()).map(drop)
}

/// The caller's close-on-exec flag for one descriptor.
pub(super) fn close_on_exec(pid: libc::pid_t, fd: RawFd) -> bool {
    let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).unwrap_or_default();
    let flags = info
        .lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .and_then(|value| i32::from_str_radix(value.trim(), 8).ok());
    flags.is_some_and(|flags| flags & libc::O_CLOEXEC != 0)
}
