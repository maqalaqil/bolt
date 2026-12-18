//! Optional fast path for outside TCP connections, off unless the API server
//! runs with `--tcp-bypass`.
//!
//! A container of an outbound network gets a system call filter that reports
//! each `connect()` to a thread of the API server, which lives in the host's
//! network. If the destination passes every check below, the thread connects a
//! socket of the host itself and puts it in place of the container's socket.
//! Data then flows without the relay.
//!
//! Safety does not depend on the checks alone. Each replacement socket is tied
//! to the host's outside interface with `SO_BINDTODEVICE` before it connects.
//! An unprivileged process cannot change or remove that binding, and a socket
//! bound to that interface can never reach the host's loopback addresses. A
//! container that races the checks, or hands the socket to another process,
//! can therefore reach no more than what outbound access allows anyway.
//!
//! Everything else keeps the usual path: UDP, IPv6, bound or listening
//! sockets, destinations on the container's own networks, loopback, link-local
//! and reserved addresses, and destinations that the host reaches through any
//! other interface.
use anyhow::{bail, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    fs, io,
    net::Ipv4Addr,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use super::subnet::Subnet;
mod sys;
mod watch;
use sys::*;
use watch::Watcher;

/// Connections that wait for the host's answer, per container and in all.
/// Further ones take the usual path.
const EACH: usize = 64;
const MOST: usize = 1024;
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// Counts changes of networks of running containers. A container's routes
/// are read again after each change.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Call before and after a running container joins or leaves a network.
pub(crate) fn networks_change() {
    CHANGES.fetch_add(1, Ordering::AcqRel);
}

/// The networks of one container that must stay on their bridges.
type Own = Vec<Subnet>;

struct Server {
    members: Mutex<mpsc::Sender<(UnixStream, Own)>>,
    watcher: Watcher,
}

static SERVER: OnceLock<Server> = OnceLock::new();

/// Take `--tcp-bypass` out of the API server's options.
pub(crate) fn options(
    all: impl Iterator<Item = std::ffi::OsString>,
) -> (bool, std::vec::IntoIter<std::ffi::OsString>) {
    let mut wanted = false;
    let rest: Vec<_> = all
        .filter(|option| {
            let this = option == "--tcp-bypass";
            wanted |= this;
            !this
        })
        .collect();
    (wanted, rest.into_iter())
}

/// Start the thread that accepts containers. Call it from a thread in the
/// host's network, after the process has entered its final user namespace:
/// every thread it starts stays in that network.
pub(crate) fn enable() -> Result<()> {
    let host = Interface::find().context("finding the host's outside interface")?;
    // Forked before any thread of this module starts.
    let watcher = Watcher::start()?;
    let namespace = fs::metadata("/proc/thread-self/ns/net")?.ino();
    let (sender, receiver) = mpsc::channel::<(UnixStream, Own)>();
    thread::Builder::new()
        .name("tcp-bypass".into())
        .spawn(move || {
            let host = Arc::new(Mutex::new(host));
            for (channel, own) in receiver {
                let host = Arc::clone(&host);
                let _ = thread::Builder::new().spawn(move || {
                    if let Err(error) = member(channel, own, namespace, &host) {
                        eprintln!("bolt: tcp bypass: {error:#}");
                    }
                });
            }
        })
        .context("starting the tcp bypass thread")?;
    let server = Server {
        members: Mutex::new(sender),
        watcher,
    };
    if SERVER.set(server).is_err() {
        bail!("repeated --tcp-bypass");
    }
    Ok(())
}

/// Prepare the channel through which a new container hands over its filter.
/// The caller passes the returned end to the container.
pub(crate) fn offer(own: Own) -> Result<Option<UnixStream>> {
    let Some(server) = SERVER.get() else {
        return Ok(None);
    };
    let (daemon, child) = UnixStream::pair()?;
    let sent = server.members.lock().unwrap().send((daemon, own));
    sent.ok().context("the tcp bypass thread has stopped")?;
    Ok(Some(child))
}

// Offsets in struct seccomp_data.
const NR: u32 = 0;
const ARCH: u32 = 4;
#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xc000_00b7;

fn statement(code: u32, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    }
}

fn branch(k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
        jt,
        jf,
        k,
    }
}

/// Report `connect()` and `listen()` of the native architecture and refuse
/// io_uring, which would bypass the report. Allow everything else. Other
/// forms of the calls reach only the container's own network.
fn program() -> Vec<libc::sock_filter> {
    let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let ret = libc::BPF_RET | libc::BPF_K;
    vec![
        statement(load, ARCH),
        branch(AUDIT_ARCH, 0, 6),
        statement(load, NR),
        branch(libc::SYS_connect as u32, 3, 0),
        branch(libc::SYS_listen as u32, 2, 0),
        branch(libc::SYS_io_uring_setup as u32, 0, 2),
        statement(ret, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        statement(ret, libc::SECCOMP_RET_USER_NOTIF),
        statement(ret, libc::SECCOMP_RET_ALLOW),
    ]
}

/// In the container, before its program starts and while it may still
/// install filters: report connections and hand the report channel over.
pub(crate) fn install(mut channel: UnixStream) -> Result<()> {
    let program = program();
    let fprog = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr().cast_mut(),
    };
    const SET_MODE_FILTER: libc::c_ulong = 1;
    // SAFETY: a valid program that outlives the call; the kernel copies it.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
            std::ptr::from_ref(&fprog),
        )
    };
    if fd < 0 {
        // Nothing has changed yet: connections take the usual path.
        let error = io::Error::last_os_error();
        eprintln!("bolt: tcp bypass unavailable: {error}");
        return Ok(());
    }
    // SAFETY: the kernel returned a new descriptor.
    let listener = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    // From here on every connect() is reported. Without a reader it would
    // fail, so the container must not start unless the server took over.
    send_descriptor(&channel, &listener).context("handing over the tcp bypass filter")?;
    drop(listener);
    channel.set_read_timeout(Some(HANDOVER))?;
    let mut answer = [0u8];
    let taken = std::io::Read::read_exact(&mut channel, &mut answer).is_ok() && answer == *b"A";
    anyhow::ensure!(
        taken,
        "the API server did not take over the tcp bypass filter"
    );
    Ok(())
}

const HANDOVER: Duration = Duration::from_secs(10);

fn send_descriptor(channel: &UnixStream, fd: &OwnedFd) -> io::Result<()> {
    let mut byte = *b"B";
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: all-zero is valid for msghdr.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    // SAFETY: the control buffer holds exactly one header with one descriptor.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), fd.as_raw_fd());
        if libc::sendmsg(channel.as_raw_fd(), &message, libc::MSG_NOSIGNAL) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn receive_descriptor(channel: &UnixStream) -> io::Result<Option<OwnedFd>> {
    let mut byte = [0u8];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: all-zero is valid for msghdr.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    // SAFETY: the buffers stay valid during the call.
    let size = unsafe { libc::recvmsg(channel.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel filled the control buffer it was given.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        if size == 0 || header.is_null() || (*header).cmsg_type != libc::SCM_RIGHTS {
            return Ok(None);
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>());
        Ok(Some(OwnedFd::from_raw_fd(fd)))
    }
}

/// The host's outside interface and its IPv4 addresses.
struct Interface {
    name: CString,
    addresses: HashSet<Ipv4Addr>,
    checked: Instant,
    /// Whether the host sends traffic for a destination from this
    /// interface. Forgotten with the rest at each refresh.
    routed: HashMap<Ipv4Addr, bool>,
}

const FRESH: Duration = Duration::from_secs(5);
const ROUTED_KEPT: usize = 4096;

impl Interface {
    /// The device of the default route with the lowest metric.
    fn find() -> Result<Self> {
        let routes = fs::read_to_string("/proc/thread-self/net/route")?;
        let default = routes
            .lines()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let (name, destination, metric) = (fields.first()?, fields.get(1)?, fields.get(6)?);
                (*destination == "00000000").then(|| (metric.parse::<u32>().ok(), name.to_string()))
            })
            .min()
            .map(|(_, name)| name)
            .context("the host has no default IPv4 route")?;
        let name = CString::new(default)?;
        let addresses = addresses_of(&name)?;
        Ok(Self {
            name,
            addresses,
            checked: Instant::now(),
            routed: HashMap::new(),
        })
    }

    fn refresh(&mut self) {
        if self.checked.elapsed() < FRESH {
            return;
        }
        self.checked = Instant::now();
        if let Ok(fresh) = Self::find() {
            *self = fresh;
        }
    }
}

fn addresses_of(name: &CString) -> io::Result<HashSet<Ipv4Addr>> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list that freeifaddrs releases below.
    if unsafe { libc::getifaddrs(&mut list) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = HashSet::new();
    let mut entry = list;
    while !entry.is_null() {
        // SAFETY: a live element of the list from getifaddrs.
        let item = unsafe { &*entry };
        // SAFETY: interface names are NUL-terminated.
        let same = unsafe { libc::strcmp(item.ifa_name, name.as_ptr()) } == 0;
        if same && !item.ifa_addr.is_null() {
            // SAFETY: the family says which structure the address is.
            let family = unsafe { (*item.ifa_addr).sa_family } as i32;
            if family == libc::AF_INET {
                // SAFETY: an AF_INET address is a sockaddr_in.
                let raw = unsafe { &*item.ifa_addr.cast::<libc::sockaddr_in>() };
                found.insert(Ipv4Addr::from(u32::from_be(raw.sin_addr.s_addr)));
            }
        }
        entry = item.ifa_next;
    }
    // SAFETY: the list from getifaddrs, released once.
    unsafe { libc::freeifaddrs(list) };
    Ok(found)
}

/// Destinations that never take the fast path, whatever the route says.
pub(super) fn eligible(destination: Ipv4Addr, own: &[Subnet]) -> bool {
    let first = destination.octets()[0];
    !(destination.is_loopback()
        || first == 0
        || destination.is_link_local()
        || destination.is_multicast()
        || first >= 240
        || destination == super::bridge::RESOLVER
        || own.iter().any(|subnet| subnet.contains(destination)))
}

/// The routes of one container's own network, other than its default route.
/// Destinations they cover stay on the container's networks, including
/// networks that it joined while it runs and the shared DNS address.
#[derive(Default)]
struct Routes {
    read: Option<u64>,
    table: Vec<(u32, u32)>,
}

impl Routes {
    fn cover(&mut self, pid: libc::pid_t, destination: Ipv4Addr) -> bool {
        let now = CHANGES.load(Ordering::Acquire);
        if self.read != Some(now) {
            match fs::read_to_string(format!("/proc/{pid}/net/route")) {
                Ok(text) => {
                    self.table = parse_routes(&text);
                    self.read = Some(now);
                }
                // Unknown routes: keep the usual path.
                Err(_) => return true,
            }
        }
        let address = u32::from(destination);
        self.table
            .iter()
            .any(|&(network, mask)| address & mask == network)
    }
}

/// Destination and mask of every route but the default one, in host order.
fn parse_routes(text: &str) -> Vec<(u32, u32)> {
    let hex = |field: &str| u32::from_str_radix(field, 16).ok().map(u32::from_be);
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (network, mask) = (hex(fields.get(1)?)?, hex(fields.get(7)?)?);
            (mask != 0).then_some((network & mask, mask))
        })
        .collect()
}

fn member(
    channel: UnixStream,
    own: Own,
    namespace: u64,
    host: &Arc<Mutex<Interface>>,
) -> Result<()> {
    // The container sends its filter right before its program starts.
    let Some(listener) = receive_descriptor(&channel)? else {
        return Ok(());
    };
    // The container starts its program only after this answer.
    std::io::Write::write_all(&mut &channel, b"A")?;
    drop(channel);
    let server = SERVER.get().context("tcp bypass server")?;
    // A copy outlives this server, so that the container keeps its network.
    server.watcher.keep(&listener)?;
    let listener = Arc::new(listener);
    let waiting = Arc::new(AtomicUsize::new(0));
    let mut routes = Routes::default();
    while reported(&listener) {
        // SAFETY: all-zero is a valid request buffer.
        let mut request: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        // SAFETY: a buffer of the type that this request fills.
        let got = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_RECV,
                &mut request,
            )
        };
        if got < 0 {
            // Interrupted, or the caller left before it was read.
            continue;
        }
        let decision = Decision {
            listener: Arc::clone(&listener),
            request,
        };
        if request.data.nr == libc::SYS_listen as i32 {
            decision.listen(namespace);
            continue;
        }
        match decision.prepare(&own, &mut routes, namespace, host) {
            Ok(Step::Pending(pending)) => {
                // A host service usually accepts at once. A caller that does
                // not block gets the connecting socket at once, as from its
                // own connect(). Others wait on a thread of their own, so
                // that one slow peer delays nobody.
                // Reading the outcome clears the socket's error: keep it.
                let early = if pending.done {
                    Some(Ok(()))
                } else {
                    outcome(&pending.replacement, 0)
                };
                if let Some(result) = early {
                    decision.finish(pending, result);
                } else if !pending.blocking {
                    decision.in_progress(&pending);
                } else if let Some(slot) = Slot::take(&waiting) {
                    let moved = move || {
                        let _slot = slot;
                        decision.complete(pending);
                    };
                    if let Err(error) = thread::Builder::new().spawn(moved) {
                        eprintln!("bolt: tcp bypass: {error}");
                    }
                } else {
                    // Too many wait already: the relay takes this one.
                    decision.answer(0, true);
                }
            }
            Ok(Step::Failed(error)) => decision.answer(error, false),
            Ok(Step::Usual) | Err(_) => decision.answer(0, true),
        }
    }
    Ok(())
}

/// Answer a reported `listen()`. A swapped socket lives in the host's
/// network: listening there would open a port of the host, so it is refused.
/// Any other socket listens as asked. The listening happens on a copy of the
/// socket that was checked, so a caller that swaps descriptors meanwhile
/// changes nothing. Returns the error for the caller, or 0.
fn listen_for(request: &libc::seccomp_notif, namespace: u64) -> i32 {
    let (tid, target) = (request.pid as libc::pid_t, request.data.args[0] as RawFd);
    let backlog = request.data.args[1] as i32;
    let Ok(socket) = socket_of(tid, target) else {
        // The caller left, or the descriptor is no socket of its own.
        return libc::EBADF;
    };
    if namespace_of(&socket).map_or(true, |inner| inner == namespace) {
        return libc::EOPNOTSUPP;
    }
    // SAFETY: listen on a live descriptor.
    if unsafe { libc::listen(socket.as_raw_fd(), backlog) } < 0 {
        return io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
    }
    0
}

/// One connection that waits on a thread of its own.
struct Slot {
    container: Arc<AtomicUsize>,
    all: &'static AtomicUsize,
}

impl Slot {
    fn take(container: &Arc<AtomicUsize>) -> Option<Self> {
        Self::take_from(container, &WAITING, EACH, MOST)
    }

    fn take_from(
        container: &Arc<AtomicUsize>,
        all: &'static AtomicUsize,
        each: usize,
        most: usize,
    ) -> Option<Self> {
        if container.fetch_add(1, Ordering::AcqRel) >= each {
            container.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        if all.fetch_add(1, Ordering::AcqRel) >= most {
            all.fetch_sub(1, Ordering::AcqRel);
            container.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self {
            container: Arc::clone(container),
            all,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.container.fetch_sub(1, Ordering::AcqRel);
        self.all.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What happens with one reported connection.
enum Step {
    /// The container's own socket and network handle it.
    Usual,
    /// The host's attempt was refused or failed at once.
    Failed(i32),
    /// The host's socket is connecting.
    Pending(Pending),
}

struct Pending {
    replacement: OwnedFd,
    target: RawFd,
    done: bool,
    /// The caller waits in connect() until the attempt ends.
    blocking: bool,
}

struct Decision {
    listener: Arc<OwnedFd>,
    request: libc::seccomp_notif,
}

impl Decision {
    /// True while the calling thread still waits for this answer.
    fn valid(&self) -> bool {
        let id = self.request.id;
        // SAFETY: the request reads one u64.
        unsafe {
            libc::ioctl(
                self.listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_ID_VALID,
                &id,
            ) == 0
        }
    }

    /// `proceed` lets the kernel run the call on the container's own socket.
    fn answer(&self, error: i32, proceed: bool) {
        let response = libc::seccomp_notif_resp {
            id: self.request.id,
            val: 0,
            error: -error,
            flags: if proceed {
                libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32
            } else {
                0
            },
        };
        // SAFETY: a response of the type that this request reads.
        unsafe {
            libc::ioctl(
                self.listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND,
                &response,
            )
        };
    }

    fn prepare(
        &self,
        own: &[Subnet],
        routes: &mut Routes,
        namespace: u64,
        host: &Mutex<Interface>,
    ) -> Result<Step> {
        let data = self.request.data;
        let (pid, target) = (self.request.pid as libc::pid_t, data.args[0] as RawFd);
        let process = pidfd_open(pid)?;
        // The process behind the PID is the caller only while it waits.
        if !self.valid() {
            return Ok(Step::Usual);
        }
        let original = pidfd_getfd(&process, target)?;
        // A socket of the host's network was swapped before: the binding to
        // the outside interface keeps it there, whatever it connects to.
        if !unbound_tcp(&original) || namespace_of(&original)? == namespace {
            return Ok(Step::Usual);
        }
        let Some(destination) = destination(pid, data.args[1], data.args[2])? else {
            return Ok(Step::Usual);
        };
        if !eligible(*destination.ip(), own) || routes.cover(pid, *destination.ip()) {
            return Ok(Step::Usual);
        }
        // The memory and routes read above belong to the caller only while it
        // waits.
        if !self.valid() {
            return Ok(Step::Usual);
        }
        let device = {
            let mut host = host.lock().unwrap();
            host.refresh();
            let ip = *destination.ip();
            let routed = match host.routed.get(&ip) {
                Some(&known) => known,
                None => {
                    let known = routed_through(&host.addresses, ip);
                    // Bounded: a container that probes many addresses only
                    // costs a probe each.
                    if host.routed.len() < ROUTED_KEPT {
                        host.routed.insert(ip, known);
                    }
                    known
                }
            };
            if !routed {
                return Ok(Step::Usual);
            }
            host.name.clone()
        };
        let replacement = open_tcp()?;
        // Neither tie can be undone: the socket stays on the outside
        // interface and on its own port, also after a disconnect. The server
        // refuses listen() on it, see `listen`.
        if bind_to_device(&replacement, &device).is_err() || pin_port(&replacement).is_err() {
            return Ok(Step::Usual);
        }
        copy_options(&original, &replacement);
        let blocking = flags_of(&original)? & libc::O_NONBLOCK == 0;
        match start_connect(&replacement, destination) {
            Ok(done) => Ok(Step::Pending(Pending {
                replacement,
                target,
                done,
                blocking,
            })),
            // As the container would have seen it.
            Err(error) => Ok(Step::Failed(error.raw_os_error().unwrap_or(libc::EIO))),
        }
    }

    /// Wait for the host's attempt and hand the socket over if it worked.
    fn complete(&self, pending: Pending) {
        if pending.done {
            return self.finish(pending, Ok(()));
        }
        let result = loop {
            if let Some(result) = outcome(&pending.replacement, 1000) {
                break result;
            }
            if !self.valid() {
                return;
            }
        };
        self.finish(pending, result);
    }

    /// Answer with the outcome of the attempt, read once: the kernel clears
    /// a socket's error when it is read.
    fn finish(&self, pending: Pending, result: io::Result<()>) {
        if let Err(error) = result {
            return self.answer(error.raw_os_error().unwrap_or(libc::EIO), false);
        }
        match self.hand_over(&pending) {
            Ok(true) => self.answer(0, false),
            // The caller left, or the descriptor could not be placed.
            Ok(false) | Err(_) => self.answer(0, true),
        }
    }

    fn listen(&self, namespace: u64) {
        self.answer(listen_for(&self.request, namespace), false);
    }

    /// Hand over a socket that is still connecting, and tell the caller so.
    fn in_progress(&self, pending: &Pending) {
        match self.hand_over(pending) {
            Ok(true) => self.answer(libc::EINPROGRESS, false),
            Ok(false) | Err(_) => self.answer(0, true),
        }
    }

    fn hand_over(&self, pending: &Pending) -> io::Result<bool> {
        set_blocking(&pending.replacement, pending.blocking)?;
        let pid = self.request.pid as libc::pid_t;
        let add = libc::seccomp_notif_addfd {
            id: self.request.id,
            flags: libc::SECCOMP_ADDFD_FLAG_SETFD as u32,
            srcfd: pending.replacement.as_raw_fd() as u32,
            newfd: pending.target as u32,
            newfd_flags: if close_on_exec(pid, pending.target) {
                libc::O_CLOEXEC as u32
            } else {
                0
            },
        };
        // SAFETY: a request of the type that this ioctl reads. It fails if the
        // caller stopped waiting.
        let added = unsafe {
            libc::ioctl(
                self.listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_ADDFD,
                &add,
            )
        };
        Ok(added >= 0)
    }
}

#[cfg(test)]
mod tests;
