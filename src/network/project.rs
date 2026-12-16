//! Rootless networks of the API daemon, which stays in its original
//! namespaces. A dedicated helper owns each network and its DNS server.
use super::{
    bridge::{self, Cable},
    control::{self, Order},
    guard_parent, isolate,
    ports::Bound,
    subnet::Subnet,
    Kind, Mode, Session,
};
use anyhow::{ensure, Context, Result};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    net::Ipv4Addr,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    rc::Rc,
    sync::OnceLock,
    time::Duration,
};

/// The user namespace of all networks of this daemon. Authority there covers
/// every network and its containers, so that a container can join several.
static HUB: OnceLock<OwnedFd> = OnceLock::new();

/// Become the administrator of the daemon's networks.
fn join_hub() -> Result<()> {
    if crate::runtime::identity::mapped() {
        return Ok(());
    }
    match HUB.get() {
        Some(hub) => bridge::join(hub, libc::CLONE_NEWUSER).context("joining the networks"),
        None => super::private_identity(),
    }
}

pub(crate) struct Project {
    subnet: Subnet,
    outbound: bool,
    // Drop the namespace owner only when the last reservation has gone.
    owner: OwnedFd,
    // Reap DNS before dropping its channel. A normal network removal should
    // never look like a control socket failure to the helper.
    session: RefCell<Session>,
    control: RefCell<UnixStream>,
    reserved: RefCell<BTreeMap<Ipv4Addr, Vec<String>>>,
    /// Names of the running members.
    names: RefCell<BTreeMap<Ipv4Addr, Vec<String>>>,
    /// Members that ask the DNS server of another network.
    guests: RefCell<Vec<Guest>>,
    failed: Cell<bool>,
}

#[derive(Clone)]
struct Guest {
    home: Rc<Project>,
    address: Ipv4Addr,
}

impl Guest {
    fn is(&self, home: &Rc<Project>, address: Ipv4Addr) -> bool {
        Rc::ptr_eq(&self.home, home) && self.address == address
    }
}

impl Project {
    pub(crate) fn descriptor(&self) -> i32 {
        self.owner.as_raw_fd()
    }

    pub(crate) fn subnet(&self) -> Subnet {
        self.subnet
    }

    // A pidfd event or a control-channel error invalidates this project.
    // Reap only its own helper, never that of another network.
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

    pub(crate) fn start(subnet: Subnet, outbound: bool) -> Result<Rc<Self>> {
        let (mut control, child) = UnixStream::pair()?;
        control.set_read_timeout(Some(Duration::from_secs(5)))?;
        control.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut session = Session::default();
        session.spawn("bridge helper", move |parent| {
            let mut keep = vec![child.as_raw_fd()];
            keep.extend(HUB.get().map(AsRawFd::as_raw_fd));
            keep.sort_unstable();
            isolate(parent, keep)?;
            join_hub()?;
            // Changing identity clears the parent-death signal.
            guard_parent(parent)?;
            bridge::serve(
                subnet,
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
        let pid = session.0[0].0;
        // SAFETY: session owns this unreaped helper, so its PID cannot be
        // recycled before pidfd_open. No client selects a process or path.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("opening bridge pidfd");
        }
        let owner = unsafe { OwnedFd::from_raw_fd(fd) };
        if !crate::runtime::identity::mapped() && HUB.get().is_none() {
            let namespace = File::open(format!("/proc/{pid}/ns/user"));
            let namespace = namespace.context("keeping the networks' namespace")?;
            let _ = HUB.set(namespace.into());
        }
        Ok(Rc::new(Self {
            subnet,
            outbound,
            owner,
            control: RefCell::new(control),
            session: RefCell::new(session),
            reserved: RefCell::default(),
            names: RefCell::default(),
            guests: RefCell::default(),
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

    pub(super) fn tell(&self, order: &Order) -> Result<()> {
        self.order(|stream| control::give(stream, order, &[]))
    }

    /// Show a change to members that use the DNS server of another network.
    fn inform(&self, member: Ipv4Addr, names: &[String]) {
        for guest in self.guests.borrow().iter() {
            let order = Order::Name(member, names.to_vec(), Some(guest.address));
            if let Err(e) = guest.home.tell(&order) {
                eprintln!("bolt: updating a container's DNS names: {e:#}");
            }
        }
    }

    /// Let a member's DNS server at home answer for this network.
    fn welcome(&self, guest: Guest) -> Result<()> {
        for (member, names) in self.names.borrow().iter() {
            let order = Order::Name(*member, names.clone(), Some(guest.address));
            guest.home.tell(&order)?;
        }
        self.guests.borrow_mut().push(guest);
        Ok(())
    }
}

/// One network of a container, as its client asked for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) network: String,
    pub(crate) aliases: Vec<String>,
}

/// One network of a container.
pub(crate) struct Endpoint {
    request: Request,
    /// The container's name and its aliases, without duplicates.
    names: Vec<String>,
    /// Names the device in the container.
    number: u8,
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
        let project = &self.project;
        if !self.active.replace(false) {
            return;
        }
        if project.names.borrow_mut().remove(&self.ip).is_some() {
            project.inform(self.ip, &[]);
        }
        if project.failed.get() {
            return;
        }
        if let Err(e) = project.tell(&Order::Release(self.ip)) {
            eprintln!("bolt: removing a container from its network: {e:#}");
        }
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.deactivate();
        self.project.reserved.borrow_mut().remove(&self.ip);
    }
}

pub(crate) fn dns_name(name: &str) -> Result<String> {
    let name = name.to_ascii_lowercase();
    let label = |part: &str| {
        let valid = |b: u8| b.is_ascii_alphanumeric() || b"-_".contains(&b);
        (1..=63).contains(&part.len()) && part.bytes().all(valid)
    };
    ensure!(
        name.len() <= 253
            && name != "localhost"
            && !name.ends_with(".localhost")
            && name.split('.').all(label),
        "invalid or reserved bridge DNS name"
    );
    Ok(name)
}

impl Endpoint {
    pub(crate) fn new(request: Request, number: u8) -> Self {
        Self {
            request,
            names: Vec::new(),
            number,
            binding: None,
        }
    }

    pub(crate) fn network(&self) -> &str {
        &self.request.network
    }

    fn resolve_names(&self, container: Option<&str>) -> Result<Vec<String>> {
        let aliases = self.request.aliases.iter().map(String::as_str);
        let mut names = Vec::new();
        for name in container.into_iter().chain(aliases) {
            let name = dns_name(name)?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// Resolve a new container name in place of the old one. Aliases stay.
    pub(crate) fn rename(&mut self, container: &str) -> Result<()> {
        self.names = self.resolve_names(Some(container))?;
        let Some(binding) = &self.binding else {
            return Ok(());
        };
        let names = self.names.clone();
        binding
            .project
            .reserved
            .borrow_mut()
            .insert(binding.ip, names);
        if binding.active.get() {
            self.activate()?;
        }
        Ok(())
    }

    /// Reserve an address. `container` is its name, unless this network does
    /// not resolve container names.
    pub(crate) fn assign(
        &mut self,
        network: &str,
        id: &str,
        project: &Rc<Project>,
        container: Option<&str>,
    ) -> Result<()> {
        ensure!(self.binding.is_none(), "already connected");
        ensure!(!project.failed.get(), "bridge DNS is unavailable");
        if let Err(e) = project.session.borrow_mut().check() {
            project.failed.set(true);
            return Err(e);
        }
        let names = self.resolve_names(container)?;
        let mut members = project.reserved.borrow_mut();
        // The kernel's limit for one bridge.
        ensure!(members.len() < 1023, "network full (1023 containers)");
        let ip = project
            .subnet
            .members()
            .find(|ip| !members.contains_key(ip));
        let ip = ip.context("no free address in this network")?;
        members.insert(ip, names.clone());
        self.request.network = network.to_owned();
        self.names = names;
        self.binding = Some(Binding {
            project: Rc::clone(project),
            id: id.to_owned(),
            ip,
            active: Cell::new(false),
        });
        Ok(())
    }

    pub(super) fn number(&self) -> u8 {
        self.number
    }

    pub(super) fn set_number(&mut self, number: u8) {
        self.number = number;
    }

    pub(super) fn owner(&self) -> Option<&OwnedFd> {
        self.binding.as_ref().map(|b| &b.project.owner)
    }

    pub(super) fn membership(&self) -> Option<(&Rc<Project>, Ipv4Addr)> {
        self.binding.as_ref().map(|b| (&b.project, b.ip))
    }

    pub(crate) fn id(&self) -> Option<&str> {
        self.binding.as_ref().map(|b| b.id.as_str())
    }

    pub(crate) fn address(&self) -> Option<(Ipv4Addr, Subnet)> {
        self.binding.as_ref().map(|b| (b.ip, b.project.subnet))
    }

    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    pub(crate) fn outbound(&self) -> bool {
        self.binding.as_ref().is_some_and(|b| b.project.outbound)
    }

    fn cable(&self, owned: bool) -> Result<Cable> {
        let binding = self.binding.as_ref();
        let binding = binding.context("private network is not initialized")?;
        let owner = owned.then(|| binding.project.owner.try_clone());
        Ok(Cable {
            subnet: binding.project.subnet,
            address: binding.ip,
            outbound: binding.project.outbound,
            number: self.number,
            owner: owner.transpose()?,
        })
    }

    pub(super) fn activate(&self) -> Result<()> {
        let Some(b) = self.binding.as_ref().filter(|_| !self.names.is_empty()) else {
            return Ok(());
        };
        b.active.set(true);
        b.project
            .tell(&Order::Name(b.ip, self.names.clone(), None))?;
        b.project.inform(b.ip, &self.names);
        b.project
            .names
            .borrow_mut()
            .insert(b.ip, self.names.clone());
        Ok(())
    }
}

impl Mode {
    pub(crate) fn request_networks(&mut self, requests: &[Request]) -> Result<()> {
        self.set("bridge")?;
        for (number, request) in (0u8..).zip(requests) {
            self.networks.push(Endpoint::new(request.clone(), number));
        }
        self.named = requests.first().map(|r| r.network.clone());
        Ok(())
    }

    /// The network that the container was created with, if any.
    pub(crate) fn api_network(&self) -> Option<&str> {
        self.named.as_deref()
    }

    pub(crate) fn networks(&self) -> &[Endpoint] {
        &self.networks
    }

    pub(crate) fn networks_mut(&mut self) -> &mut Vec<Endpoint> {
        &mut self.networks
    }

    /// Use the networks after their assignment, which resolved their names.
    pub(crate) fn settle_networks(&mut self) {
        if let Some(first) = self.networks.first() {
            self.named = Some(first.network().to_owned());
        }
        self.refresh_kind();
    }

    pub(super) fn refresh_kind(&mut self) {
        self.requested = Some(if self.networks.is_empty() {
            // The last network has gone. Only loopback remains.
            Kind::ApiLoopback
        } else if self.networks.iter().any(Endpoint::outbound) {
            Kind::Outbound
        } else {
            Kind::Bridge
        });
    }

    fn home(&self) -> Option<&Endpoint> {
        bridge::home(&self.networks, Endpoint::outbound)
    }

    pub(super) fn cables(&self) -> Result<Vec<Cable>> {
        // The launcher starts in the first network.
        let cable = |(index, endpoint): (usize, &Endpoint)| endpoint.cable(index > 0);
        self.networks.iter().enumerate().map(cable).collect()
    }

    /// Owner of the network in which the container is created.
    pub(crate) fn bridge_owner(&self) -> Option<&OwnedFd> {
        let first = self.networks.first()?.binding.as_ref()?;
        Some(&first.project.owner)
    }

    pub(crate) fn activate(&self) -> Result<()> {
        for endpoint in &self.networks {
            endpoint.activate()?;
        }
        self.look_around()
    }

    /// Where other members of the main network reach this container.
    pub(crate) fn main_address(&self) -> Option<Ipv4Addr> {
        Some(self.home()?.address()?.0)
    }

    /// Resolve the names of every network through the server at home.
    pub(super) fn look_around(&self) -> Result<()> {
        let Some(home) = self.home().filter(|_| self.networks.len() > 1) else {
            return Ok(());
        };
        let Some(own) = &home.binding else {
            return Ok(());
        };
        let others = self.networks.iter().filter_map(|e| e.binding.as_ref());
        for other in others.filter(|b| !Rc::ptr_eq(&b.project, &own.project)) {
            own.active.set(true);
            other.active.set(true);
            other.project.welcome(Guest {
                home: Rc::clone(&own.project),
                address: own.ip,
            })?;
        }
        Ok(())
    }

    /// The opposite of `look_around`.
    pub(super) fn look_away(&self) {
        let Some(own) = self.home().and_then(|home| home.binding.as_ref()) else {
            return;
        };
        for other in self.networks.iter().filter_map(|e| e.binding.as_ref()) {
            let mut guests = other.project.guests.borrow_mut();
            guests.retain(|guest| !guest.is(&own.project, own.ip));
        }
    }

    /// Serve host ports for this member. False without a project network.
    pub(super) fn serve_ports(&self, ports: &[Bound]) -> Result<bool> {
        let Some(b) = self.home().and_then(|home| home.binding.as_ref()) else {
            return Ok(false);
        };
        b.active.set(true);
        b.project.order(|s| control::open(s, b.ip, ports))?;
        Ok(true)
    }

    pub(crate) fn deactivate(&self) {
        if self.networks.len() > 1 {
            self.look_away();
        }
        for binding in self.networks.iter().filter_map(|e| e.binding.as_ref()) {
            binding.deactivate();
        }
    }
}
