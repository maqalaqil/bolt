//! Connect from the host to a container that publishes nothing.
use super::{
    address::{connect, socket},
    api::enter,
    isolate, Session,
};
use anyhow::{Context, Result};
use std::{
    io,
    net::{SocketAddrV4, TcpStream},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};

/// Open a connection inside the network of a running container. It is
/// nonblocking and can still be in progress, so wait until it is writable
/// and then read `take_error`. The caller must be single threaded.
pub(crate) fn dial(container: &OwnedFd, target: SocketAddrV4) -> Result<TcpStream> {
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_read_timeout(Some(Duration::from_secs(5)))?;
    let container = container.try_clone().context("pinning a container")?;
    let mut session = Session::default();
    // Sockets belong to the namespace of the process that creates them.
    session.spawn("port dialer", move |parent| {
        let mut keep = [theirs.as_raw_fd(), container.as_raw_fd()];
        keep.sort_unstable();
        isolate(parent, keep)?;
        if !enter(&container)? {
            return Ok(());
        }
        let stream = socket(libc::AF_INET, libc::SOCK_STREAM, 0)?;
        match connect(&stream, target) {
            Err(e) if e.raw_os_error() != Some(libc::EINPROGRESS) => Err(e.into()),
            _ => crate::exec::send_fds_raw(&theirs, [stream.as_raw_fd()]),
        }
    })?;
    let received = crate::exec::receive_fds::<1>(&ours);
    let [stream] = received
        .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))
        .with_context(|| format!("connecting to {target} in a container"))?;
    Ok(stream.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{Ipv4Addr, TcpListener},
        os::fd::FromRawFd,
    };

    #[test]
    #[ignore = "requires Linux user namespaces"]
    fn connections_open_inside_the_other_network() {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        let mut session = Session::default();
        session
            .spawn("service", move |_| {
                super::super::private_loopback()?;
                let service = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
                theirs.write_all(&service.local_addr()?.port().to_be_bytes())?;
                let (mut client, _) = service.accept()?;
                client.write_all(b"inside")?;
                Ok(())
            })
            .unwrap();
        let mut port = [0; 2];
        ours.read_exact(&mut port).unwrap();
        let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, u16::from_be_bytes(port));
        // SAFETY: the session owns this unreaped child.
        let pidfd = unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, session.0[0].0, 0u32) as i32;
            assert!(fd >= 0);
            OwnedFd::from_raw_fd(fd)
        };
        let mut stream = dial(&pidfd, target).unwrap();
        stream.set_nonblocking(false).unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        assert_eq!(text, "inside");
        // The same address on the host leads nowhere, and neither does a
        // container that has exited.
        assert!(TcpStream::connect(target).is_err());
        drop(session);
        assert!(dial(&pidfd, target).is_err());
    }
}
