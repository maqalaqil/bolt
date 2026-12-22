//! Host listeners are bound before unshare. The relay and DNS run entirely
//! inside the private project network. Only an outbound network also opens
//! sockets in the host's namespace.
mod address;
mod api;
mod bridge;
mod claim;
mod control;
mod datagram;
mod dial;
mod dns;
pub(crate) mod doorway;
mod forward;
mod host;
mod hosts;
mod live;
mod names;
mod netlink;
mod outbound;
mod packet;
pub(crate) mod ports;
mod project;
mod publish;
mod resolv;
mod share;
mod stream;
mod subnet;
use anyhow::{bail, ensure, Context, Result};
pub(crate) use api::{bind_api_ports, Bindings};
pub(crate) use bridge::probe;
pub use bridge::Link;
pub(crate) use dial::dial;
pub(crate) use live::Target;
pub(crate) use ports::Refused;
use ports::{Protocol, Request};
pub(crate) use project::{dns_name, Endpoint, Plan, Project, Request as NetworkRequest};
pub(crate) use resolv::Dns;
pub(crate) use share::{Lender, Share};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};
use subnet::NATIVE;
pub(crate) use subnet::{free as free_subnet, Addresses, Range};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    None,
    Loopback,
    ApiLoopback,
    Bridge,
    Outbound,
    Host,
    Shared,
}

#[derive(Default)]
pub struct Mode {
    requested: Option<Kind>,
    ports: Vec<Port>,
    names: Vec<String>,
    address: Option<Ipv4Addr>,
    /// Networks of the API daemon, in the order of their devices.
    networks: Vec<Endpoint>,
    /// The one that a container was created with.
    named: Option<String>,
    dns: Dns,
    shared: share::Shared,
}

struct Port {
    request: Request,
    /// Where the host listens, known once Session::start has opened it.
    host: Option<SocketAddr>,
}

impl Port {
    /// True if the host port is fixed before the start.
    fn fixed(&self) -> bool {
        let (first, last) = self.request.host;
        first != 0 && first == last
    }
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
        !matches!(
            self.kind(),
            Kind::None | Kind::Loopback | Kind::Host | Kind::Shared
        )
    }

    pub(crate) fn mode_name(&self) -> &'static str {
        match self.kind() {
            Kind::None => "none",
            Kind::Loopback | Kind::ApiLoopback => "loopback",
            Kind::Bridge => "bridge",
            Kind::Outbound => "slirp",
            Kind::Host => "host",
            Kind::Shared => "container",
        }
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
        let server = if self.named.is_some() {
            bridge::RESOLVER
        } else {
            NATIVE.gateway
        };
        let config = match self.kind() {
            Kind::Bridge => resolv::Config::default(),
            Kind::Outbound => resolv::Config::host(),
            Kind::Host | Kind::Shared => return self.shared_resolver(),
            _ => return None,
        };
        Some(config.adjust(&self.dns).render(server))
    }

    /// Native bridges have no fixed peer leases. An address inside the
    /// project could point at a different service after changing profiles.
    pub(crate) fn compose_servers(&self, entries: &[String]) -> Result<Vec<IpAddr>> {
        ensure!(
            self.kind() == Kind::Outbound,
            "dns requires an explicitly outbound bridge (internal: false or network_mode: slirp)"
        );
        let servers = Dns::parse_servers(entries, false)?;
        for server in &servers {
            ensure!(
                matches!(server, IpAddr::V4(ip) if !NATIVE.contains(*ip)),
                "dns requires IPv4 servers outside the native project subnet {}",
                NATIVE.range()
            );
        }
        Ok(servers)
    }

    pub(crate) fn set_dns(&mut self, dns: Dns) {
        self.dns = dns;
    }

    pub(crate) fn dns(&self) -> &Dns {
        &self.dns
    }

    pub fn link(&self) -> Result<Option<Link>> {
        if !self.bridged() {
            return Ok(None);
        }
        if self.named.is_some() {
            return Link::new(self.cables()?, true).map(Some);
        }
        let cable = bridge::Cable {
            subnet: NATIVE,
            address: self.address.context("private network is not initialized")?,
            mac: bridge::mac(self.address.context("private network is not initialized")?),
            outbound: self.kind() == Kind::Outbound,
            device: "eth0".to_owned(),
            mtu: None,
            isolated: false,
            priority: 0,
            owner: None,
        };
        Link::new(vec![cable], false).map(Some)
    }

    pub fn clone_flags(&self) -> Result<i32> {
        // Only a CLI loopback job can inherit the launcher's namespace,
        // after Session::start has already created and configured it.
        if self.kind() == Kind::ApiLoopback {
            return Ok(libc::CLONE_NEWNET);
        }
        if matches!(self.kind(), Kind::Host | Kind::Shared) {
            return Ok(0);
        }
        ensure!(
            !self.enabled() || self.address.is_some() || !self.networks.is_empty(),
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
        for request in ports::parse(spec)? {
            let port = Port {
                request,
                host: None,
            };
            let same = |p: &Port| {
                let (a, b) = (&p.request, &request);
                (a.address, a.protocol, a.host) == (b.address, b.protocol, b.host)
                    && (port.fixed() || a.target == b.target)
            };
            ensure!(
                !self.ports.iter().any(same),
                "duplicate published port {spec}"
            );
            self.ports.push(port);
        }
        ensure!(
            self.ports.len() <= ports::MAX,
            "at most {} published ports",
            ports::MAX
        );
        Ok(())
    }

    pub fn needs_assignment(&self) -> bool {
        !self.ports.iter().all(Port::fixed)
    }

    /// List the mappings, or only the host addresses of one container port.
    pub fn published(&self, target: Option<(u16, Protocol)>) -> Result<String> {
        let mut output = String::new();
        for port in &self.ports {
            let own = (port.request.target, port.request.protocol);
            if target.is_some_and(|wanted| wanted != own) {
                continue;
            }
            let host = port.host.context("a published port is not bound")?;
            if target.is_none() {
                write!(output, "{}/{} -> ", own.0, own.1)?;
            }
            writeln!(output, "{host}")?;
        }
        ensure!(
            target.is_none() || !output.is_empty(),
            "the port is not published"
        );
        Ok(output)
    }
}

#[derive(Default)]
struct Layout {
    kind: Option<Kind>,
    services: BTreeMap<String, Ipv4Addr>,
    servers: Vec<(Ipv4Addr, Vec<IpAddr>)>,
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
        if !mode.dns.servers.is_empty() {
            ensure!(
                kind == Kind::Outbound,
                "custom DNS requires outbound access"
            );
            plan.servers.push((addr, mode.dns.servers.clone()));
        }
        plan.addresses.push(addr);
        for port in &mode.ports {
            published += 1;
            let Request {
                address,
                host,
                target,
                protocol,
            } = port.request;
            ensure!(
                *targets.entry((addr, target, protocol)).or_insert(index) == index,
                "private port {target}/{protocol} is published by more than one service"
            );
            ensure!(
                !port.fixed() || hosts.insert((address, host, protocol)),
                "duplicate published port {}",
                host.0
            );
        }
    }
    ensure!(
        published <= ports::MAX,
        "at most {} published ports per project",
        ports::MAX
    );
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
    // SAFETY: integer arguments only. Unit tests have no privileges. The
    // threads of a port relay start after it has given up its own.
    let (uid, bits) = unsafe { (libc::getuid(), libc::prctl(libc::PR_GET_SECUREBITS)) };
    if uid != 0 || bits == crate::runtime::NO_ROOT {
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
pub struct Session(
    Vec<(libc::pid_t, &'static str)>,
    /// Ports on another system, closed after the helpers have ended.
    Vec<claim::Claim>,
);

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
        // Open all host ports at once, so a port that the kernel chooses
        // cannot be one that another project member asked for.
        let requests = modes.iter().flat_map(|m| m.ports.iter().map(|p| p.request));
        let mut bound = ports::bind(&requests.collect::<Vec<_>>())?.into_iter();
        let mut services = Vec::new();
        for (mode, &address) in modes.iter_mut().zip(&plan.addresses) {
            let mut sockets = Vec::new();
            for (port, opened) in mode.ports.iter_mut().zip(bound.by_ref()) {
                port.host = opened.first().map(|b| b.address);
                sockets.extend(opened);
            }
            for port in &mut sockets {
                session.1.extend(port.claim.take());
            }
            if !sockets.is_empty() {
                services.push((address, sockets));
            }
        }
        if kind == Kind::Outbound {
            // The helper has to exist before this process leaves the host's
            // network, and can only join the private one afterwards.
            let mut names = names::Names::new(plan.services);
            for (client, servers) in plan.servers {
                names.serve(client, servers);
            }
            let ready = bridge::prepare_outbound(&mut session, names)?;
            private_loopback()?;
            bridge::start_outbound(ready)?;
        } else {
            private_loopback()?;
            if kind == Kind::Bridge {
                bridge::start(&mut session, plan.services)?;
            }
        }
        if !services.is_empty() {
            session.spawn("port relay", move |parent| {
                let sockets = services.iter().flat_map(|(_, ports)| ports);
                let mut keep: Vec<_> = sockets.map(|p| p.socket.as_raw_fd()).collect();
                keep.sort_unstable();
                isolate(parent, keep)?;
                publish::serve(services, (kind == Kind::Outbound).then_some(NATIVE))
            })?;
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
    fn custom_servers_follow_service_addresses_across_offline_jobs_and_aliases() {
        let offline = Mode::default();
        let mut first = Mode::default();
        let mut second = Mode::default();
        let mut third = Mode::default();
        for service in [&mut first, &mut second, &mut third] {
            service.set("slirp").unwrap();
        }
        first.service_names("web", &["api".into()]).unwrap();
        first.dns.servers = first.compose_servers(&["192.0.2.53".into()]).unwrap();
        third.dns.servers = third
            .compose_servers(&["192.0.2.55".into(), "192.0.2.54".into()])
            .unwrap();
        let plan = layout([&first, &offline, &second, &third]).unwrap();
        assert_eq!(
            plan.servers,
            [
                (plan.addresses[0], first.dns.servers.clone()),
                (plan.addresses[2], third.dns.servers.clone())
            ]
        );
        let reordered = layout([&third, &second, &first]).unwrap();
        assert_eq!(reordered.servers[0], (plan.addresses[0], third.dns.servers));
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
        web.publish("1-1020").unwrap();
        validate([&web]).unwrap();
        let mut too_many = Mode::default();
        too_many.publish("1021").unwrap();
        assert!(validate([&web, &too_many]).is_err());
        assert!(web.publish("1021").is_err());
    }

    #[test]
    fn publish_is_local_by_default_and_requires_session() {
        let mut mode = Mode::default();
        assert_eq!(mode.clone_flags().unwrap(), libc::CLONE_NEWNET);
        mode.publish("127.0.0.1:9080:80/tcp").unwrap();
        assert!(mode.clone_flags().is_err());
        assert!(mode.set("none").is_err());
        assert!(mode.publish("9080:81").is_err());
        let address = |mode: &Mode| mode.ports.last().unwrap().request.address.unwrap();
        assert!(address(&mode).is_loopback());
        // One port number can serve both protocols and several addresses.
        mode.publish("9080:80/udp").unwrap();
        assert!(address(&mode).is_loopback());
        mode.publish("192.0.2.1:9080:80").unwrap();
        mode.publish("[::]:9080:80").unwrap();
        assert!(address(&mode).is_unspecified());
        validate([&mode]).unwrap();
        for bad in [
            "0",
            "0:0",
            ":0",
            "127.0.0.1:80",
            "127.0.0.1::0",
            "80:65536",
            "65536:80",
            "8080/sctp",
            "8080/tcp/tcp",
            "+8080",
            "",
            "::1:80:80",
            "localhost:80:80",
            "9000-9001:80-82",
            "9001-9000:80",
            "80-70",
            "1:2:3",
        ] {
            assert!(Mode::default().publish(bad).is_err(), "{bad}");
        }
    }
}
