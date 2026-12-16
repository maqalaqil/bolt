//! Orders from the API server to the helper of one network. Host sockets
//! travel with them, because only the server can open ports on the host.
use super::ports::{Bound, Protocol};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
};

/// The kernel accepts at most 253 descriptors with one message.
const BATCH: usize = 200;

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Order {
    /// Replace the DNS names of one member, who may have a second address.
    /// With a viewer, only this member can resolve them.
    Name(Ipv4Addr, Option<Ipv6Addr>, Vec<String>, Option<Ipv4Addr>),
    /// Extra names of one address for one viewer, ahead of all others.
    Link(Ipv4Addr, Vec<String>, Ipv4Addr),
    /// Ask these servers for one member's outside names.
    Servers(Ipv4Addr, Vec<IpAddr>),
    /// Forget what only this member could resolve, and its servers.
    Blind(Ipv4Addr),
    /// Serve the attached sockets for one address.
    Open(Ipv4Addr, Vec<(SocketAddr, u16, Protocol)>),
    /// Close the ports of one address.
    Withdraw(Ipv4Addr),
    /// Drop the names and ports of one address.
    Release(Ipv4Addr),
}

const HEADER: usize = 2;

/// Send one order and wait until the helper has followed it.
pub(super) fn give(stream: &mut UnixStream, order: &Order, sockets: &[Bound]) -> Result<()> {
    let body = serde_json::to_vec(order)?;
    let mut data = u16::try_from(body.len())?.to_be_bytes().to_vec();
    data.extend(body);
    let sent = attach(stream, &data, sockets)?;
    stream.write_all(&data[sent..])?;
    let mut ack = [0];
    stream.read_exact(&mut ack)?;
    ensure!(
        ack == *b"R",
        "invalid acknowledgement from a network helper"
    );
    Ok(())
}

/// Hand the sockets of one service over, in as many orders as they need.
pub(super) fn open(stream: &mut UnixStream, service: Ipv4Addr, ports: &[Bound]) -> Result<()> {
    for ports in ports.chunks(BATCH) {
        let describe = |p: &Bound| (p.address, p.target, p.protocol);
        let order = Order::Open(service, ports.iter().map(describe).collect());
        give(stream, &order, ports)?;
    }
    Ok(())
}

fn attach(stream: &UnixStream, data: &[u8], sockets: &[Bound]) -> io::Result<usize> {
    let fds: Vec<i32> = sockets.iter().map(|p| p.socket.as_raw_fd()).collect();
    let size = size_of_val(fds.as_slice()) as u32;
    let mut part = libc::iovec {
        iov_base: data.as_ptr().cast_mut().cast(),
        iov_len: data.len(),
    };
    // SAFETY: the aligned control buffer has the size that the kernel's
    // macros ask for. sendmsg only reads the message and what it points to.
    let sent = unsafe {
        let mut control = vec![0u64; (libc::CMSG_SPACE(size) as usize).div_ceil(8)];
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        if !fds.is_empty() {
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size) as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size) as _;
            let target = libc::CMSG_DATA(header).cast::<u8>();
            std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), target, size as usize);
        }
        libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(sent as usize)
}

/// Read the next order. Its sockets arrive with the first byte.
pub(super) fn take(stream: &mut UnixStream) -> Result<(Order, Vec<OwnedFd>)> {
    let mut header = [0u8; HEADER];
    let mut control = [0u64; 128];
    let mut sockets = Vec::new();
    let mut part = libc::iovec {
        iov_base: header.as_mut_ptr().cast(),
        iov_len: HEADER,
    };
    // SAFETY: every pointer refers to a live buffer of the stated size. The
    // kernel installed each listed descriptor for this process only.
    let size = unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&control) as _;
        let size = libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC);
        let header = libc::CMSG_FIRSTHDR(&message);
        if let Some(entry) = header.as_ref().filter(|_| size > 0) {
            if (entry.cmsg_level, entry.cmsg_type) == (libc::SOL_SOCKET, libc::SCM_RIGHTS) {
                // The length has another type with musl than with glibc.
                #[allow(clippy::unnecessary_cast)]
                let bytes = entry.cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let first = libc::CMSG_DATA(header).cast::<i32>();
                for index in 0..bytes / size_of::<i32>() {
                    let fd = first.add(index).read_unaligned();
                    sockets.push(OwnedFd::from_raw_fd(fd));
                }
            }
        }
        size
    };
    ensure!(size >= 0, io::Error::last_os_error());
    ensure!(size > 0, "the API server closed its channel");
    stream.read_exact(&mut header[size as usize..])?;
    let mut body = vec![0; u16::from_be_bytes(header) as usize];
    stream.read_exact(&mut body)?;
    let order = serde_json::from_slice(&body).context("reading an order")?;
    Ok((order, sockets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::ports::{bind, Request};
    use std::thread;

    #[test]
    fn many_sockets_arrive_with_their_descriptions() {
        let request = Request {
            address: Some(Ipv4Addr::LOCALHOST.into()),
            host: (0, 0),
            target: 80,
            protocol: Protocol::Udp,
        };
        let ports: Vec<Bound> = bind(&[request; 250])
            .unwrap()
            .into_iter()
            .flatten()
            .collect();
        let (mut server, mut helper) = UnixStream::pair().unwrap();
        let expected: Vec<_> = ports.iter().map(|p| p.address).collect();
        let reader = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (order, sockets) = take(&mut helper).unwrap();
                let Order::Open(_, ports) = order else {
                    panic!("{order:?}")
                };
                assert_eq!(ports.len(), sockets.len());
                for ((address, ..), socket) in ports.into_iter().zip(&sockets) {
                    assert_eq!(super::super::address::local(socket).unwrap(), address);
                    seen.push(address);
                }
                helper.write_all(b"R").unwrap();
            }
            seen
        });
        open(&mut server, Ipv4Addr::LOCALHOST, &ports).unwrap();
        assert_eq!(reader.join().unwrap(), expected);
    }
}
