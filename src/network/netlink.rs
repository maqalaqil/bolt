//! Connect containers to a private bridge through rtnetlink. Every request
//! acts on the network namespace in which the socket was opened.
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::CString,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

const REQUEST: u16 = 1;
const ACK: u16 = 4;
const CREATE: u16 = 0x400;
const EXCLUSIVE: u16 = 0x200;
const NESTED: u16 = 0x8000;

/// Netlink messages, padded and ready to send as one datagram.
struct Batch {
    bytes: Vec<u8>,
    start: usize,
    acks: u32,
    sequence: u32,
}

impl Batch {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(1024),
            start: 0,
            acks: 0,
            sequence: 0,
        }
    }

    fn message(&mut self, kind: u16, flags: u16, header: &[u8]) {
        self.start = self.bytes.len();
        self.sequence += 1;
        self.acks += u32::from(flags & ACK != 0);
        self.bytes.extend([0; 4]);
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend((flags | REQUEST).to_ne_bytes());
        self.bytes.extend(self.sequence.to_ne_bytes());
        self.bytes.extend([0; 4]);
        self.bytes.extend(header);
        self.finish();
    }

    // Keep the current message's length right after every addition.
    fn finish(&mut self) {
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let len = (self.bytes.len() - self.start) as u32;
        self.bytes[self.start..self.start + 4].copy_from_slice(&len.to_ne_bytes());
    }

    fn attribute(&mut self, kind: u16, value: &[u8]) {
        self.bytes.extend((value.len() as u16 + 4).to_ne_bytes());
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend(value);
        self.finish();
    }

    fn text(&mut self, kind: u16, value: &str) {
        self.attribute(kind, &[value.as_bytes(), b"\0"].concat());
    }

    fn nest(&mut self, kind: u16, fill: impl FnOnce(&mut Self)) {
        let at = self.bytes.len();
        self.bytes.extend([0; 2]);
        self.bytes.extend((kind | NESTED).to_ne_bytes());
        fill(self);
        let len = (self.bytes.len() - at) as u16;
        self.bytes[at..at + 2].copy_from_slice(&len.to_ne_bytes());
        self.finish();
    }
}

struct Socket(OwnedFd);

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

impl Socket {
    fn open(protocol: i32) -> io::Result<Self> {
        // SAFETY: socket returns a new descriptor on success.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn send(&self, batch: &Batch) -> io::Result<()> {
        // SAFETY: the live buffer is passed with its exact length. An
        // unconnected netlink socket addresses the kernel.
        let sent = unsafe {
            libc::send(
                self.as_raw_fd(),
                batch.bytes.as_ptr().cast(),
                batch.bytes.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send a batch and wait for every requested acknowledgement.
    fn run(&self, batch: &Batch) -> io::Result<()> {
        self.send(batch)?;
        let mut left = batch.acks;
        let mut buffer = [0u8; 8192];
        while left > 0 {
            // SAFETY: the kernel writes at most the stated length.
            let size = unsafe {
                libc::recv(
                    self.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if size < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            for (kind, body) in messages(&buffer[..size as usize]) {
                if kind != libc::NLMSG_ERROR as u16 || body.len() < 4 {
                    continue;
                }
                let code = i32::from_ne_bytes(body[..4].try_into().unwrap());
                if code != 0 {
                    return Err(io::Error::from_raw_os_error(-code));
                }
                left -= 1;
            }
        }
        Ok(())
    }
}

/// Split a received datagram into message types and bodies.
fn messages(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u32::from_ne_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(4..6)?.try_into().ok()?);
        let body = data.get(16..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

/// Split a message body, after its fixed header, into attributes.
#[cfg(test)]
fn attributes(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(2..4)?.try_into().ok()?) & 0x3fff;
        let body = data.get(4..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

// struct ifinfomsg
fn link(index: u32, up: Option<bool>) -> [u8; 16] {
    let mut header = [0; 16];
    let flag = libc::IFF_UP as u32;
    header[4..8].copy_from_slice(&index.to_ne_bytes());
    if let Some(up) = up {
        header[8..12].copy_from_slice(&(if up { flag } else { 0 }).to_ne_bytes());
        header[12..16].copy_from_slice(&flag.to_ne_bytes());
    }
    header
}

const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const VETH_INFO_PEER: u16 = 1;

/// The index of an interface, or 0 without one of this name.
fn index(name: &str) -> Result<u32> {
    let name = CString::new(name)?;
    // SAFETY: the name stays live and NUL terminated.
    Ok(unsafe { libc::if_nametoindex(name.as_ptr()) })
}

fn create(socket: &Socket, name: &str, bridge: u32, pid: libc::pid_t) -> io::Result<()> {
    let mut batch = Batch::new();
    let flags = CREATE | EXCLUSIVE | ACK;
    batch.message(libc::RTM_NEWLINK, flags, &link(0, Some(true)));
    batch.text(libc::IFLA_IFNAME, name);
    batch.attribute(libc::IFLA_MASTER, &bridge.to_ne_bytes());
    batch.nest(libc::IFLA_LINKINFO, |b| {
        b.text(IFLA_INFO_KIND, "veth");
        b.nest(IFLA_INFO_DATA, |b| {
            b.nest(VETH_INFO_PEER, |b| {
                b.bytes.extend(link(0, None));
                b.text(libc::IFLA_IFNAME, "eth0");
                b.attribute(libc::IFLA_NET_NS_PID, &pid.to_ne_bytes());
            });
        });
    });
    socket.run(&batch)
}

/// Switch an interface off, which silences it at once. The kernel deletes it
/// together with the namespace of its other end. Deleting or renaming it here
/// would make each start wait several milliseconds for the kernel.
fn silence(socket: &Socket, index: u32, rename: bool) -> Result<()> {
    let mut batch = Batch::new();
    batch.message(libc::RTM_NEWLINK, ACK, &link(index, Some(false)));
    if rename {
        batch.message(libc::RTM_NEWLINK, ACK, &link(index, None));
        batch.text(libc::IFLA_IFNAME, &format!("old{index:x}"));
    }
    match socket.run(&batch) {
        // The kernel has deleted it in the meantime.
        Err(error) if error.raw_os_error() != Some(libc::ENODEV) => {
            Err(error).context("switching off a finished container's interface")
        }
        _ => Ok(()),
    }
}

/// Names for interfaces of one address. Usually the first is free.
const NAMES: u32 = 16;

/// Connect the network namespace of `pid` to a bridge, with an interface
/// called eth0. `name` belongs to the container's address. If an interface
/// has it already, the container that had this address has ended, but the
/// kernel has not removed its namespace yet. That interface has the same IP
/// and MAC, would answer for the new one and receive its traffic.
pub(super) fn plug(name: &str, bridge: &str, pid: libc::pid_t) -> Result<()> {
    let failed = "connecting the container to its bridge";
    let bridge = index(bridge)?;
    ensure!(bridge != 0, "{failed}: it does not exist");
    for _ in 0..8 {
        let mut free = None;
        for number in 0..NAMES {
            let name = match number {
                0 => name.to_owned(),
                _ => format!("{name}-{number}"),
            };
            let found = index(&name)?;
            let last = number == NAMES - 1 && free.is_none();
            if found != 0 {
                // A failed request can leave replies, so use a new socket.
                let socket = Socket::open(libc::NETLINK_ROUTE).context(failed)?;
                silence(&socket, found, last)?;
            }
            if found == 0 || last {
                free.get_or_insert(name);
            }
        }
        let socket = Socket::open(libc::NETLINK_ROUTE).context(failed)?;
        match create(&socket, &free.unwrap_or_default(), bridge, pid) {
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) => (),
            result => return result.context(failed),
        }
    }
    bail!("{failed}: the name {name} stays in use")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_attributes_keep_exact_lengths_and_padding() {
        let mut batch = Batch::new();
        batch.message(9, ACK, &[1, 2, 3, 4]);
        batch.nest(7, |b| {
            b.text(1, "ab");
            b.attribute(2, &[9]);
        });
        batch.message(8, 0, &[]);
        let all: Vec<_> = messages(&batch.bytes).collect();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].0, all[1].0), (9, 8));
        assert_eq!(batch.acks, 1);
        let outer: Vec<_> = attributes(&all[0].1[4..]).collect();
        assert_eq!(outer.len(), 1);
        assert_eq!(outer[0].0, 7);
        let inner: Vec<_> = attributes(outer[0].1).collect();
        assert_eq!(inner, [(1, &b"ab\0"[..]), (2, &[9][..])]);
    }

    #[test]
    fn malformed_datagrams_end_iteration() {
        for bad in [&[][..], &[1; 3], &[255; 20], &[0; 16]] {
            assert_eq!(messages(bad).count(), 0);
        }
        assert_eq!(attributes(&[3, 0, 1, 0]).count(), 0);
        assert_eq!(attributes(&[9, 0, 1, 0, 5]).count(), 0);
    }
}
