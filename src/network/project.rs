//! Rootless project networks. The API daemon stays in its original namespaces.
//! A dedicated helper owns each user/network namespace pair and its DNS.
use super::{
    bridge,
    control::{self, Order},
    guard_parent, isolate,
    ports::Bound,
    Kind, Mode, Session,
};
use anyhow::{ensure, Context, Result};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::{self, Read},
    net::Ipv4Addr,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    rc::Rc,
    time::Duration,
};

pub(crate) struct Project {
    outbound: bool,
    // Drop the namespace owner only when the last reservation has gone.
    owner: OwnedFd,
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

    pub(crate) fn start(outbound: bool) -> Result<Rc<Self>> {
        let (mut control, child) = UnixStream::pair()?;
        control.set_read_timeout(Some(Duration::from_secs(5)))?;
        control.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut session = Session::default();
        session.spawn("bridge helper", move |parent| {
            isolate(parent, [child.as_raw_fd()])?;
            super::private_identity()?;
            // Changing identity clears the parent-death signal.
            guard_parent(parent)?;
            bridge::serve(
                outbound,
                super::private_network,
                BTreeMap::new(),
                child,
                true,
            )
        })?;
        let mut ready = [0];
        control
            .read_exact(&mut ready)
            .context("starting a private bridge and DNS")?;
        ensure!(ready == *b"R", "invalid bridge handshake");
        session.check()?;
        // SAFETY: session owns this unreaped helper, so its PID cannot be
        // recycled before pidfd_open. No client selects a process or path.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, session.0[0].0, 0u32) } as i32;
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("opening bridge pidfd");
        }
        Ok(Rc::new(Self {
            outbound,
            owner: unsafe { OwnedFd::from_raw_fd(fd) },
            control: RefCell::new(control),
            session: RefCell::new(session),
            reserved: RefCell::new(BTreeMap::new()),
            failed: Cell::new(false),
        }))
    }

    /// Give the helper one order and wait until it has followed it.
    fn order(&self, give: impl FnOnce(&mut UnixStream) -> Result<()>) -> Result<()> {
        ensure!(!self.failed.get(), "the network helper is unavailable");
        let mut stream = self.control.borrow_mut();
        // A failed acknowledgement makes the helper's state uncertain.
        // Retire it instead of reusing a potentially stale address.
        self.failed.set(true);
        if let Err(e) = give(&mut stream) {
            self.session.take();
            return Err(e).context("updating a private network");
        }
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
            let order = Order::Release(self.ip);
            if let Err(e) = self.project.order(|s| control::give(s, &order, &[])) {
                eprintln!("bolt: removing a container from its network: {e:#}");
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
        if project.outbound {
            self.requested = Some(Kind::Outbound);
        }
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

    pub(crate) fn bridge_owner(&self) -> Option<&OwnedFd> {
        self.binding().map(|b| &b.project.owner)
    }

    pub(crate) fn activate(&self) -> Result<()> {
        if let Some(b) = self.binding() {
            let names = &self.project.as_ref().unwrap().aliases;
            if !names.is_empty() {
                let order = Order::Name(b.ip, names.clone());
                b.project.order(|s| control::give(s, &order, &[]))?;
                b.active.set(true);
            }
        }
        Ok(())
    }

    /// Serve host ports for this member. False without a project network.
    pub(super) fn serve_ports(&self, ports: &[Bound]) -> Result<bool> {
        let Some(b) = self.binding() else {
            return Ok(false);
        };
        b.active.set(true);
        b.project.order(|s| control::open(s, b.ip, ports))?;
        Ok(true)
    }

    pub(crate) fn deactivate(&self) {
        if let Some(b) = self.binding() {
            b.deactivate();
        }
    }
}
