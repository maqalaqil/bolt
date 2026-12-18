//! Host listeners are bound before unshare. The relay and DNS run entirely
//! inside the private project network. Only an outbound network also opens
//! sockets in the host's namespace.
mod api;
mod bridge;
mod dns;
mod forward;
mod host;
mod netlink;
mod outbound;
mod packet;
mod project;
mod resolv;
mod stream;
use anyhow::{bail, ensure, Context, Result};
pub(crate) use api::{bind_api_ports, Bindings};
pub use bridge::Link;
pub(crate) use bridge::{probe, ADDRESS as GATEWAY};
pub(crate) use project::Project;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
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
    ApiLoopback,
    Bridge,
    Outbound,
}

#[derive(Default)]
pub struct Mode {
    requested: Option<Kind>,
    ports: Vec<Port>,
    names: Vec<String>,
    address: Option<Ipv4Addr>,
    project: Option<Box<project::Endpoint>>,
}

struct Port {
    // Zero asks bind(2) for a host port. Session::start replaces it with
    // the actual port while the listening socket stays open.
    host: u16,
    target: u16,
}

impl Port {
    fn bind(&mut self, address: Ipv4Addr) -> Result<(TcpListener, SocketAddrV4)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.host))
            .with_context(|| format!("binding 127.0.0.1:{}", self.host))?;
        listener.set_nonblocking(true)?;
        self.host = listener.local_addr()?.port();
        Ok((listener, SocketAddrV4::new(address, self.target)))
    }
}

fn port_number(s: &str) -> Result<u16> {
    ensure!(s.bytes().all(|b| b.is_ascii_digit()), "invalid TCP port");
    s.parse().context("invalid TCP port")
}

pub fn container_port(spec: &str) -> Result<u16> {
    let port = port_number(spec.strip_suffix("/tcp").unwrap_or(spec))?;
    ensure!(port != 0, "container port must be in 1–65535");
    Ok(port)
}

impl Mode {
    pub fn set(&mut self, mode: &str) -> Result<()> {
        ensure!(self.requested.is_none(), "duplicate network mode");
        let kind = match mode {
            "none" => Kind::None,
            "loopback" => Kind::Loopback,
            "bridge" => Kind::Bridge,
            "slirp" => Kind::Outbound,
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

    /// A connected job with a network namespace of its own.
    pub(crate) fn owns_namespace(&self) -> bool {
        !matches!(self.kind(), Kind::None | Kind::Loopback)
    }

    pub(crate) fn mode_name(&self) -> &'static str {
        match self.kind() {
            Kind::None => "none",
            Kind::Loopback | Kind::ApiLoopback => "loopback",
            Kind::Bridge => "bridge",
            Kind::Outbound => "slirp",
        }
    }

    pub(crate) fn outbound(&self) -> bool {
        self.kind() == Kind::Outbound
    }

    pub fn bridged(&self) -> bool {
        matches!(self.kind(), Kind::Bridge | Kind::Outbound)
    }

    pub fn service_names(&mut self, name: &str, aliases: &[String]) -> Result<()> {
        if !self.bridged() {
            ensure!(aliases.is_empty(), "DNS aliases require a project bridge");
            return Ok(());
        }
        for name in std::iter::once(name).chain(aliases.iter().map(String::as_str)) {
            ensure!(
                name.len() <= 253
                    && !name.eq_ignore_ascii_case("localhost")
                    && !name.to_ascii_lowercase().ends_with(".localhost")
                    && name.bytes().any(|b| b.is_ascii_alphabetic())
                    && name.split('.').all(|part| (1..=63).contains(&part.len())
                        && !part.starts_with('-')
                        && !part.ends_with('-')
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
                "invalid or reserved DNS name {name:?}"
            );
            self.names.push(name.to_ascii_lowercase());
        }
        Ok(())
    }

    /// The contents of a connected job's resolver file.
    pub fn resolver(&self) -> Option<String> {
        match self.kind() {
            Kind::Bridge => Some(resolv::Config::default().render(bridge::ADDRESS)),
            Kind::Outbound => Some(resolv::Config::host().render(bridge::ADDRESS)),
            _ => None,
        }
    }

    /// The address under which a connected container knows itself.
    pub(crate) fn host_address(&self) -> Option<Ipv4Addr> {
        match self.kind() {
            Kind::None => None,
            Kind::Loopback | Kind::ApiLoopback => Some(Ipv4Addr::LOCALHOST),
            Kind::Bridge | Kind::Outbound => {
                let endpoint = self.api_endpoint().map(|endpoint| endpoint.0);
                endpoint.or(self.address)
            }
        }
    }

    pub fn link(&self) -> Result<Option<Link>> {
        if !self.bridged() {
            return Ok(None);
        }
        Link::new(
            self.address.context("private network is not initialized")?,
            self.kind() == Kind::Outbound,
        )
        .map(Some)
    }

    pub fn clone_flags(&self) -> Result<i32> {
        // Only a CLI loopback job can inherit the launcher's namespace,
        // after Session::start has already created and configured it.
        if self.kind() == Kind::ApiLoopback {
            return Ok(libc::CLONE_NEWNET);
        }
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
        let (host, target) = if let Some(local) = spec.strip_prefix("127.0.0.1:") {
            local
                .split_once(':')
                .context("expected 127.0.0.1:HOST_PORT:CONTAINER_PORT")?
        } else {
            spec.split_once(':').unwrap_or(("", spec))
        };
        let host = if host.is_empty() {
            0
        } else {
            port_number(host)?
        };
        let target = container_port(target)?;
        ensure!(
            !self
                .ports
                .iter()
                .any(|p| p.host == host && (host != 0 || p.target == target)),
            "duplicate published port {spec}"
        );
        ensure!(self.ports.len() < 32, "at most 32 published ports");
        self.ports.push(Port { host, target });
        Ok(())
    }

    pub fn needs_assignment(&self) -> bool {
        self.ports.iter().any(|p| p.host == 0)
    }

    pub fn published(&self, target: Option<u16>) -> Result<String> {
        let mut output = String::new();
        for port in &self.ports {
            if target.is_some_and(|n| n != port.target) {
                continue;
            }
            ensure!(port.host != 0, "TCP port is not bound");
            if target.is_none() {
                write!(output, "{}/tcp -> ", port.target)?;
            }
            writeln!(output, "127.0.0.1:{}", port.host)?;
        }
        ensure!(
            target.is_none() || !output.is_empty(),
            "TCP port is not published"
        );
        Ok(output)
    }
}

#[derive(Default)]
struct Layout {
    kind: Option<Kind>,
    services: BTreeMap<String, Ipv4Addr>,
    addresses: Vec<Ipv4Addr>,
}

fn layout<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<Layout> {
    let mut plan = Layout::default();
    let mut targets = BTreeMap::new();
    let mut hosts = BTreeSet::new();
    let mut published = 0;
    for mode in modes.into_iter().filter(|m| m.enabled()) {
        let kind = mode.kind();
        ensure!(
            kind != Kind::ApiLoopback,
            "API jobs require a per-job network"
        );
        ensure!(
            *plan.kind.get_or_insert(kind) == kind,
            "choose one network mode for connected services (loopback, bridge or slirp)"
        );
        let index = plan.addresses.len();
        let addr = if mode.bridged() {
            // Leave low addresses free for infrastructure.
            ensure!(index < 223, "at most 223 bridged services per project");
            let addr = Ipv4Addr::new(10, 0, 2, 32 + index as u8);
            // Aliases share their owner's address. Claim them in the same
            // namespace as service names so resolution never depends on order.
            for name in &mode.names {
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
        for &Port { host, target: port } in &mode.ports {
            published += 1;
            let target = SocketAddrV4::new(addr, port);
            ensure!(
                *targets.entry(target).or_insert(index) == index,
                "private TCP port {port} is published by more than one service"
            );
            ensure!(
                host == 0 || hosts.insert(host),
                "duplicate published port {host}"
            );
        }
    }
    ensure!(published <= 32, "at most 32 published ports per project");
    Ok(plan)
}

pub fn validate<'a>(modes: impl IntoIterator<Item = &'a Mode>) -> Result<()> {
    layout(modes).map(drop)
}

/// Own the private network that is created next. A launcher without
/// delegated IDs needs its own user namespace and one map for that.
fn private_identity() -> Result<()> {
    if crate::runtime::identity::mapped() {
        return Ok(());
    }
    // SAFETY: only single-threaded, disposable processes call this. All
    // paths after unshare, including errors, terminate in this namespace.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } < 0 {
        return Err(io::Error::last_os_error()).context("creating private network");
    }
    fs::write("/proc/self/uid_map", format!("0 {uid} 1\n"))?;
    fs::write("/proc/self/setgroups", "deny\n")?;
    fs::write("/proc/self/gid_map", format!("0 {gid} 1\n"))?;
    Ok(())
}

/// Only the calling thread moves. Others stay in the host's network.
fn private_network() -> Result<()> {
    // SAFETY: integer arguments only.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error()).context("creating private network");
    }
    allow_low_ports()?;
    bring_up_loopback()
}

fn private_loopback() -> Result<()> {
    private_identity()?;
    private_network()
}

/// Helper threads that only use open sockets give up namespace privileges.
fn unprivileged() -> Result<()> {
    // SAFETY: getuid has no failure mode. Unit tests have no privileges.
    if unsafe { libc::getuid() } != 0 {
        return Ok(());
    }
    crate::runtime::drop_capabilities()
}

/// Let every container user listen on ports below 1024, as Docker does. The
/// setting belongs to the private network namespace of the calling process.
pub(crate) fn allow_low_ports() -> Result<()> {
    fs::write("/proc/sys/net/ipv4/ip_unprivileged_port_start", "0")
        .context("allowing low ports in the private network")
}

pub(crate) fn bring_up_loopback() -> Result<()> {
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

/// Closing a process handle would remove it from the set.
pub struct Watch {
    events: OwnedFd,
    _handles: Vec<OwnedFd>,
}

impl AsRawFd for Watch {
    fn as_raw_fd(&self) -> i32 {
        self.events.as_raw_fd()
    }
}

#[derive(Default)]
pub struct Session(Vec<(libc::pid_t, &'static str)>);

impl Session {
    pub fn start<'a>(jobs: impl IntoIterator<Item = &'a mut crate::runtime::Job>) -> Result<Self> {
        let mut modes: Vec<_> = jobs
            .into_iter()
            .map(|job| &mut job.network)
            .filter(|m| m.enabled())
            .collect();
        let mut session = Self::default();
        let plan = layout(modes.iter().map(|m| &**m))?;
        let Some(kind) = plan.kind else {
            return Ok(session);
        };
        let mut listeners = Vec::new();
        // Reserve every fixed endpoint first so an ephemeral request cannot
        // accidentally take a host port requested by another project member.
        for dynamic in [false, true] {
            for (mode, &addr) in modes.iter_mut().zip(&plan.addresses) {
                for port in &mut mode.ports {
                    if (port.host == 0) != dynamic {
                        continue;
                    }
                    listeners.push(port.bind(addr)?);
                }
            }
        }
        if kind == Kind::Outbound {
            // The helper has to exist before this process leaves the host's
            // network, and can only join the private one afterwards.
            let ready = bridge::prepare_outbound(&mut session, plan.services)?;
            private_loopback()?;
            bridge::start_outbound(ready)?;
        } else {
            private_loopback()?;
            if kind == Kind::Bridge {
                bridge::start(&mut session, plan.services)?;
            }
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

    /// A descriptor that becomes readable when `wait` would return.
    pub fn watch(&self, child: &mut crate::runtime::Child) -> Result<Watch> {
        // SAFETY: each call returns a new owned descriptor or an error. Each
        // unreaped child pins its PID until check or Drop.
        let adopt = |fd: i32| -> io::Result<OwnedFd> {
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        };
        let events = adopt(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        let mut handles = vec![child.pidfd()?];
        for &(pid, _) in &self.0 {
            handles.push(adopt(
                unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32,
            )?);
        }
        for handle in &handles {
            let mut event = libc::epoll_event {
                events: libc::EPOLLIN as u32,
                u64: 0,
            };
            // SAFETY: both descriptors are live and the kernel copies event.
            let added = unsafe {
                libc::epoll_ctl(
                    events.as_raw_fd(),
                    libc::EPOLL_CTL_ADD,
                    handle.as_raw_fd(),
                    &mut event,
                )
            };
            if added < 0 {
                return Err(io::Error::last_os_error()).context("monitoring the job");
            }
        }
        Ok(Watch {
            events,
            _handles: handles,
        })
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

fn guard_parent(parent: u32) -> Result<()> {
    // SAFETY: integer arguments only. Recheck the parent after arming to
    // cover a launcher exit immediately before the prctl.
    unsafe {
        ensure!(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == 0);
        ensure!(libc::getppid() as u32 == parent);
    }
    Ok(())
}

// Called only in a fresh fork. Keep descriptors in ascending order.
fn isolate(parent: u32, keep: impl IntoIterator<Item = i32>) -> Result<()> {
    guard_parent(parent)?;
    // SAFETY: private descriptor table, before any helper threads start.
    unsafe {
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
        // Both ends already decided how to cut their data into packets.
        socket.set_nodelay(true)?;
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
    relay_loop(listeners)
}

fn relay_loop(listeners: Vec<(TcpListener, SocketAddrV4)>) -> Result<()> {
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
    use std::io::{Read, Write};

    /// Both ends delay their acknowledgements on purpose. A relay that waits
    /// for them adds 40 ms to every message that arrives in two parts.
    #[test]
    fn the_relay_never_waits_for_acknowledgements() {
        const ROUNDS: u32 = 25;
        fn expect(socket: &mut TcpStream, message: &[u8]) {
            let mut got = Vec::new();
            while got.len() < message.len() {
                let off = 0i32;
                // SAFETY: the option is one integer that outlives the call.
                let set = unsafe {
                    libc::setsockopt(
                        socket.as_raw_fd(),
                        libc::IPPROTO_TCP,
                        libc::TCP_QUICKACK,
                        (&raw const off).cast(),
                        size_of::<i32>() as libc::socklen_t,
                    )
                };
                assert_eq!(set, 0);
                let mut part = [0; 64];
                let n = socket.read(&mut part).unwrap();
                assert!(n > 0, "the relay closed the connection");
                got.extend_from_slice(&part[..n]);
            }
            assert_eq!(got, message);
        }
        fn send(socket: &mut TcpStream, parts: [&[u8]; 2]) {
            socket.write_all(parts[0]).unwrap();
            // Lets the relay pass on the first part by itself.
            thread::sleep(Duration::from_millis(1));
            socket.write_all(parts[1]).unwrap();
        }
        let local = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (outside, inside) = (local(), local());
        let mut client = TcpStream::connect(outside.local_addr().unwrap()).unwrap();
        let (accepted, _) = outside.accept().unwrap();
        let std::net::SocketAddr::V4(target) = inside.local_addr().unwrap() else {
            unreachable!()
        };
        let relay = thread::spawn(move || forward(accepted, target));
        let (mut server, _) = inside.accept().unwrap();
        client.set_nodelay(true).unwrap();
        server.set_nodelay(true).unwrap();
        let start = std::time::Instant::now();
        let service = thread::spawn(move || {
            for _ in 0..ROUNDS {
                expect(&mut server, b"GET /page");
                send(&mut server, [b"head ", b"body"]);
            }
        });
        for _ in 0..ROUNDS {
            send(&mut client, [b"GET ", b"/page"]);
            expect(&mut client, b"head body");
        }
        let spent = start.elapsed();
        service.join().unwrap();
        drop(client);
        relay.join().unwrap().unwrap();
        // One direction alone would add 40 ms to each round.
        assert!(spent < Duration::from_millis(40) * ROUNDS, "{spent:?}");
    }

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
    fn bridge_aliases_share_an_address_and_never_consume_a_slot() {
        for kind in ["bridge", "slirp"] {
            let mut web = Mode::default();
            let mut db = Mode::default();
            web.set(kind).unwrap();
            db.set(kind).unwrap();
            web.service_names("Web", &["API".into(), "site.Test".into()])
                .unwrap();
            db.service_names("db", &[]).unwrap();
            let plan = layout([&web, &db]).unwrap();
            assert_eq!(plan.addresses.len(), 2);
            assert_eq!(plan.services.len(), 4);
            for name in ["web", "api", "site.test"] {
                assert_eq!(plan.services[name], plan.addresses[0]);
            }
            assert_eq!(plan.services["db"], plan.addresses[1]);
        }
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
    fn dynamic_ports_preserve_ownership_limits_and_validation() {
        let mut web = Mode::default();
        for spec in ["8080", ":8081", "0:8082", "127.0.0.1::8083/tcp"] {
            web.publish(spec).unwrap();
        }
        assert!(web.needs_assignment());
        assert!(web.published(None).is_err());
        assert!(web.publish("0:8080").is_err());
        let mut other = Mode::default();
        other.publish("8080").unwrap();
        assert!(validate([&web, &other]).is_err());
        for target in 1..=28 {
            web.publish(&target.to_string()).unwrap();
        }
        validate([&web]).unwrap();
        assert!(web.publish("29").is_err());
        let mut too_many = Mode::default();
        too_many.publish("29").unwrap();
        assert!(validate([&web, &too_many]).is_err());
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
            "0",
            "0:0",
            ":0",
            "127.0.0.1:80",
            "127.0.0.1::0",
            "80:65536",
            "65536:80",
            "8080/udp",
            "8080/tcp/tcp",
            "+8080",
            "",
            "0.0.0.0:80:80",
            "80:80/udp",
            "1:2:3",
        ] {
            assert!(Mode::default().publish(bad).is_err(), "{bad}");
        }
    }
}
