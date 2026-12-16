//! Socket addresses of both families in the kernel's form.
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

pub(super) struct Raw {
    storage: libc::sockaddr_storage,
    size: libc::socklen_t,
}

impl Raw {
    /// Room for an address that the kernel writes.
    pub(super) fn empty() -> Self {
        Self {
            // SAFETY: all-zero is valid for this plain structure.
            storage: unsafe { std::mem::zeroed() },
            size: size_of::<libc::sockaddr_storage>() as _,
        }
    }

    pub(super) fn new(address: SocketAddr) -> Self {
        let mut raw = Self::empty();
        let storage = &raw mut raw.storage;
        // SAFETY: the storage is large enough and aligned for both families.
        unsafe {
            match address {
                SocketAddr::V4(address) => {
                    let out = &mut *storage.cast::<libc::sockaddr_in>();
                    out.sin_family = libc::AF_INET as _;
                    out.sin_port = address.port().to_be();
                    out.sin_addr.s_addr = u32::from(*address.ip()).to_be();
                    raw.size = size_of::<libc::sockaddr_in>() as _;
                }
                SocketAddr::V6(address) => {
                    let out = &mut *storage.cast::<libc::sockaddr_in6>();
                    out.sin6_family = libc::AF_INET6 as _;
                    out.sin6_port = address.port().to_be();
                    out.sin6_addr.s6_addr = address.ip().octets();
                    out.sin6_scope_id = address.scope_id();
                    raw.size = size_of::<libc::sockaddr_in6>() as _;
                }
            }
        }
        raw
    }

    pub(super) fn get(&self) -> Option<SocketAddr> {
        let storage = &raw const self.storage;
        // SAFETY: the family says which structure the storage holds.
        unsafe {
            match i32::from(self.storage.ss_family) {
                libc::AF_INET => {
                    let raw = &*storage.cast::<libc::sockaddr_in>();
                    let ip = Ipv4Addr::from(u32::from_be(raw.sin_addr.s_addr));
                    Some(SocketAddrV4::new(ip, u16::from_be(raw.sin_port)).into())
                }
                libc::AF_INET6 => {
                    let raw = &*storage.cast::<libc::sockaddr_in6>();
                    let ip = Ipv6Addr::from(raw.sin6_addr.s6_addr);
                    let port = u16::from_be(raw.sin6_port);
                    Some(SocketAddrV6::new(ip, port, 0, raw.sin6_scope_id).into())
                }
                _ => None,
            }
        }
    }

    /// Read an address that the C library or the kernel allocated.
    ///
    /// # Safety
    /// The pointer has to refer to a complete address of its stated family.
    pub(super) unsafe fn read(address: *const libc::sockaddr) -> Option<SocketAddr> {
        let mut raw = Self::empty();
        let family = (&raw const (*address).sa_family).read_unaligned();
        let size = match i32::from(family) {
            libc::AF_INET => size_of::<libc::sockaddr_in>(),
            libc::AF_INET6 => size_of::<libc::sockaddr_in6>(),
            _ => return None,
        };
        let to = (&raw mut raw.storage).cast::<u8>();
        std::ptr::copy_nonoverlapping(address.cast::<u8>(), to, size);
        raw.get()
    }

    pub(super) fn as_ptr(&self) -> *const libc::sockaddr {
        (&raw const self.storage).cast()
    }

    pub(super) fn parts(&mut self) -> (*mut libc::sockaddr, &mut libc::socklen_t) {
        ((&raw mut self.storage).cast(), &mut self.size)
    }

    pub(super) fn size(&self) -> libc::socklen_t {
        self.size
    }
}

pub(super) fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A nonblocking socket in the calling thread's network namespace.
pub(super) fn socket(family: i32, kind: i32, protocol: i32) -> io::Result<OwnedFd> {
    let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    // SAFETY: socket returns a new descriptor on success.
    let fd = unsafe { libc::socket(family, kind | flags, protocol) };
    check(fd)?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn connect(socket: &impl AsRawFd, address: impl Into<SocketAddr>) -> io::Result<()> {
    let raw = Raw::new(address.into());
    // SAFETY: a live address of the stated size.
    check(unsafe { libc::connect(socket.as_raw_fd(), raw.as_ptr(), raw.size()) })
}

pub(super) fn bind(socket: &impl AsRawFd, address: impl Into<SocketAddr>) -> io::Result<()> {
    let raw = Raw::new(address.into());
    // SAFETY: a live address of the stated size.
    check(unsafe { libc::bind(socket.as_raw_fd(), raw.as_ptr(), raw.size()) })
}

pub(super) fn local(socket: &impl AsRawFd) -> io::Result<SocketAddr> {
    let mut raw = Raw::empty();
    let (address, size) = raw.parts();
    // SAFETY: the kernel writes at most the stated size.
    check(unsafe { libc::getsockname(socket.as_raw_fd(), address, size) })?;
    raw.get().ok_or_else(|| io::ErrorKind::Unsupported.into())
}

/// The other end of a connected socket.
pub(super) fn peer(socket: &impl AsRawFd) -> io::Result<SocketAddr> {
    let mut raw = Raw::empty();
    let (address, size) = raw.parts();
    // SAFETY: the kernel writes at most the stated size.
    check(unsafe { libc::getpeername(socket.as_raw_fd(), address, size) })?;
    raw.get().ok_or_else(|| io::ErrorKind::Unsupported.into())
}

/// The next waiting connection of a nonblocking listener, if there is one.
pub(super) fn accept(listener: &OwnedFd) -> io::Result<Option<(OwnedFd, SocketAddr)>> {
    loop {
        let mut raw = Raw::empty();
        let (address, size) = raw.parts();
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // SAFETY: the kernel writes one address and returns a new socket.
        let fd = unsafe { libc::accept4(listener.as_raw_fd(), address, size, flags) };
        if fd >= 0 {
            // SAFETY: accept4 returned this new descriptor.
            let socket = unsafe { OwnedFd::from_raw_fd(fd) };
            let Some(address) = raw.get() else { continue };
            return Ok(Some((socket, address)));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN) => return Ok(None),
            Some(libc::ECONNABORTED | libc::EINTR | libc::EPROTO) => (),
            Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
                // Descriptors return as other connections end.
                std::thread::sleep(std::time::Duration::from_millis(5));
                return Ok(None);
            }
            _ => return Err(error),
        }
    }
}

/// How a nonblocking connection attempt ended.
pub(super) fn connected(socket: &OwnedFd) -> io::Result<()> {
    let mut code = 0i32;
    let mut size = size_of::<i32>() as libc::socklen_t;
    // SAFETY: the kernel writes one integer and its size.
    check(unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&raw mut code).cast(),
            &mut size,
        )
    })?;
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_address_families_survive_the_conversion() {
        for text in ["192.0.2.7:80", "[::]:0", "[2001:db8::1]:65535"] {
            let address: SocketAddr = text.parse().unwrap();
            assert_eq!(Raw::new(address).get(), Some(address));
        }
        assert_eq!(Raw::empty().get(), None);
    }
}
