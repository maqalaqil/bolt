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

fn copy(from: &mut File, to: &mut File) {
    // Most connections carry small requests. Grow only for bulk transfers.
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return close(to, Shutdown::Both),
            Ok(count) => {
                if to.write_all(&buffer[..count]).is_err() {
                    return close(from, Shutdown::Both);
                }
                if count == buffer.len() && count < BUFFER {
                    buffer.resize(count * 4, 0);
                }
            }
        }
    }
    close(to, Shutdown::Write);
}

pub fn join(a: File, b: File) -> io::Result<()> {
    let (mut a_in, mut b_out) = (duplicate(&a)?, duplicate(&b)?);
    let (mut b_in, mut a_out) = (b, a);
    let forward = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || copy(&mut a_in, &mut b_out))?;
    copy(&mut b_in, &mut a_out);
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
    fn a_closed_input_still_delivers_the_output() {
        let (mut client, left) = UnixStream::pair().unwrap();
        let (right, mut server) = UnixStream::pair().unwrap();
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
