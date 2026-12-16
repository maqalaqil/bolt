//! Names for the engine, answered by the Mac. Its resolver knows the VPN and
//! per-domain servers that the address translation of macOS ignores.
use std::io::{self, Read, Write};

/// Only the engine asks here. Containers have network stacks of their own.
pub const ADDRESS: &str = "127.0.0.2";
const HEADER: usize = 12;
/// What a client accepts over UDP without and with the extended option.
const CLASSIC: usize = 512;
const EXTENDED: usize = 1232;

fn exchange(mac: &mut (impl Read + Write), query: &[u8]) -> io::Result<Vec<u8>> {
    write(mac, query)?;
    read(mac)
}

fn write(to: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let size = u16::try_from(message.len()).map_err(io::Error::other)?;
    to.write_all(&[&size.to_be_bytes(), message].concat())
}

fn read(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut size = [0; 2];
    from.read_exact(&mut size)?;
    let mut message = vec![0; u16::from_be_bytes(size).into()];
    from.read_exact(&mut message)?;
    Ok(message)
}

/// The length of the header and the only question.
fn question(message: &[u8]) -> Option<usize> {
    let mut at = HEADER;
    loop {
        let label = usize::from(*message.get(at)?);
        at += label + 1;
        match label {
            0 => break,
            1..64 => (),
            _ => return None,
        }
    }
    (at + 4 <= message.len()).then_some(at + 4)
}

/// Tell the client to ask again over TCP if the reply is too large for UDP.
fn fit(query: &[u8], mut reply: Vec<u8>) -> Vec<u8> {
    let extended = query.len() >= HEADER && query[10..12] != [0, 0];
    if reply.len() <= if extended { EXTENDED } else { CLASSIC } {
        return reply;
    }
    reply.truncate(question(&reply).unwrap_or(HEADER));
    reply[2] |= 2;
    reply[6..HEADER].fill(0);
    reply
}

/// Say at once that the Mac did not answer, so the client need not wait.
fn failure(query: &[u8]) -> Option<Vec<u8>> {
    let end = question(query)?;
    let mut reply = query[..end].to_vec();
    reply[2] = 0x80 | reply[2] & 0x79;
    reply[3] = 0x82;
    reply[6..HEADER].fill(0);
    Some(reply)
}

#[cfg(target_os = "linux")]
pub use linux::run;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::sys;
    use std::{
        net::{TcpListener, TcpStream, UdpSocket},
        sync::Arc,
        time::Duration,
    };

    const PORT: u32 = 4227;
    /// Slow names must not hold up others.
    const WORKERS: usize = 32;
    const STACK: usize = 64 << 10;

    fn ask(query: &[u8]) -> io::Result<Vec<u8>> {
        let mut mac = sys::connect(PORT)?;
        exchange(&mut mac, query)
    }

    fn datagrams(socket: &UdpSocket) {
        let mut buffer = [0; 1024];
        loop {
            let Ok((size, client)) = socket.recv_from(&mut buffer) else {
                continue;
            };
            let query = &buffer[..size];
            if let Some(reply) = ask(query).ok().or_else(|| failure(query)) {
                let _ = socket.send_to(&fit(query, reply), client);
            }
        }
    }

    fn stream(mut client: TcpStream) -> io::Result<()> {
        client.set_read_timeout(Some(Duration::from_secs(10)))?;
        loop {
            let query = read(&mut client)?;
            let reply = ask(&query)
                .ok()
                .or_else(|| failure(&query))
                .ok_or(io::ErrorKind::InvalidData)?;
            write(&mut client, &reply)?;
        }
    }

    pub fn run() -> io::Result<()> {
        let socket = Arc::new(UdpSocket::bind((ADDRESS, 53))?);
        let listener = TcpListener::bind((ADDRESS, 53))?;
        let small = || std::thread::Builder::new().stack_size(STACK);
        for _ in 0..WORKERS {
            let socket = socket.clone();
            small().spawn(move || datagrams(&socket))?;
        }
        small().spawn(move || {
            for client in listener.incoming().flatten() {
                let _ = small().spawn(move || stream(client));
            }
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERY: &[u8] = b"\x12\x34\x01\0\0\x01\0\0\0\0\0\0\x04bolt\x04test\0\0\x01\0\x01";

    #[test]
    fn large_replies_ask_for_tcp() {
        let mut reply = QUERY.to_vec();
        reply[2] = 0x81;
        reply[7] = 40;
        assert_eq!(fit(QUERY, reply.clone()), reply);
        reply.resize(700, 1);
        let short = fit(QUERY, reply.clone());
        assert_eq!(
            (short.len(), short[2], &short[6..12]),
            (QUERY.len(), 0x83, &[0; 6][..])
        );
        let mut extended = QUERY.to_vec();
        extended[11] = 1;
        assert_eq!(fit(&extended, reply.clone()), reply);
    }

    #[test]
    fn a_silent_mac_is_a_server_failure() {
        let reply = failure(QUERY).unwrap();
        assert_eq!(
            (&reply[..4], &reply[12..]),
            (&[0x12, 0x34, 0x81, 0x82][..], &QUERY[12..])
        );
        for broken in [
            &QUERY[..5],
            &QUERY[..20],
            b"\0\0\0\0\0\x01\0\0\0\0\0\0\xc0\x0c\0\x01\0\x01",
        ] {
            assert_eq!(failure(broken), None);
        }
    }

    #[test]
    fn messages_keep_their_length() {
        struct Mac(io::Cursor<Vec<u8>>, Vec<u8>);
        impl Read for Mac {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.0.read(buffer)
            }
        }
        impl Write for Mac {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.1.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut mac = Mac(io::Cursor::new(b"\0\x03abcd".to_vec()), vec![]);
        assert_eq!(exchange(&mut mac, b"query").unwrap(), b"abc");
        assert_eq!(mac.1, b"\0\x05query");
    }
}
