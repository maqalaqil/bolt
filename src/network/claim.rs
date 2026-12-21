//! Published ports when another system is "the host". In the virtual machine
//! of Bolt for macOS, users expect a port to open on the Mac. That system
//! listens there and passes its clients to a private port on this one.
use super::ports::Protocol;
use std::{
    env, io,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

static HOOK: LazyLock<Option<PathBuf>> =
    LazyLock::new(|| env::var_os("BOLT_PORT_HOOK").map(PathBuf::from));
const ANSWER: Duration = Duration::from_secs(10);
const RELEASE: Duration = Duration::from_secs(2);

/// The socket that opens ports elsewhere. None on an ordinary host.
pub(super) fn hook() -> Option<&'static Path> {
    HOOK.as_deref()
}

/// A port stays open on the other system for as long as this exists, also if
/// this process is killed.
#[derive(Debug)]
pub(crate) struct Claim {
    control: UnixStream,
    mirror: Option<OwnedFd>,
    owner: u32,
}

impl Claim {
    pub(super) fn mirror(&mut self, socket: &OwnedFd) -> io::Result<()> {
        self.mirror = Some(socket.try_clone()?);
        Ok(())
    }

    /// A shared publisher will shut down its listener on withdrawal.
    pub(super) fn handoff(&mut self) {
        self.mirror = None;
    }

    /// Open a port there and send its clients to 127.0.0.1:`dial` here. The
    /// other system chooses when `port` is 0.
    pub(super) fn open(
        hook: &Path,
        protocol: Protocol,
        address: Option<IpAddr>,
        port: u16,
        dial: u16,
    ) -> io::Result<(SocketAddr, Self)> {
        let mut stream = UnixStream::connect(hook)?;
        stream.set_read_timeout(Some(ANSWER))?;
        let host = address.map_or("*".to_owned(), |ip| ip.to_string());
        stream.write_all(format!("{protocol} {host} {port} {dial}\n").as_bytes())?;
        let mut answer = Vec::new();
        let mut byte = [0];
        while answer.len() < 256 && stream.read(&mut byte)? == 1 && byte[0] != b'\n' {
            answer.push(byte[0]);
        }
        let answer = String::from_utf8_lossy(&answer);
        if answer == "used" {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let opened = answer.strip_prefix("ok ").and_then(|p| p.parse().ok());
        let Some(port) = opened.filter(|&port| port != 0) else {
            return Err(io::Error::other(answer.into_owned()));
        };
        let ip = address.unwrap_or(Ipv4Addr::UNSPECIFIED.into());
        Ok((
            SocketAddr::new(ip, port),
            Self {
                control: stream,
                mirror: None,
                owner: std::process::id(),
            },
        ))
    }
}

impl Drop for Claim {
    /// Return once the port is free, so that the next container can use it.
    fn drop(&mut self) {
        // A forked child may close its copy, never the owning process's claim.
        if self.owner != std::process::id() {
            return;
        }
        // Forked children can still hold this listener when the relay exits.
        // Stop accepting on every descriptor before releasing the Mac port.
        if let Some(socket) = self.mirror.take() {
            // SAFETY: this is the TCP mirror owned by this claim.
            unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
        }
        let _ = self.control.shutdown(Shutdown::Write);
        let _ = self.control.set_read_timeout(Some(RELEASE));
        let _ = self.control.read(&mut [0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixListener,
        thread,
    };

    #[test]
    fn a_claim_reports_the_port_and_waits_for_its_release() {
        let folder = env::temp_dir().join(format!("bolt-port-hook-{}", std::process::id()));
        let _ = std::fs::remove_file(&folder);
        let listener = UnixListener::bind(&folder).unwrap();
        let other = thread::spawn(move || {
            let mut lines = Vec::new();
            for answer in ["ok 32768\n", "used\n", "no such address\n"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                lines.push(line);
                stream.write_all(answer.as_bytes()).unwrap();
                // The end of a successful claim.
                if answer.starts_with("ok") {
                    assert_eq!(input.read_line(&mut String::new()).unwrap(), 0);
                    thread::sleep(Duration::from_millis(50));
                }
            }
            lines
        });
        let local = Some(IpAddr::from(Ipv4Addr::LOCALHOST));
        let (address, claim) = Claim::open(&folder, Protocol::Tcp, None, 0, 4000).unwrap();
        assert_eq!(address, "0.0.0.0:32768".parse().unwrap());
        let release = std::time::Instant::now();
        drop(claim);
        assert!(release.elapsed() >= Duration::from_millis(50));
        let taken = Claim::open(&folder, Protocol::Udp, local, 53, 4001).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AddrInUse);
        let error = Claim::open(&folder, Protocol::Tcp, local, 80, 4002).unwrap_err();
        assert_eq!(error.to_string(), "no such address");
        assert_eq!(
            other.join().unwrap(),
            [
                "tcp * 0 4000\n",
                "udp 127.0.0.1 53 4001\n",
                "tcp 127.0.0.1 80 4002\n"
            ]
        );
        std::fs::remove_file(&folder).unwrap();
    }

    #[test]
    fn a_released_mirror_stops_listening_even_with_inherited_handles() {
        let (control, peer) = UnixStream::pair().unwrap();
        drop(peer);
        let mut claim = Claim {
            control,
            mirror: None,
            owner: std::process::id(),
        };
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let local = listener.local_addr().unwrap();
        let inherited = listener.try_clone().unwrap();
        claim.mirror(&listener.into()).unwrap();
        assert_eq!(
            std::net::TcpListener::bind(local).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        drop(claim);
        let _reused = std::net::TcpListener::bind(local).unwrap();
        drop(inherited);
    }
}
