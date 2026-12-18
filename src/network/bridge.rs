//! Project-local Linux bridge. Every device, address and rule lives in newly
//! created network namespaces, never in the host's.
use super::{
    dns,
    host::Host,
    isolate,
    names::Names,
    netlink::{self, Batch, Peer, Route},
    outbound::Gateway,
    publish::Publisher,
    resolv::Upstream,
    stream::Relay,
    subnet::{Subnet, NATIVE},
    wide::Wide,
    Session,
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};

/// The DNS server of every API network. Containers on several networks keep
/// one resolver file, whichever of them they join or leave.
pub(super) const RESOLVER: Ipv4Addr = Ipv4Addr::new(192, 0, 0, 53);
const LOOPBACK: u32 = 1;

/// Members keep one MAC per address. Peers and relays can then keep their
/// neighbor entries when a service restarts.
pub(crate) fn mac(address: Ipv4Addr) -> [u8; 6] {
    let [a, b, c, d] = address.octets();
    [2, 0x42, a, b, c, d]
}

fn expect(mut socket: UnixStream, expected: u8) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut byte = [0];
    socket.read_exact(&mut byte)?;
    ensure!(byte == [expected], "invalid network setup response");
    Ok(())
}

/// What the helper of one network has to know about it.
#[derive(Clone, Debug)]
pub(super) struct Settings {
    pub(super) subnet: Subnet,
    pub(super) wide: Option<Wide>,
    pub(super) outbound: bool,
    /// Containers can join and leave. They share one DNS address.
    pub(super) dynamic: bool,
    pub(super) device: String,
    pub(super) mtu: Option<u32>,
}

impl Settings {
    fn native(outbound: bool) -> Self {
        Self {
            subnet: NATIVE,
            wide: None,
            outbound,
            dynamic: false,
            device: DEVICE.to_owned(),
            mtu: None,
        }
    }
}

pub(crate) const DEVICE: &str = "bolt0";

fn create(settings: &Settings) -> Result<()> {
    let subnet = settings.subnet;
    // Frames between members need no second pass through packet filters.
    // The setting exists only where the host uses bridge filtering.
    let _ = std::fs::write("/proc/sys/net/bridge/bridge-nf-call-iptables", "0");
    let mut batch = Batch::new();
    batch.bridge(&settings.device, mac(subnet.gateway), settings.mtu);
    batch.address(netlink::BRIDGE_INDEX, subnet.gateway, subnet.prefix);
    if settings.dynamic {
        batch.address(netlink::BRIDGE_INDEX, RESOLVER, 32);
    }
    let route = if settings.outbound {
        Route::Local
    } else {
        Route::Subnet
    };
    batch.default_route(LOOPBACK, libc::AF_INET, route);
    if let Some(wide) = settings.wide {
        batch.address6(netlink::BRIDGE_INDEX, wide.gateway, wide.prefix);
        batch.default_route(LOOPBACK, libc::AF_INET6, route);
    }
    netlink::configure(&batch)
}

/// Use every descriptor that the host allows. Connections need two each.
pub(super) fn raise_descriptor_limit() {
    // SAFETY: both calls use this live structure. A failure keeps the limit.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur = limit.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Create the network. `enter` moves the calling thread into a private one,
/// which its process already owns.
fn prepare(
    settings: &Settings,
    relay: &Relay,
    enter: impl FnOnce() -> Result<()>,
) -> Result<Upstream> {
    let host = if settings.outbound {
        raise_descriptor_limit();
        Some(Host::start()?)
    } else {
        None
    };
    enter()?;
    create(settings)?;
    if let Some(host) = &host {
        let door = settings.dynamic;
        let subnet = (settings.subnet.gateway.into(), settings.subnet.prefix);
        Gateway::start(subnet, door, host.clone(), relay.clone())?;
        if let Some(wide) = settings.wide {
            let subnet = (wide.gateway.into(), wide.prefix);
            Gateway::start(subnet, false, host.clone(), relay.clone())?;
        }
    }
    Ok(Upstream::new(host, settings.subnet))
}

/// Run one network in a helper process. A dynamic one follows orders.
pub(super) fn serve(
    settings: &Settings,
    enter: impl FnOnce() -> Result<()>,
    names: BTreeMap<String, Ipv4Addr>,
    ready: UnixStream,
) -> Result<()> {
    let relay = Relay::default();
    let upstream = prepare(settings, &relay, enter)?;
    let (subnet, dynamic) = (settings.subnet, settings.dynamic);
    // Members of an internal network can only reply to their own bridge.
    let publisher = dynamic.then(|| Publisher::new(relay, settings.outbound.then_some(subnet)));
    let address = if dynamic { RESOLVER } else { subnet.gateway };
    let door = (dynamic && settings.outbound).then_some(subnet.gateway);
    let names = Names::new(names).with_host(door);
    dns::serve(address, names, Some(upstream), ready, publisher)
}

/// Try the kernel features of a network. Only for a disposable process that
/// owns a user namespace.
pub(crate) fn probe(outbound: bool) -> Result<()> {
    let relay = Relay::default();
    let settings = Settings {
        dynamic: true,
        ..Settings::native(outbound)
    };
    prepare(&settings, &relay, super::private_network).map(drop)
}

/// Start a helper that waits in the host's network until the launcher has
/// created the project's namespaces.
pub(super) fn prepare_outbound(
    session: &mut Session,
    names: BTreeMap<String, Ipv4Addr>,
) -> Result<UnixStream> {
    let (monitor, mut helper) = UnixStream::pair()?;
    session.spawn("outbound network", move |parent| {
        isolate(parent, [helper.as_raw_fd()])?;
        let mut request = [0];
        helper.read_exact(&mut request)?;
        ensure!(request == [b'S']);
        let join = |kind: &str, flag: i32| -> Result<()> {
            let namespace = File::open(format!("/proc/{parent}/ns/{kind}"))?;
            // SAFETY: a namespace of the launcher that started this helper.
            if unsafe { libc::setns(namespace.as_raw_fd(), flag) } < 0 {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("joining the private {kind} namespace"));
            }
            Ok(())
        };
        if !crate::runtime::identity::mapped() {
            join("user", libc::CLONE_NEWUSER)?;
            super::guard_parent(parent)?;
        }
        let enter = || join("net", libc::CLONE_NEWNET);
        serve(&Settings::native(true), enter, names, helper)
    })?;
    Ok(monitor)
}

pub(super) fn start_outbound(mut helper: UnixStream) -> Result<()> {
    helper
        .write_all(b"S")
        .context("starting the outbound network")?;
    expect(helper, b'R').context("starting the outbound network")
}

pub(super) fn start(session: &mut Session, names: BTreeMap<String, Ipv4Addr>) -> Result<()> {
    create(&Settings::native(false))?;
    let (monitor, ready) = UnixStream::pair()?;
    session.spawn("project DNS", move |parent| {
        isolate(parent, [ready.as_raw_fd()])?;
        dns::serve(NATIVE.gateway, Names::new(names), None, ready, None)
    })?;
    expect(monitor, b'R').context("starting private DNS")
}

/// One network device of a container.
pub(super) struct Cable {
    pub(super) subnet: Subnet,
    pub(super) address: Ipv4Addr,
    /// The IPv6 address and its range, if the network has one.
    pub(super) wide: Option<(Ipv6Addr, Wide)>,
    pub(super) mac: [u8; 6],
    pub(super) outbound: bool,
    /// The container calls it eth0, eth1 and so on.
    pub(super) device: String,
    pub(super) mtu: Option<u32>,
    /// Members of this network cannot reach each other.
    pub(super) isolated: bool,
    /// Preference for outside traffic.
    pub(super) priority: i64,
    /// Owner of the bridge, if it is not in the launcher's namespace.
    pub(super) owner: Option<OwnedFd>,
}

impl Cable {
    pub(super) fn rank(&self) -> (bool, i64) {
        (self.outbound, self.priority)
    }

    /// Called in the namespace of the bridge.
    pub(super) fn plug(&self, pid: libc::pid_t) -> Result<()> {
        let name = format!("veth{:08x}", u32::from(self.address));
        let peer = Peer {
            pid,
            device: &self.device,
            mac: self.mac,
        };
        netlink::plug(&name, &peer, self.mtu, self.isolated)
    }

    /// Called in the namespace of the container.
    pub(super) fn enable(&self, batch: &mut Batch) -> Result<()> {
        let device = netlink::index(&self.device)?;
        batch.address(device, self.address, self.subnet.prefix);
        batch.enable(device);
        if let Some((address, range)) = self.wide {
            batch.address6(device, address, range.prefix);
        }
        Ok(())
    }

    pub(super) fn unplug(&self) -> Result<()> {
        let mut batch = Batch::new();
        batch.remove(netlink::index(&self.device)?);
        netlink::configure(&batch)
    }
}

/// The network that carries a container's outside traffic and DNS queries.
/// `rank` says if a network is outbound, and its priority.
pub(super) fn home<T>(networks: &[T], rank: impl Fn(&T) -> (bool, i64)) -> Option<&T> {
    // The last of equal elements wins, so start at the end.
    networks.iter().rev().max_by_key(|n| rank(n))
}

/// Route everything that no device reaches directly.
pub(super) fn route(batch: &mut Batch, cables: &[Cable], resolver: bool) -> Result<()> {
    let Some(home) = home(cables, Cable::rank) else {
        return Ok(());
    };
    let device = netlink::index(&home.device)?;
    if home.outbound {
        let via = Route::Via(home.subnet.gateway.into());
        batch.default_route(device, libc::AF_INET, via);
        if let Some((_, range)) = home.wide {
            let via = Route::Via(range.gateway.into());
            batch.default_route(device, libc::AF_INET6, via);
        }
    } else if resolver {
        batch.host_route(device, RESOLVER, home.subnet.gateway);
    }
    Ok(())
}

// A fresh socket pair per clone provides a one-shot rendezvous. Only the
// launcher can create veths on the project bridge. Only the container child
// configures the far end, before dropping all its capabilities.
pub struct Link {
    cables: Vec<Cable>,
    /// The networks share one DNS address outside of their subnets.
    resolver: bool,
    parent: UnixStream,
    child: UnixStream,
    /// Where the container hands over its filter for the TCP fast path.
    bypass: Option<UnixStream>,
}

impl Link {
    pub(super) fn new(cables: Vec<Cable>, resolver: bool) -> Result<Self> {
        let (parent, child) = UnixStream::pair()?;
        let own = cables.iter().map(|cable| cable.subnet).collect();
        let outbound = cables.iter().any(|cable| cable.outbound);
        let bypass = if outbound {
            super::bypass::offer(own)?
        } else {
            None
        };
        Ok(Self {
            cables,
            resolver,
            parent,
            child,
            bypass,
        })
    }

    /// Runs where the first network lives, with authority over all of them.
    pub fn attach(mut self, pid: libc::pid_t) -> Result<()> {
        drop(self.child);
        for cable in &self.cables {
            if let Some(owner) = &cable.owner {
                join(owner, libc::CLONE_NEWNET).context("joining another network")?;
            }
            cable.plug(pid)?;
        }
        self.parent.write_all(b"R").context("releasing bridge peer")
    }

    /// Returns the channel for the TCP fast path, if the server offers one.
    pub fn configure(self) -> Result<Option<UnixStream>> {
        drop(self.parent);
        expect(self.child, b'R').context("waiting for bridge peer")?;
        let mut batch = Batch::new();
        batch.enable(LOOPBACK);
        for cable in &self.cables {
            cable.enable(&mut batch)?;
        }
        route(&mut batch, &self.cables, self.resolver)?;
        netlink::configure(&batch)?;
        Ok(self.bypass)
    }
}

/// Enter namespaces of a process that the caller pins with a pidfd.
pub(super) fn join(process: &OwnedFd, namespaces: i32) -> io::Result<()> {
    // SAFETY: a live descriptor and documented flags.
    if unsafe { libc::setns(process.as_raw_fd(), namespaces) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
