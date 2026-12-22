//! Join two stream sockets. Each direction closes on its own, because Docker
//! clients end standard input while they still read the output.
use std::{
    fs::File,
    io::{self, Read, Write},
    net::Shutdown,
    os::fd::{AsRawFd, FromRawFd},
    time::{Duration, Instant},
};

const BUFFER: usize = 256 * 1024;

/// A second handle to the same socket, for the opposite direction.
fn duplicate(file: &File) -> io::Result<File> {
    file.try_clone()
}

fn close(file: &File, how: Shutdown) {
    let how = match how {
        Shutdown::Read => libc::SHUT_RD,
        Shutdown::Write => libc::SHUT_WR,
        Shutdown::Both => libc::SHUT_RDWR,
    };
    // SAFETY: the descriptor stays open while `file` is borrowed.
    unsafe { libc::shutdown(file.as_raw_fd(), how) };
}

/// An oversized Unix socket write can return ENOBUFS repeatedly on macOS.
/// Reduce the attempted size without losing the unsent prefix. Back off only
/// once the write is small, and bound retries if we cannot make progress.
/// Ordinary blocking writes and reads have no new deadline.
fn send(to: &mut File, data: &[u8]) -> io::Result<()> {
    send_with(data, Duration::from_secs(5), |part| to.write(part))
}

fn send_with(
    mut data: &[u8],
    stall_limit: Duration,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
) -> io::Result<()> {
    const SMALL: usize = 1024;
    let mut limit = data.len();
    let mut stalled = None;
    while !data.is_empty() {
        let size = data.len().min(limit);
        match write(&data[..size]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => {
                data = &data[count..];
                stalled = None;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.raw_os_error() == Some(libc::ENOBUFS) => {
                if size > SMALL {
                    limit = (size / 2).max(SMALL);
                    continue;
                }
                if stalled.get_or_insert_with(Instant::now).elapsed() >= stall_limit {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn copy(from: &mut File, to: &mut File, trailer: &[u8]) {
    // Most connections carry small requests. Grow only for bulk transfers.
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return close(to, Shutdown::Both),
            Ok(count) => {
                if send(to, &buffer[..count]).is_err() {
                    // Both ends have to learn of it. Shutting down only the
                    // source left the other end waiting for an end of file
                    // that never came, because the opposite direction still
                    // holds that socket open.
                    close(to, Shutdown::Both);
                    return close(from, Shutdown::Both);
                }
                if count == buffer.len() && count < BUFFER {
                    buffer.resize(count * 4, 0);
                }
            }
        }
    }
    let _ = send(to, trailer);
    close(to, Shutdown::Write);
}

pub fn join(a: File, b: File) -> io::Result<()> {
    relay(a, b, b"")
}

/// A claim is a single request. Make its end readable on the Mac even
/// before virtio delivers the half-close. The reverse stream stays open
/// until the Mac has closed its listeners and acknowledged by closing.
pub fn join_claim(engine: File, mac: File) -> io::Result<()> {
    relay(engine, mac, b"release\n")
}

fn relay(a: File, b: File, trailer: &'static [u8]) -> io::Result<()> {
    let (mut a_in, mut b_out) = (duplicate(&a)?, duplicate(&b)?);
    let (mut b_in, mut a_out) = (b, a);
    let forward = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || copy(&mut a_in, &mut b_out, trailer))?;
    copy(&mut b_in, &mut a_out, b"");
    let _ = forward.join();
    Ok(())
}

pub fn file(socket: impl std::os::fd::IntoRawFd) -> File {
    // SAFETY: into_raw_fd transfers ownership of one open descriptor.
    unsafe { File::from_raw_fd(socket.into_raw_fd()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn buffer_pressure_preserves_partial_writes_and_order() {
        let data = (0..=255).cycle().take(BUFFER + 17).collect::<Vec<u8>>();
        let mut received = Vec::new();
        let mut interrupt = true;
        let mut reject_small_once = true;
        send_with(&data, Duration::from_secs(5), |part| {
            if std::mem::take(&mut interrupt) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Accept a partial first write. Reject all subsequent large
            // attempts, then reject one small write before recovering.
            if !received.is_empty() && (part.len() > 1024 || std::mem::take(&mut reject_small_once))
            {
                return Err(io::Error::from_raw_os_error(libc::ENOBUFS));
            }
            let n = part.len().min(317);
            received.extend_from_slice(&part[..n]);
            Ok(n)
        })
        .unwrap();
        assert!(!reject_small_once);
        assert_eq!(received, data);
    }

    #[test]
    fn persistent_buffer_pressure_returns_an_error_instead_of_spinning() {
        let mut sizes = Vec::new();
        let err = send_with(&[0; 4096], Duration::ZERO, |part| {
            sizes.push(part.len());
            Err(io::Error::from_raw_os_error(libc::ENOBUFS))
        })
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOBUFS));
        assert_eq!(sizes, [4096, 2048, 1024]);
    }

    #[test]
    fn claim_signals_release_and_waits_for_the_host() {
        let (mut engine, left) = UnixStream::pair().unwrap();
        let (right, mut mac) = UnixStream::pair().unwrap();
        for socket in [&engine, &mac] {
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
        }
        let relay = std::thread::spawn(move || join_claim(file(left), file(right)).unwrap());
        const REQUEST: &[u8] = b"tcp 127.0.0.1 4566 4566\n";
        engine.write_all(REQUEST).unwrap();
        let mut received = [0; REQUEST.len()];
        mac.read_exact(&mut received).unwrap();
        assert_eq!(&received, REQUEST);
        mac.write_all(b"ok 4566\n").unwrap();
        engine.read_exact(&mut received[..8]).unwrap();
        assert_eq!(&received[..8], b"ok 4566\n");
        engine.shutdown(Shutdown::Write).unwrap();
        mac.read_exact(&mut received[..8]).unwrap();
        assert_eq!(&received[..8], b"release\n");
        engine.set_nonblocking(true).unwrap();
        assert_eq!(
            engine.read(&mut received).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        engine.set_nonblocking(false).unwrap();
        drop(mac);
        assert_eq!(engine.read(&mut received).unwrap(), 0);
        relay.join().unwrap();
    }

    #[test]
    fn a_closed_input_still_delivers_the_output() {
        let (mut client, left) = UnixStream::pair().unwrap();
        let (right, mut server) = UnixStream::pair().unwrap();
        // Fail instead of hanging the CI job if a direction never ends.
        let limit = Some(std::time::Duration::from_secs(30));
        for socket in [&client, &server] {
            socket.set_read_timeout(limit).unwrap();
            socket.set_write_timeout(limit).unwrap();
        }
        let relay = std::thread::spawn(move || join(file(left), file(right)).unwrap());
        let request = vec![7u8; 3 << 20];
        let sent = request.clone();
        let writer = std::thread::spawn(move || {
            client.write_all(&sent).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).unwrap();
            reply
        });
        let mut received = Vec::new();
        server.read_to_end(&mut received).unwrap();
        assert_eq!(received, request);
        server.write_all(b"late output").unwrap();
        drop(server);
        assert_eq!(writer.join().unwrap(), b"late output");
        relay.join().unwrap();
    }
}
