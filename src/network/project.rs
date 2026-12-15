//! Rootless project networks. The API daemon stays in its original namespaces.
//! A dedicated helper owns each user/network namespace pair and its DNS.
use super::{bridge, dns, guard_parent, isolate, private_loopback, Mode, Session};
use crate::runtime::identity::Delegation;
use anyhow::{ensure, Context, Result};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::{self, Read, Write},
    net::Ipv4Addr,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    rc::Rc,
    time::Duration,
};

// A native network supervisor needs a delegated parent namespace whenever
// any service runs as non-root, including offline members of a mixed stack.
// Map a short-lived child while we still have our original host identity,
// then join both of its namespaces atomically through its private pidfd.
pub(super) fn mapped_loopback() -> Result<()> {
    let delegation = Delegation::prepare(unsafe { libc::getuid() }, unsafe { libc::getgid() })?;
    let (mut control, mut child) = UnixStream::pair()?;
    control.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut owner = Session::default();
    owner.spawn("project namespace", move |parent| {
        isolate(parent, [child.as_raw_fd()])?;
        // SAFETY: a disposable, single-threaded child with no client data.
        if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
            return Err(io::Error::last_os_error()).context("creating mapped project network");
        }
        guard_parent(parent)?;
        child.write_all(b"R")?;
        // The session guard reaps this child on both success and error.
        ensure!(
            child.read(&mut [0])? == 0,
            "unexpected project control data"
        );
        Ok(())
    })?;
    let mut ready = [0];
    control
        .read_exact(&mut ready)
        .context("waiting for project namespace")?;
    ensure!(ready == *b"R", "invalid project namespace acknowledgement");
    let pid = owner.0[0].0;
    delegation.install(pid)?;
    // SAFETY: owner holds the unreaped child until setns completes.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("opening project pidfd");
    }
    // SAFETY: pidfd_open returned an owned descriptor for that child.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: only the one-shot native supervisor joins this namespace.
    if unsafe { libc::setns(fd.as_raw_fd(), libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error()).context("joining mapped project namespaces");
    }
    drop(owner);
    super::bring_up_loopback()
}

pub(crate) struct Project {
    // Drop the namespace owner only when the last reservation has gone.
    owner: OwnedFd,
    mapped: bool,
    // Reap DNS before dropping its channel. A normal network removal should
    // never look like a control socket failure to the helper.
    session: RefCell<Session>,
    control: RefCell<UnixStream>,
    reserved: RefCell<BTreeMap<Ipv4Addr, Vec<String>>>,
    failed: Cell<bool>,
}

impl Project {
    pub(crate) fn descriptor(&self) -> i32 {
        self.owner.as_raw_fd()
    }

    // A pidfd event or a control-channel error invalidates this project.
    // Reap only its own helper, even when another bridge uses the same IPs.
    pub(crate) fn lost(&self, signalled: bool) -> bool {
        if signalled {
            self.failed.set(true);
        }
        if self.failed.get() {
            self.session.take();
            return true;
        }
        false
    }

    pub(crate) fn start() -> Result<Rc<Self>> {
        // Network creation has no workload or requested user yet. Keep
        // root-only projects usable on hosts without subordinate ranges.
        let delegation =
            Delegation::prepare(unsafe { libc::getuid() }, unsafe { libc::getgid() }).ok();
        Self::start_with(delegation)
    }

    fn start_with(delegation: Option<Delegation>) -> Result<Rc<Self>> {
        let mapped = delegation.is_some();
        let (mut control, mut child) = UnixStream::pair()?;
        control.set_read_timeout(Some(Duration::from_secs(5)))?;
        control.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut session = Session::default();
        session.spawn("internal bridge", move |parent| {
            isolate(parent, [child.as_raw_fd()])?;
            if mapped {
                // SAFETY: only the isolated helper changes namespaces. Signal
                // readiness *after* unshare, before the daemon writes either map.
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
                    return Err(io::Error::last_os_error()).context("isolating mapped bridge");
                }
                child.write_all(b"M")?;
                let mut ready = [0];
                child.read_exact(&mut ready)?;
                ensure!(ready == *b"M", "invalid bridge mapping acknowledgement");
                super::bring_up_loopback()?;
            } else {
                private_loopback()?;
            }
            guard_parent(parent)?;
            bridge::create()?;
            dns::serve(bridge::DNS, BTreeMap::new(), None, child, true)
        })?;
        let mut ready = [0];
        if let Some(delegation) = delegation {
            control
                .read_exact(&mut ready)
                .context("starting mapped bridge")?;
            ensure!(ready == *b"M", "invalid bridge mapping request");
            if let Err(error) = delegation.install(session.0[0].0) {
                // Discard any partially mapped helper. No container is
                // attached yet. A root-only project will refuse mapped jobs.
                drop(session);
                eprintln!("bolt: bridge restricted to container root: {error:#}");
                return Self::start_with(None);
            }
            control.write_all(b"M")?;
        }
        control
            .read_exact(&mut ready)
            .context("starting internal bridge and DNS")?;
        ensure!(ready == *b"R", "invalid internal bridge handshake");
        session.check()?;
        // SAFETY: session owns this unreaped helper, so its PID cannot be
        // recycled before pidfd_open. No client selects a process or path.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, session.0[0].0, 0u32) } as i32;
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("opening bridge pidfd");
        }
        Ok(Rc::new(Self {
            owner: unsafe { OwnedFd::from_raw_fd(fd) },
            mapped,
            control: RefCell::new(control),
            session: RefCell::new(session),
            reserved: RefCell::new(BTreeMap::new()),
            failed: Cell::new(false),
        }))
    }

    fn update(&self, address: Ipv4Addr, names: &[String]) -> Result<()> {
        ensure!(!self.failed.get(), "bridge DNS is unavailable");
        let bytes = serde_json::to_vec(&(address, names))?;
        let len = u16::try_from(bytes.len())?;
        let mut stream = self.control.borrow_mut();
        // A failed acknowledgement makes the DNS state uncertain. Retire
        // the helper instead of reusing a potentially stale address.
        self.failed.set(true);
        let mut ack = [0];
        if let Err(e) = stream
            .write_all(&len.to_be_bytes())
            .and_then(|_| stream.write_all(&bytes))
            .and_then(|_| stream.read_exact(&mut ack))
        {
            self.session.take();
            return Err(e).context("updating private DNS");
        }
        ensure!(ack == *b"R", "invalid DNS acknowledgement");
        self.failed.set(false);
        Ok(())
    }
}

pub(super) struct Endpoint {
    name: String,
    aliases: Vec<String>,
    binding: Option<Binding>,
}

struct Binding {
    project: Rc<Project>,
    id: String,
    ip: Ipv4Addr,
    active: Cell<bool>,
}

impl Binding {
    fn deactivate(&self) {
        if self.active.replace(false) && !self.project.failed.get() {
            if let Err(e) = self.project.update(self.ip, &[]) {
                eprintln!("bolt: removing private DNS records: {e:#}");
            }
        }
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.deactivate();
        self.project.reserved.borrow_mut().remove(&self.ip);
    }
}

impl Mode {
    pub(crate) fn request_project(&mut self, name: &str, aliases: &[String]) -> Result<()> {
        self.set("bridge")?;
        self.project = Some(Box::new(Endpoint {
            name: name.to_owned(),
            aliases: aliases.to_vec(),
            binding: None,
        }));
        Ok(())
    }

    pub(crate) fn api_network(&self) -> Option<&str> {
        self.project.as_ref().map(|p| p.name.as_str())
    }

    pub(crate) fn assign_project(
        &mut self,
        name: &str,
        id: &str,
        project: &Rc<Project>,
        container: Option<&str>,
    ) -> Result<()> {
        let endpoint = self.project.as_mut().context("missing bridge request")?;
        ensure!(endpoint.binding.is_none(), "already connected");
        ensure!(!project.failed.get(), "bridge DNS is unavailable");
        if let Err(e) = project.session.borrow_mut().check() {
            project.failed.set(true);
            return Err(e);
        }
        let mut members = project.reserved.borrow_mut();
        let ip = (32..=254)
            .map(|octet| Ipv4Addr::new(10, 0, 2, octet))
            .find(|ip| !members.contains_key(ip))
            .context("bridge full (223 containers)")?;
        let mut names = Vec::new();
        for alias in container
            .into_iter()
            .chain(endpoint.aliases.iter().map(String::as_str))
        {
            let alias = alias.to_ascii_lowercase();
            ensure!(
                alias.len() <= 253
                    && alias != "localhost"
                    && !alias.ends_with(".localhost")
                    && alias.split('.').all(|p| (1..=63).contains(&p.len())
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))),
                "invalid or reserved bridge DNS name"
            );
            ensure!(
                !members.values().any(|set| set.contains(&alias)),
                "bridge DNS name already reserved"
            );
            if !names.contains(&alias) {
                names.push(alias);
            }
        }
        members.insert(ip, names.clone());
        endpoint.name = name.to_owned();
        endpoint.aliases = names;
        endpoint.binding = Some(Binding {
            project: Rc::clone(project),
            id: id.to_owned(),
            ip,
            active: Cell::new(false),
        });
        self.address = Some(ip);
        Ok(())
    }

    fn binding(&self) -> Option<&Binding> {
        self.project.as_ref()?.binding.as_ref()
    }

    pub(crate) fn api_id(&self) -> Option<&str> {
        self.binding().map(|b| b.id.as_str())
    }

    pub(crate) fn api_endpoint(&self) -> Option<(Ipv4Addr, &[String])> {
        let b = self.binding()?;
        Some((b.ip, &self.project.as_ref()?.aliases))
    }

    pub(crate) fn supports_mapped_user(&self) -> bool {
        self.project.is_none() || self.binding().is_some_and(|b| b.project.mapped)
    }

    pub(crate) fn bridge_owner(&self) -> Option<&OwnedFd> {
        self.binding().map(|b| &b.project.owner)
    }

    pub(crate) fn activate(&self) -> Result<()> {
        if let Some(b) = self.binding() {
            b.project
                .update(b.ip, &self.project.as_ref().unwrap().aliases)?;
            b.active.set(true);
        }
        Ok(())
    }

    pub(crate) fn deactivate(&self) {
        if let Some(b) = self.binding() {
            b.deactivate();
        }
    }
}
