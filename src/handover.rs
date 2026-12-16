//! Native commands open what they want to mount and send the open files with
//! their request. The server then knows that the caller had access to exactly
//! these files. A path alone proves nothing: a container that was given the
//! socket could name any path of the host.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io,
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
};

/// One file for each possible mount, and the namespace of the sender.
pub(crate) const MAX_FILES: usize = 65;
const CONTROL: usize = 512;

/// The same file, also after a restart of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    pub(crate) fn of(file: &File) -> io::Result<Self> {
        let found = file.metadata()?;
        Ok(Self {
            device: found.dev(),
            inode: found.ino(),
        })
    }
}

/// The user namespace of this process, as a file. A process in a container
/// cannot open the namespace outside of it, not even as the same host user.
pub(crate) fn namespace() -> io::Result<File> {
    File::open("/proc/self/ns/user")
}

#[repr(align(8))]
struct Control([u8; CONTROL]);

/// Read from a client and keep the files that it sent along.
pub(crate) fn receive(
    stream: &UnixStream,
    buffer: &mut [u8],
    files: &mut Vec<File>,
) -> io::Result<usize> {
    let mut control = Control([0; CONTROL]);
    let mut vector = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: the message points at live buffers of the announced sizes. Each
    // received descriptor is owned by exactly one File, also on failure.
    let (count, flags) = unsafe {
        let mut message: libc::msghdr = zeroed();
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = CONTROL as _;
        let count = libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC);
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            let found = &*header;
            if found.cmsg_level == libc::SOL_SOCKET && found.cmsg_type == libc::SCM_RIGHTS {
                let size = found.cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(header).cast::<i32>();
                for index in 0..size / size_of::<i32>() {
                    files.push(File::from_raw_fd(data.add(index).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
        (count as usize, message.msg_flags)
    };
    if flags & libc::MSG_CTRUNC != 0 || files.len() > MAX_FILES {
        files.clear();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many open files in one request",
        ));
    }
    Ok(count)
}

/// Who may hand over files: the account of the server, outside of containers.
#[derive(Debug)]
pub(crate) struct Trusted {
    namespace: Identity,
}

impl Trusted {
    /// Call this before the server joins the namespace of its containers.
    pub(crate) fn here() -> Result<Self> {
        Ok(Self {
            namespace: Identity::of(&namespace()?)?,
        })
    }

    /// The files that a client showed, if it may do so. The first one is its
    /// own user namespace.
    pub(crate) fn identities(&self, stream: &UnixStream, files: &[File]) -> Result<Vec<Identity>> {
        let Some((origin, files)) = files.split_first() else {
            return Ok(Vec::new());
        };
        // SAFETY: geteuid has no preconditions.
        let own = unsafe { libc::geteuid() };
        ensure!(
            peer(stream)? == own && Identity::of(origin)? == self.namespace,
            "only commands of the server's own account can share files, and not from a container"
        );
        Ok(files.iter().map(Identity::of).collect::<io::Result<_>>()?)
    }
}

fn peer(stream: &UnixStream) -> io::Result<u32> {
    // SAFETY: a live socket and an output value of the announced size.
    unsafe {
        let mut found: libc::ucred = zeroed();
        let mut size = size_of::<libc::ucred>() as libc::socklen_t;
        let target = (&raw mut found).cast();
        let (level, name) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
        if libc::getsockopt(stream.as_raw_fd(), level, name, target, &mut size) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(found.uid)
    }
}

/// Send the first bytes of a request together with open files.
pub(crate) fn send(stream: &UnixStream, bytes: &[u8], files: &[OwnedFd]) -> io::Result<usize> {
    let size = std::mem::size_of_val(files);
    if files.len() > MAX_FILES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many files to share in one request",
        ));
    }
    let mut control = Control([0; CONTROL]);
    let mut vector = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: the control buffer holds one message with MAX_FILES descriptors
    // and the kernel only reads from both buffers.
    unsafe {
        let mut message: libc::msghdr = zeroed();
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        if !files.is_empty() {
            message.msg_control = control.0.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size as u32) as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size as u32) as _;
            let data = libc::CMSG_DATA(header).cast::<i32>();
            for (index, file) in files.iter().enumerate() {
                data.add(index).write_unaligned(file.as_raw_fd());
            }
        }
        match libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) {
            count if count < 0 => Err(io::Error::last_os_error()),
            count => Ok(count as usize),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(size_of::<libc::cmsghdr>() + MAX_FILES * 4 <= CONTROL);

    #[test]
    fn files_arrive_with_the_request_and_keep_their_identity() -> Result<()> {
        let (client, server) = UnixStream::pair()?;
        let shown = File::open("/")?;
        let files = [namespace()?.into(), shown.try_clone()?.into()];
        assert_eq!(send(&client, b"request", &files)?, 7);
        let (mut buffer, mut received) = ([0; 16], Vec::new());
        assert_eq!(receive(&server, &mut buffer, &mut received)?, 7);
        assert_eq!(&buffer[..7], b"request");
        let trusted = Trusted::here()?;
        assert_eq!(
            trusted.identities(&server, &received)?,
            [Identity::of(&shown)?]
        );
        // Without the namespace, and from another one, nothing is accepted.
        assert!(trusted.identities(&server, &received[1..]).is_err());
        assert!(trusted.identities(&server, &[])?.is_empty());
        Ok(())
    }

    #[test]
    fn a_client_cannot_fill_the_table_of_open_files() -> Result<()> {
        let (client, server) = UnixStream::pair()?;
        let files: Vec<OwnedFd> = (0..MAX_FILES)
            .map(|_| Ok(File::open("/")?.into()))
            .collect::<io::Result<_>>()?;
        let mut received = Vec::new();
        send(&client, b"a", &files)?;
        receive(&server, &mut [0; 4], &mut received)?;
        assert_eq!(received.len(), MAX_FILES);
        send(&client, b"b", &files[..1])?;
        assert!(receive(&server, &mut [0; 4], &mut received).is_err());
        assert!(received.is_empty());
        Ok(())
    }
}
