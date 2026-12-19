//! Read whole tables of the current network namespace over netlink.
use crate::network::netlink::{attributes, messages, Batch, Socket};
use std::io;

const DUMP: u16 = 0x300;
const DONE: u16 = libc::NLMSG_DONE as u16;
const ERROR: u16 = libc::NLMSG_ERROR as u16;

/// One message of a dump: its type and its body, fixed header included.
pub(super) type Entry = (u16, Vec<u8>);

/// Every entry of one table. A protocol or table that the kernel does not
/// offer reads as empty: nothing can be in it.
pub(super) fn table(protocol: i32, kind: u16, header: &[u8]) -> io::Result<Vec<Entry>> {
    let socket = match Socket::open(protocol) {
        Ok(socket) => socket,
        Err(error) if absent(&error) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut batch = Batch::new();
    batch.message(kind, DUMP, header);
    socket.send(&batch)?;
    let mut entries = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: the kernel writes at most the stated length.
        let size = unsafe {
            libc::recv(
                socket.as_raw_fd(),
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
            match kind {
                DONE => return Ok(entries),
                ERROR => {
                    let code = body
                        .get(..4)
                        .map_or(0, |b| i32::from_ne_bytes(b.try_into().unwrap_or_default()));
                    let error = io::Error::from_raw_os_error(-code);
                    return if code == 0 || absent(&error) {
                        Ok(entries)
                    } else {
                        Err(error)
                    };
                }
                _ => entries.push((kind, body.to_vec())),
            }
        }
    }
}

/// Errors that mean the kernel lacks the protocol or the table.
fn absent(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EPROTONOSUPPORT | libc::EAFNOSUPPORT | libc::ENOENT | libc::EOPNOTSUPP)
    )
}

/// The fixed header of a body, then its attributes except `skipped` kinds,
/// in a form that compares equal for equal content.
pub(super) fn canonical(body: &[u8], header: usize, skipped: &[u16]) -> Vec<u8> {
    let (fixed, rest) = body.split_at(header.min(body.len()));
    let mut kept: Vec<(u16, &[u8])> = attributes(rest)
        .filter(|(kind, _)| !skipped.contains(kind))
        .collect();
    kept.sort();
    let mut out = fixed.to_vec();
    for (kind, value) in kept {
        out.extend(kind.to_ne_bytes());
        out.extend((value.len() as u32).to_ne_bytes());
        out.extend(value);
    }
    out
}

/// Only the attributes of `wanted` kinds, after the fixed header.
pub(super) fn selected(body: &[u8], header: usize, wanted: &[u16]) -> Vec<u8> {
    let rest = body.get(header..).unwrap_or_default();
    let skipped: Vec<u16> = attributes(rest)
        .map(|(kind, _)| kind)
        .filter(|kind| !wanted.contains(kind))
        .collect();
    canonical(body, header, &skipped)
}

use std::os::fd::AsRawFd;
