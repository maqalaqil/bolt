//! Join two stream sockets. Each direction closes on its own, because Docker
//! clients end standard input while they still read the output.
use std::{
    fs::File,
    io::{self, Read, Write},
    net::Shutdown,
    os::fd::{AsRawFd, FromRawFd},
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

/// Like `write_all`, but macOS answers a large write to a Unix socket with
/// ENOBUFS when it is short of kernel buffers for a moment. Wait and retry
/// then instead of ending the connection.
fn send(to: &mut File, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match to.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => data = &data[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.raw_os_error() == Some(libc::ENOBUFS) => {
                std::thread::sleep(std::time::Duration::from_millis(1));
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
