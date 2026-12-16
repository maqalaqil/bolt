//! Datagrams on sockets that listen on several addresses. A reply has to
//! leave from the address that its client used.
use super::address::{check, Raw};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsRawFd, OwnedFd},
};

pub(super) struct Received {
    pub(super) size: usize,
    pub(super) from: SocketAddr,
    /// The address of this host.
    pub(super) to: IpAddr,
}

/// Report this host's address with every datagram.
pub(super) fn prepare(socket: &OwnedFd, v6: bool) -> io::Result<()> {
    if v6 {
        super::stream::set(socket, libc::IPPROTO_IPV6, libc::IPV6_RECVPKTINFO, 1)
    } else {
        super::stream::set(socket, libc::IPPROTO_IP, libc::IP_PKTINFO, 1)
    }
}

/// Space for one address header, aligned as the kernel expects.
type Control = [u64; 8];

fn message(address: &mut Raw, part: &mut libc::iovec) -> libc::msghdr {
    // SAFETY: all-zero is valid for this plain structure.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_namelen = address.size();
    message.msg_name = address.parts().0.cast();
    message.msg_iov = part;
    message.msg_iovlen = 1;
    message
}

pub(super) fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> io::Result<Option<Received>> {
    loop {
        let mut from = Raw::empty();
        let mut control: Control = [0; 8];
        let mut part = libc::iovec {
            iov_base: buffer.as_mut_ptr().cast(),
            iov_len: buffer.len(),
        };
        let mut message = message(&mut from, &mut part);
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&control) as _;
        // SAFETY: every pointer refers to a live buffer of the stated size.
        let size = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_DONTWAIT) };
        if size < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(None),
                // An earlier reply was refused. That concerns one client.
                io::ErrorKind::Interrupted
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::NetworkUnreachable => continue,
                _ => return Err(error),
            }
        }
        let mut to = None;
        // SAFETY: the kernel filled the aligned control buffer, and each
        // header type names the structure behind it.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            if let Some(entry) = header.as_ref() {
                match (entry.cmsg_level, entry.cmsg_type) {
                    (libc::IPPROTO_IP, libc::IP_PKTINFO) => {
                        let info = libc::CMSG_DATA(header).cast::<libc::in_pktinfo>();
                        let ip = info.read_unaligned().ipi_spec_dst.s_addr;
                        to = Some(IpAddr::from(Ipv4Addr::from(u32::from_be(ip))));
                    }
                    (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO) => {
                        let info = libc::CMSG_DATA(header).cast::<libc::in6_pktinfo>();
                        let ip = info.read_unaligned().ipi6_addr.s6_addr;
                        to = Some(IpAddr::from(Ipv6Addr::from(ip)));
                    }
                    _ => (),
                }
            }
        }
        if let (Some(from), Some(to)) = (from.get(), to) {
            let size = size as usize;
            return Ok(Some(Received { size, from, to }));
        }
    }
}

/// Send from one particular address of this host. A datagram that cannot be
/// sent is lost, as on any network.
pub(super) fn reply(socket: &OwnedFd, data: &[u8], client: SocketAddr, local: IpAddr) {
    let mut to = Raw::new(client);
    let mut control: Control = [0; 8];
    let mut part = libc::iovec {
        iov_base: data.as_ptr().cast_mut().cast(),
        iov_len: data.len(),
    };
    let mut message = message(&mut to, &mut part);
    message.msg_control = control.as_mut_ptr().cast();
    // SAFETY: the aligned control buffer has room for either header. The
    // kernel only reads the message and what it points to.
    unsafe {
        let fill = |header: *mut libc::cmsghdr, level, kind, size: usize| {
            (*header).cmsg_level = level;
            (*header).cmsg_type = kind;
            (*header).cmsg_len = libc::CMSG_LEN(size as _) as _;
            libc::CMSG_DATA(header)
        };
        match local {
            IpAddr::V4(ip) => {
                let size = size_of::<libc::in_pktinfo>();
                message.msg_controllen = libc::CMSG_SPACE(size as _) as _;
                let header = libc::CMSG_FIRSTHDR(&message);
                let data = fill(header, libc::IPPROTO_IP, libc::IP_PKTINFO, size);
                let mut info: libc::in_pktinfo = std::mem::zeroed();
                info.ipi_spec_dst.s_addr = u32::from(ip).to_be();
                data.cast::<libc::in_pktinfo>().write_unaligned(info);
            }
            IpAddr::V6(ip) => {
                let size = size_of::<libc::in6_pktinfo>();
                message.msg_controllen = libc::CMSG_SPACE(size as _) as _;
                let header = libc::CMSG_FIRSTHDR(&message);
                let data = fill(header, libc::IPPROTO_IPV6, libc::IPV6_PKTINFO, size);
                let mut info: libc::in6_pktinfo = std::mem::zeroed();
                info.ipi6_addr.s6_addr = ip.octets();
                data.cast::<libc::in6_pktinfo>().write_unaligned(info);
            }
        }
        let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
        libc::sendmsg(socket.as_raw_fd(), &message, flags);
    }
}

/// The next datagram of a connected socket. An error ends the batch.
pub(super) fn read(socket: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    let (data, len) = (buffer.as_mut_ptr().cast(), buffer.len());
    // SAFETY: the kernel writes at most the stated length.
    let size = unsafe { libc::recv(socket.as_raw_fd(), data, len, libc::MSG_DONTWAIT) };
    if size < 0 {
        check(-1)?;
    }
    Ok(size as usize)
}
