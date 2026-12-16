//! Project-local Linux bridge. Every device, address and rule lives in newly
//! created network namespaces, never in the host's.
use super::{
    dns,
    host::Host,
    isolate,
    netlink::{self, Batch, Route},
    outbound::Gateway,
    publish::Publisher,
    resolv::Upstream,
    stream::Relay,
    Session,
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    net::Ipv4Addr,
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::Duration,
};

/// The bridge's own address, where its DNS server listens.
pub(crate) const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 1);
pub(super) const PREFIX: u8 = 24;
const LOOPBACK: u32 = 1;

/// Members keep one MAC per address. Peers and relays can then keep their
/// neighbor entries when a service restarts.
fn mac(address: Ipv4Addr) -> [u8; 6] {
    [2, 0, 0, 0, 3, address.octets()[3]]
}

fn expect(mut socket: UnixStream, expected: u8) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut byte = [0];
    socket.read_exact(&mut byte)?;
    ensure!(byte == [expected], "invalid network setup response");
    Ok(())
}

fn create(outbound: bool) -> Result<()> {
    // Frames between members need no second pass through packet filters.
    // The setting exists only where the host uses bridge filtering.
    let _ = std::fs::write("/proc/sys/net/bridge/bridge-nf-call-iptables", "0");
    let mut batch = Batch::new();
    batch.bridge("bolt0", [2, 0, 0, 0, 2, 1]);
    batch.address(netlink::BRIDGE_INDEX, ADDRESS, PREFIX);
    let route = if outbound {
        Route::Local
    } else {
        Route::Subnet
    };
    batch.default_route(LOOPBACK, route);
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
    outbound: bool,
    relay: &Relay,
    enter: impl FnOnce() -> Result<()>,
) -> Result<Option<Upstream>> {
    let host = if outbound {
        raise_descriptor_limit();
        Some(Host::start()?)
    } else {
        None
    };
    enter()?;
    create(outbound)?;
    let Some(host) = host else {
        return Ok(None);
    };
    Gateway::start(ADDRESS, PREFIX, host.clone(), relay.clone())?;
    Ok(Some(Upstream::new(host)))
}

/// Run one network in a helper process. A dynamic one follows orders.
pub(super) fn serve(
    outbound: bool,
    enter: impl FnOnce() -> Result<()>,
    names: BTreeMap<String, Ipv4Addr>,
    ready: UnixStream,
    dynamic: bool,
) -> Result<()> {
    let relay = Relay::default();
    let upstream = prepare(outbound, &relay, enter)?;
    // Members of an internal network can only reply to their own bridge.
    let publisher = dynamic.then(|| Publisher::new(relay, outbound));
    dns::serve(ADDRESS, names, upstream, ready, publisher)
}

/// Try the kernel features of a network. Only for a disposable process that
/// owns a user namespace.
pub(crate) fn probe(outbound: bool) -> Result<()> {
    prepare(outbound, &Relay::default(), super::private_network).map(drop)
}

/// True for addresses of the bridge and its members.
pub(super) fn inside(address: Ipv4Addr) -> bool {
    let network = |ip: Ipv4Addr| u32::from(ip) >> (32 - PREFIX);
    network(address) == network(ADDRESS)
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
        serve(true, enter, names, helper, false)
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
    create(false)?;
    let (monitor, ready) = UnixStream::pair()?;
    session.spawn("project DNS", move |parent| {
        isolate(parent, [ready.as_raw_fd()])?;
        dns::serve(ADDRESS, names, None, ready, None)
    })?;
    expect(monitor, b'R').context("starting private DNS")
}

// A fresh socket pair per clone provides a one-shot rendezvous. Only the
// launcher can create veths on the project bridge. Only the container child
// configures the far end, before dropping all its capabilities.
pub struct Link {
    address: Ipv4Addr,
    outbound: bool,
    parent: UnixStream,
    child: UnixStream,
}

impl Link {
    pub(super) fn new(address: Ipv4Addr, outbound: bool) -> Result<Self> {
        let (parent, child) = UnixStream::pair()?;
        Ok(Self {
            address,
            outbound,
            parent,
            child,
        })
    }

    pub fn attach(mut self, pid: libc::pid_t) -> Result<()> {
        drop(self.child);
        // The kernel removes a finished container's namespace some time after
        // waitpid. Until then its interface has the same addresses and takes
        // over traffic of the next container whenever it sends something.
        let name = format!("veth{:08x}", u32::from(self.address));
        netlink::remove(&name)?;
        let mut batch = Batch::new();
        batch.cable(&name, pid, mac(self.address));
        netlink::configure(&batch)?;
        self.parent.write_all(b"R").context("releasing bridge peer")
    }

    pub fn configure(self) -> Result<()> {
        drop(self.parent);
        expect(self.child, b'R').context("waiting for bridge peer")?;
        let device = netlink::index("eth0")?;
        let mut batch = Batch::new();
        batch.enable(LOOPBACK);
        batch.address(device, self.address, PREFIX);
        batch.enable(device);
        let route = if self.outbound {
            Route::Via(ADDRESS)
        } else {
            Route::Subnet
        };
        batch.default_route(device, route);
        netlink::configure(&batch)
    }
}
