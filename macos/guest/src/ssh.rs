//! The SSH agent of the Mac user, at the path that Docker Desktop also uses.
//! Private keys stay on the Mac.
use crate::{pump, sys};
use std::{
    fs, io,
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixListener},
    },
};

const PORT: u32 = 4226;
pub const FOLDER: &str = "/run/host-services";
const SOCKET: &str = "/run/host-services/ssh-auth.sock";

pub fn run() -> io::Result<()> {
    let _ = fs::remove_file(SOCKET);
    let listener = UnixListener::bind(SOCKET)?;
    // Any user of a container that mounts this socket may ask for signatures.
    // Other containers cannot see it.
    fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o666))?;
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { continue };
            std::thread::spawn(move || {
                // Without an agent on the Mac the client sees a closed socket.
                if let Ok(mac) = sys::connect(PORT) {
                    let _ = pump::join(pump::file(OwnedFd::from(client)), mac);
                }
            });
        }
    });
    Ok(())
}
