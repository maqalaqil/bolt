//! Published ports. The engine claims a port on the Mac before it reports the
//! container as started, and the Mac dials back for every client.
use crate::{pump, sys};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    os::{fd::OwnedFd, unix::net::UnixListener},
    time::Duration,
};

/// The Mac accepts claims here and the guest accepts dialled clients.
const PORT: u32 = 4223;
pub const HOOK: &str = "/run/bolt/ports.sock";

/// Pass each claim of the engine to the Mac. Closing one end closes the other,
/// so a port never outlives its container or the engine.
fn claims(listener: UnixListener) {
    for claim in listener.incoming() {
        let Ok(claim) = claim else { continue };
        std::thread::spawn(move || {
            if let Ok(mac) = sys::connect(PORT) {
                let _ = pump::join_claim(pump::file(OwnedFd::from(claim)), mac);
            }
        });
    }
}

/// One client on the Mac. It names the protocol and the port that the engine
/// listens on inside Linux.
fn dial(mut client: File) -> io::Result<()> {
    let mut target = [0u8; 3];
    client.read_exact(&mut target)?;
    let port = u16::from_be_bytes([target[1], target[2]]);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if target[0] == 1 {
        return datagrams(client, address);
    }
    let server = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    server.set_nodelay(true)?;
    pump::join(client, pump::file(OwnedFd::from(server)))
}

/// A UDP client of the Mac arrives as a stream of datagrams, each after its
/// size in two bytes.
fn datagrams(client: File, address: SocketAddr) -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.connect(address)?;
    let (mut replies, receiver) = (client.try_clone()?, socket.try_clone()?);
    let back = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut buffer = vec![0u8; 2 + usize::from(u16::MAX)];
            // Only the end of this conversation sets a receive timeout.
            loop {
                match receiver.recv(&mut buffer[2..]) {
                    Ok(size) => {
                        buffer[..2].copy_from_slice(&(size as u16).to_be_bytes());
                        if replies.write_all(&buffer[..2 + size]).is_err() {
                            break;
                        }
                    }
                    // The service is not listening yet, or not any more.
                    Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => (),
                    Err(_) => break,
                }
            }
        })?;
    let mut input = io::BufReader::with_capacity(64 * 1024, client);
    let mut buffer = vec![0u8; usize::from(u16::MAX)];
    let mut size = [0u8; 2];
    while input.read_exact(&mut size).is_ok() {
        let data = &mut buffer[..usize::from(u16::from_be_bytes(size))];
        if input.read_exact(data).is_err() {
            break;
        }
        let _ = socket.send(data);
    }
    // Wake the receiver. Its next call fails at once.
    sys::stop_receiving(&socket);
    let _ = back.join();
    Ok(())
}

pub fn run() -> io::Result<()> {
    let _ = fs::remove_file(HOOK);
    let hook = UnixListener::bind(HOOK)?;
    let clients = sys::listen(PORT)?;
    std::thread::spawn(move || claims(hook));
    std::thread::spawn(move || loop {
        match sys::accept(&clients) {
            Ok(Some(client)) => {
                // A refused connection closes the socket of the Mac client.
                std::thread::spawn(move || dial(client));
            }
            Ok(None) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    });
    Ok(())
}
