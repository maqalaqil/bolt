//! Project-local Linux bridge. An unprivileged host helper is needed only
//! for slirp. All iproute2 commands run in newly created network namespaces.
use super::{dns, isolate, Session};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::Ipv4Addr,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Command, Stdio},
    time::Duration,
};

pub(super) const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 1);
const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const UPSTREAM: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);

// Send a short, fixed batch with kernel PIDs and generated addresses only.
// No shell or user-supplied text. The caller's ip runs before pivot_root.
fn ip(batch: &str) -> Result<()> {
    let mut child = Command::new("ip")
        .args(["-batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("bridge networking needs ip from iproute2 in PATH")?;
    let written = child.stdin.take().unwrap().write_all(batch.as_bytes());
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "iproute2 network setup failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    written.context("writing iproute2 configuration")
}

fn expect(mut socket: UnixStream, expected: u8) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut byte = [0];
    socket.read_exact(&mut byte)?;
    ensure!(byte == [expected], "invalid network setup response");
    Ok(())
}

// The child must stay in the original host network while the supervisor
// unshares. It waits for the completed UID/GID mappings before opening the
// project's namespaces. Never use --configure: the TAP is a bridge port.
pub(super) fn prepare_slirp(session: &mut Session) -> Result<UnixStream> {
    let (monitor, mut helper) = UnixStream::pair()?;
    session.spawn("slirp4netns", move |parent| {
        let fd = helper.as_raw_fd();
        isolate(parent, [fd])?;
        let mut request = [0];
        helper.read_exact(&mut request)?;
        ensure!(request == [b'S']);
        // SAFETY: this single ready socket is passed to the trusted helper.
        ensure!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == 0);
        // In a shared mapped namespace slirp4netns already has authority over
        // the project network. It must not join its own user namespace again.
        let target = if crate::runtime::identity::mapped() {
            vec![
                "--netns-type=path".to_owned(),
                format!("/proc/{parent}/ns/net"),
            ]
        } else {
            vec![parent.to_string()]
        };
        let err = Command::new("slirp4netns")
            .args([
                "--disable-host-loopback",
                "--enable-sandbox",
                "--enable-seccomp",
            ])
            .arg(format!("--ready-fd={fd}"))
            .args(target)
            .arg("tap0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // Keep TAP diagnostics out of the job’s standard error.
            .stderr(Stdio::null())
            .exec();
        Err(err).context("executing slirp4netns")
    })?;
    Ok(monitor)
}

pub(super) fn create() -> Result<()> {
    // A stable MAC keeps the DNS server's ARP entry valid across restarts.
    ip(&format!("link add bolt0 address 02:00:00:00:02:01 type bridge\naddr add {DNS}/24 dev bolt0\nlink set bolt0 up\n"))
}

pub(super) fn start(
    session: &mut Session,
    names: BTreeMap<String, Ipv4Addr>,
    outbound: Option<UnixStream>,
) -> Result<()> {
    // The user and network mappings are complete. Start TAP setup in
    // parallel with the independent bridge and DNS work. The helper never
    // configures an address or route on tap0. Both handshakes must succeed
    // before the launcher can start any workload.
    if let Some(mut ready) = outbound.as_ref() {
        ready.write_all(b"S").context("starting slirp4netns")?;
    }
    create()?;
    let upstream = outbound.as_ref().map(|_| UPSTREAM);
    let (monitor, ready) = UnixStream::pair()?;
    session.spawn("project DNS", move |parent| {
        isolate(parent, [ready.as_raw_fd()])?;
        dns::serve(DNS, names, upstream, ready, false)
    })?;
    if let Some(ready) = outbound {
        expect(ready, b'1').context(
            "slirp4netns startup failed (check PATH, sandbox support and /dev/net/tun access)",
        )?;
        ip("link set tap0 master bolt0 up\n")?;
    }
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
        // Kernel teardown of the previous namespace can lag behind waitpid.
        // Give each attempt a distinct host-side name.
        let name = format!("veth{pid}");
        ip(&format!("link add {name} type veth peer name eth0 netns {pid}\nlink set {name} master bolt0 up\n"))?;
        self.parent.write_all(b"R").context("releasing bridge peer")
    }

    pub fn configure(self) -> Result<()> {
        drop(self.parent);
        expect(self.child, b'R').context("waiting for bridge peer")?;
        // Existing clients and the relay can retain ARP entries across a
        // service restart. Keep each project address on the same local MAC.
        let suffix = self.address.octets()[3];
        let mut batch = format!(
            "link set lo up\nlink set eth0 address 02:00:00:00:03:{suffix:02x}\naddr add {}/24 dev eth0\nlink set eth0 up\n",
            self.address
        );
        if self.outbound {
            batch.push_str(&format!("route add default via {GATEWAY} dev eth0\n"));
        }
        ip(&batch)
    }
}
