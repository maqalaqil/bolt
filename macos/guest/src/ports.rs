//! Published ports. The engine claims a port on the Mac before it reports the
//! container as started, and the Mac dials back for every client.
use crate::{pump, sys};
use std::{
    fs::{self, File},
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr, TcpStream},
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
                let _ = pump::join(pump::file(OwnedFd::from(claim)), mac);
            }
        });
    }
}

fn dial(mut client: File) -> io::Result<()> {
    let mut port = [0u8; 2];
    client.read_exact(&mut port)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, u16::from_be_bytes(port)));
    let server = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    server.set_nodelay(true)?;
    pump::join(client, pump::file(OwnedFd::from(server)))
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
