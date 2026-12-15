//! A job or a Compose project can opt into one private loopback network.
//! The launcher binds *only* requested host localhost listeners before unshare.
//! New connections from the relay originate inside the new network namespace.
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs, io,
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    os::fd::AsRawFd,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

#[derive(Default)]
pub struct Mode {
    requested: Option<bool>,
    ports: BTreeMap<u16, u16>,
    joined: bool,
}

impl Mode {
    pub fn set(&mut self, mode: &str) -> Result<()> {
        ensure!(self.requested.is_none(), "duplicate network mode");
        ensure!(
            matches!(mode, "none" | "loopback"),
            "expected --network none or loopback"
        );
        ensure!(
            mode != "none" || self.ports.is_empty(),
            "cannot publish with --network none"
        );
        self.requested = Some(mode == "loopback");
        Ok(())
    }

    pub fn publish(&mut self, spec: &str) -> Result<()> {
        ensure!(
            self.requested != Some(false),
            "cannot publish with --network none"
        );
        let spec = spec.strip_suffix("/tcp").unwrap_or(spec);
        let spec = spec.strip_prefix("127.0.0.1:").unwrap_or(spec);
        let (host, target) = spec
            .split_once(':')
            .context("expected [127.0.0.1:]HOST_PORT:CONTAINER_PORT")?;
        let parse = |s: &str| -> Result<u16> {
            ensure!(
                s.bytes().all(|b| b.is_ascii_digit()),
                "only localhost TCP port mappings are supported"
            );
            let port: u16 = s.parse().context("invalid TCP port")?;
            ensure!(port != 0, "port zero is unsupported");
            Ok(port)
        };
        let host = parse(host)?;
        ensure!(
            self.ports.insert(host, parse(target)?).is_none(),
            "duplicate published port {host}"
        );
        ensure!(self.ports.len() <= 32, "at most 32 published ports");
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        self.requested == Some(true) || !self.ports.is_empty()
    }

    pub fn clone_flags(&self) -> Result<i32> {
        if self.enabled() {
            // Only Session::start can set joined, after successful unshare.
            ensure!(self.joined, "private network is not initialized");
            Ok(0)
        } else {
            Ok(libc::CLONE_NEWNET)
        }
    }
}

fn mappings<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<BTreeMap<u16, u16>> {
    let mut ports = BTreeMap::new();
    let mut targets = BTreeMap::new();
    for (idx, mode) in modes.into_iter().enumerate() {
        for (&host, &target) in &mode.ports {
            ensure!(
                *targets.entry(target).or_insert(idx) == idx,
                "private TCP port {target} is published by more than one service"
            );
            ensure!(
                ports.insert(host, target).is_none(),
                "duplicate published port {host}"
            );
        }
    }
    ensure!(ports.len() <= 32, "at most 32 published ports per project");
    Ok(ports)
}

pub fn validate<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<()> {
    mappings(modes).map(drop)
}

fn private_loopback() -> Result<()> {
    // SAFETY: only the single-threaded, one-shot CLI calls this. All paths
    // after unshare, including errors, terminate in this private namespace.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error()).context("creating private network");
    }
    fs::write("/proc/self/uid_map", format!("0 {uid} 1\n"))?;
    fs::write("/proc/self/setgroups", "deny\n")?;
    fs::write("/proc/self/gid_map", format!("0 {gid} 1\n"))?;
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // SAFETY: the kernel reads a NUL-terminated interface name and returns
    // flags in the ifreq union. No other interface is brought up.
    unsafe {
        let mut req: libc::ifreq = std::mem::zeroed();
        req.ifr_name[0] = b'l' as _;
        req.ifr_name[1] = b'o' as _;
        if libc::ioctl(socket.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut req) < 0 {
            return Err(io::Error::last_os_error()).context("reading private loopback flags");
        }
        req.ifr_ifru.ifru_flags |= libc::IFF_UP as i16;
        if libc::ioctl(socket.as_raw_fd(), libc::SIOCSIFFLAGS as _, &req) < 0 {
            return Err(io::Error::last_os_error()).context("enabling private loopback");
        }
    }
    Ok(())
}

pub struct Session(Option<libc::pid_t>);

impl Session {
    pub fn start<'a>(modes: impl IntoIterator<Item = &'a mut Mode>) -> Result<Self> {
        let modes: Vec<_> = modes.into_iter().filter(|m| m.enabled()).collect();
        if modes.is_empty() {
            return Ok(Self(None));
        }
        let mut listeners = Vec::new();
        for (host, target) in mappings(modes.iter().map(|m| &**m))? {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, host))
                .with_context(|| format!("binding 127.0.0.1:{host}"))?;
            listener.set_nonblocking(true)?;
            listeners.push((listener, target));
        }
        private_loopback()?;
        for mode in modes {
            mode.joined = true;
        }
        if listeners.is_empty() {
            return Ok(Self(None));
        }
        // Keep the launcher single-threaded. The relay has no access to the
        // private control channel, mount locks or other inherited handles.
        let parent = std::process::id();
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("starting TCP relay");
        }
        if pid == 0 {
            let result = relay(parent, listeners);
            unsafe { libc::_exit(if result.is_ok() { 0 } else { 125 }) }
        }
        Ok(Self(Some(pid)))
    }

    pub fn check(&mut self) -> Result<()> {
        if let Some(pid) = self.0 {
            let got = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            if got == pid {
                self.0 = None;
                anyhow::bail!("TCP relay exited early");
            }
            if got < 0 {
                return Err(io::Error::last_os_error()).context("checking TCP relay");
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: our own direct, unreaped child. It owns all relay threads.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                while libc::waitpid(pid, std::ptr::null_mut(), 0) < 0
                    && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                {
                }
            }
        }
    }
}

const MAX_CONNECTIONS: usize = 64;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn forward(mut client: TcpStream, target: u16) -> io::Result<()> {
    let mut server = TcpStream::connect_timeout(
        &(Ipv4Addr::LOCALHOST, target).into(),
        Duration::from_secs(2),
    )?;
    for socket in [&client, &server] {
        socket.set_read_timeout(Some(Duration::from_secs(120)))?;
        socket.set_write_timeout(Some(Duration::from_secs(120)))?;
    }
    let mut input = client.try_clone()?;
    let mut output = server.try_clone()?;
    let upstream = thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut input, &mut output);
        let _ = output.shutdown(Shutdown::Write);
    })?;
    let _ = io::copy(&mut server, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = upstream.join();
    Ok(())
}

fn relay(parent: u32, listeners: Vec<(TcpListener, u16)>) -> Result<()> {
    // SAFETY: after fork we own a private descriptor table. Listener fds
    // were allocated in ascending order before any fork or new threads.
    unsafe {
        ensure!(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == 0);
        ensure!(libc::getppid() as u32 == parent);
        let mut first = 3u32;
        for (listener, _) in &listeners {
            let fd = listener.as_raw_fd() as u32;
            ensure!(fd >= first);
            if fd > first {
                ensure!(libc::syscall(libc::SYS_close_range, first, fd - 1, 0u32) == 0);
            }
            first = fd + 1;
        }
        ensure!(libc::syscall(libc::SYS_close_range, first, u32::MAX, 0u32) == 0);
    }
    let mut fds: Vec<_> = listeners
        .iter()
        .map(|(l, _)| libc::pollfd {
            fd: l.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        // SAFETY: fds and all associated sockets stay live through poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        for (fd, (listener, port)) in fds.iter().zip(&listeners) {
            if fd.revents == 0 {
                continue;
            }
            let (client, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e.into()),
            };
            if ACTIVE.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                continue;
            }
            ACTIVE.fetch_add(1, Ordering::Relaxed);
            let permit = Permit;
            let target = *port;
            let _ = thread::Builder::new().spawn(move || {
                let _permit = permit;
                let _ = forward(client, target);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_service_can_have_aliases_but_two_cannot_own_the_same_port() {
        let mut web = Mode::default();
        let mut other = Mode::default();
        web.publish("8080:80").unwrap();
        web.publish("8081:80").unwrap();
        validate([&web]).unwrap();
        other.publish("8082:80").unwrap();
        assert!(validate([&web, &other]).is_err());
    }

    #[test]
    fn publish_is_local_only_and_requires_session() {
        let mut mode = Mode::default();
        assert_eq!(mode.clone_flags().unwrap(), libc::CLONE_NEWNET);
        mode.publish("127.0.0.1:9080:80/tcp").unwrap();
        assert!(mode.clone_flags().is_err());
        assert!(mode.set("none").is_err());
        assert!(mode.publish("9080:81").is_err());
        for bad in [
            "0:1",
            "80:65536",
            "80",
            "0.0.0.0:80:80",
            "80:80/udp",
            "1:2:3",
        ] {
            assert!(Mode::default().publish(bad).is_err(), "{bad}");
        }
    }
}
