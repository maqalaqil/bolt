//! Host listeners are bound before unshare. The relay and DNS run entirely
//! inside the private project network. Only explicit slirp uses a host helper.
mod bridge;
mod dns;
use anyhow::{bail, ensure, Context, Result};
pub use bridge::Link;
use std::{
    collections::BTreeMap,
    fs, io,
    net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener, TcpStream},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    None,
    Loopback,
    Bridge,
    Slirp,
}

#[derive(Default)]
pub struct Mode {
    requested: Option<Kind>,
    ports: BTreeMap<u16, u16>,
    service: Option<String>,
    address: Option<Ipv4Addr>,
}

impl Mode {
    pub fn set(&mut self, mode: &str) -> Result<()> {
        ensure!(self.requested.is_none(), "duplicate network mode");
        let kind = match mode {
            "none" => Kind::None,
            "loopback" => Kind::Loopback,
            "bridge" => Kind::Bridge,
            "slirp" => Kind::Slirp,
            _ => bail!("expected --network none, loopback, bridge or slirp"),
        };
        ensure!(
            kind != Kind::None || self.ports.is_empty(),
            "cannot publish with --network none"
        );
        self.requested = Some(kind);
        Ok(())
    }

    fn kind(&self) -> Kind {
        self.requested.unwrap_or(if self.ports.is_empty() {
            Kind::None
        } else {
            Kind::Loopback
        })
    }

    pub fn enabled(&self) -> bool {
        self.kind() != Kind::None
    }

    pub fn bridged(&self) -> bool {
        matches!(self.kind(), Kind::Bridge | Kind::Slirp)
    }

    pub fn service_name(&mut self, name: &str) -> Result<()> {
        if self.bridged() {
            ensure!(
                !name.eq_ignore_ascii_case("localhost")
                    && !name.to_ascii_lowercase().ends_with(".localhost")
                    && name.bytes().any(|b| b.is_ascii_alphabetic())
                    && name.split('.').all(|part| (1..=63).contains(&part.len())
                        && !part.starts_with('-')
                        && !part.ends_with('-')
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
                "invalid or reserved DNS service name {name:?}"
            );
            self.service = Some(name.to_ascii_lowercase());
        }
        Ok(())
    }

    pub fn resolver(&self) -> Option<Ipv4Addr> {
        self.bridged().then_some(bridge::DNS)
    }

    pub fn link(&self) -> Result<Option<Link>> {
        if !self.bridged() {
            return Ok(None);
        }
        Link::new(
            self.address.context("private network is not initialized")?,
            self.kind() == Kind::Slirp,
        )
        .map(Some)
    }

    pub fn clone_flags(&self) -> Result<i32> {
        ensure!(
            !self.enabled() || self.address.is_some(),
            "private network is not initialized"
        );
        Ok(if self.kind() == Kind::Loopback {
            0
        } else {
            libc::CLONE_NEWNET
        })
    }

    pub fn publish(&mut self, spec: &str) -> Result<()> {
        ensure!(
            self.requested != Some(Kind::None),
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
}

#[derive(Default)]
struct Layout {
    kind: Option<Kind>,
    services: BTreeMap<String, Ipv4Addr>,
    ports: BTreeMap<u16, SocketAddrV4>,
    addresses: Vec<Ipv4Addr>,
}

fn layout<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<Layout> {
    let mut plan = Layout::default();
    let mut targets = BTreeMap::new();
    for mode in modes.into_iter().filter(|m| m.enabled()) {
        let kind = mode.kind();
        ensure!(
            *plan.kind.get_or_insert(kind) == kind,
            "choose one network mode for connected services (loopback, bridge or slirp)"
        );
        let index = plan.addresses.len();
        let addr = if mode.bridged() {
            // Leave infrastructure and the entire slirp DHCP range free.
            ensure!(index < 223, "at most 223 bridged services per project");
            let addr = Ipv4Addr::new(10, 0, 2, 32 + index as u8);
            if let Some(name) = &mode.service {
                ensure!(
                    plan.services.insert(name.clone(), addr).is_none(),
                    "duplicate DNS name {name}"
                );
            }
            addr
        } else {
            Ipv4Addr::LOCALHOST
        };
        plan.addresses.push(addr);
        for (&host, &port) in &mode.ports {
            let target = SocketAddrV4::new(addr, port);
            ensure!(
                *targets.entry(target).or_insert(index) == index,
                "private TCP port {port} is published by more than one service"
            );
            ensure!(
                plan.ports.insert(host, target).is_none(),
                "duplicate published port {host}"
            );
        }
    }
    ensure!(
        plan.ports.len() <= 32,
        "at most 32 published ports per project"
    );
    Ok(plan)
}

pub fn validate<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<()> {
    layout(modes).map(drop)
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

#[derive(Default)]
pub struct Session(Vec<(libc::pid_t, &'static str)>);

impl Session {
    pub fn start<'a>(modes: impl IntoIterator<Item = &'a mut Mode>) -> Result<Self> {
        let modes: Vec<_> = modes.into_iter().filter(|m| m.enabled()).collect();
        let mut session = Self::default();
        let plan = layout(modes.iter().map(|m| &**m))?;
        let Some(kind) = plan.kind else {
            return Ok(session);
        };
        let mut listeners = Vec::new();
        for (host, target) in plan.ports {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, host))
                .with_context(|| format!("binding 127.0.0.1:{host}"))?;
            listener.set_nonblocking(true)?;
            listeners.push((listener, target));
        }
        let outbound = if kind == Kind::Slirp {
            Some(bridge::prepare_slirp(&mut session)?)
        } else {
            None
        };
        private_loopback()?;
        if matches!(kind, Kind::Bridge | Kind::Slirp) {
            bridge::start(&mut session, plan.services, outbound)?;
        }
        if !listeners.is_empty() {
            session.spawn("TCP relay", move |parent| relay(parent, listeners))?;
        }
        session.check()?;
        for (mode, address) in modes.into_iter().zip(plan.addresses) {
            mode.address = Some(address);
        }
        Ok(session)
    }

    fn spawn(&mut self, name: &'static str, run: impl FnOnce(u32) -> Result<()>) -> Result<()> {
        let parent = std::process::id();
        // SAFETY: the launcher is single threaded. Helpers never return to
        // caller code and explicitly close unrelated descriptors before work.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).with_context(|| format!("starting {name}"));
        }
        if pid == 0 {
            let code = match run(parent) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("bolt: {name}: {e:#}");
                    125
                }
            };
            unsafe { libc::_exit(code) }
        }
        self.0.push((pid, name));
        Ok(())
    }

    // Unlike the service loop, a foreground launch has no periodic wakeups.
    // Watch all direct children together so a dead helper cancels even an
    // indefinitely blocked payload. The offline path keeps its single wait.
    pub fn wait(&mut self, child: &mut crate::runtime::Child) -> Result<i32> {
        if !self.0.is_empty() {
            let mut handles = vec![child.pidfd()?];
            for &(pid, _) in &self.0 {
                // SAFETY: each unreaped child pins its PID until check or Drop.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
                if fd < 0 {
                    return Err(io::Error::last_os_error()).context("monitoring network helper");
                }
                handles.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            let mut fds: Vec<_> = handles
                .iter()
                .map(|fd| libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            loop {
                // SAFETY: all handles stay live for the duration of poll.
                if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e).context("waiting for networked job");
                }
                self.check()?;
                if fds[0].revents != 0 {
                    break;
                }
            }
        }
        child.wait()
    }

    pub fn check(&mut self) -> Result<()> {
        for (i, &(pid, name)) in self.0.iter().enumerate() {
            let got = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            if got == pid {
                self.0.swap_remove(i);
                bail!("{name} exited early");
            }
            if got < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err).with_context(|| format!("checking {name}"));
                }
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for (pid, _) in self.0.drain(..).rev() {
            // SAFETY: our own direct, unreaped child. It owns any worker threads.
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

// Called only in a fresh fork. Keep descriptors in ascending order.
fn isolate(parent: u32, keep: impl IntoIterator<Item = i32>) -> Result<()> {
    // SAFETY: private descriptor table, before any helper threads start.
    unsafe {
        ensure!(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == 0);
        ensure!(libc::getppid() as u32 == parent);
        let mut first = 3u32;
        for fd in keep {
            let fd = fd as u32;
            ensure!(fd >= first);
            if fd > first {
                ensure!(libc::syscall(libc::SYS_close_range, first, fd - 1, 0u32) == 0);
            }
            first = fd + 1;
        }
        ensure!(libc::syscall(libc::SYS_close_range, first, u32::MAX, 0u32) == 0);
    }
    Ok(())
}

const MAX_CONNECTIONS: usize = 64;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn forward(mut client: TcpStream, target: SocketAddrV4) -> io::Result<()> {
    let mut server = TcpStream::connect_timeout(&target.into(), Duration::from_secs(2))?;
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

fn relay(parent: u32, listeners: Vec<(TcpListener, SocketAddrV4)>) -> Result<()> {
    isolate(parent, listeners.iter().map(|(l, _)| l.as_raw_fd()))?;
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
    fn bridge_addresses_exclude_infrastructure_and_broadcast() {
        let modes: Vec<_> = (0..224)
            .map(|_| {
                let mut mode = Mode::default();
                mode.set("bridge").unwrap();
                mode
            })
            .collect();
        let plan = layout(&modes[..223]).unwrap();
        assert_eq!(plan.addresses.first(), Some(&Ipv4Addr::new(10, 0, 2, 32)));
        assert_eq!(plan.addresses.last(), Some(&Ipv4Addr::new(10, 0, 2, 254)));
        assert!(validate(&modes).is_err());
        assert!(modes[0].clone_flags().is_err());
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
