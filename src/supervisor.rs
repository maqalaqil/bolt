//! One local, single-threaded supervisor per project. Control uses a private
//! Unix socket, never a PID read from disk. Services do not survive teardown.
mod earlier;
mod logs;
mod project;
mod service;
mod shutdown;
mod standalone;
use crate::{
    health,
    network::{self, ports::Protocol},
    runtime,
};
use anyhow::{ensure, Context, Result};
pub use earlier::check_earlier;
pub use logs::compose_logs;
pub use project::{path_key, project_key, select, vacant, Key};
pub(crate) use service::backoff;
pub use service::Restart;
use service::Service;
use shutdown::Shutdown;
pub use shutdown::{stop, stop_timeout};
pub(crate) use shutdown::{DEFAULT_GRACE, MAX_GRACE};
pub use standalone::{service_request, Identity};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub struct Task<'a> {
    pub name: &'a str,
    pub identity: Option<Identity<'a>>,
    pub image: crate::image::Root,
    pub job: runtime::Job,
    pub completed: Vec<&'a str>,
    pub started: Vec<&'a str>,
    pub healthy: Vec<&'a str>,
    pub health: Option<health::Check>,
    pub stop_signal: i32,
    pub stop_grace: Duration,
    pub restart: Restart,
}

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn terminate(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

// Address through an open directory so a long BOLT_HOME doesn't exceed sun_path.
struct Endpoint {
    dir: File,
    path: PathBuf,
}
impl Endpoint {
    fn open(base: &Path, key: &str, create: bool) -> Result<Self> {
        let p = base.join("services").join(key);
        if create {
            DirBuilder::new().mode(0o700).recursive(true).create(&p)?;
        }
        let md = fs::symlink_metadata(&p).context("no active service project")?;
        ensure!(
            md.is_dir() && md.mode() & 0o077 == 0 && md.uid() == unsafe { libc::geteuid() },
            "expected a private service directory"
        );
        let dir = File::open(&p)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}/control.sock", dir.as_raw_fd()));
        Ok(Self { dir, path })
    }
}

pub(crate) fn private_listener(path: &Path) -> Result<(UnixListener, fs::Metadata)> {
    bind_listener(path, 0o600)
}

/// Controllers that drop UID can retain the socket group. Only the opt-in
/// guest listener allows this, behind a private directory pinned across bind.
pub(crate) fn guest_listener(path: &Path) -> Result<(UnixListener, fs::Metadata)> {
    let parent = path.parent().context("missing socket directory")?;
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    let md = dir.metadata()?;
    ensure!(
        md.mode() & 0o7777 == 0o700 && md.uid() == unsafe { libc::geteuid() },
        "API socket aliases require a private 0700 socket directory owned by the server"
    );
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
        .join(path.file_name().context("missing socket name")?);
    let (listener, bound) = bind_listener(&pinned, 0o660)?;
    let actual = fs::symlink_metadata(path)?;
    ensure!(
        (actual.dev(), actual.ino()) == (bound.dev(), bound.ino())
            && bound.uid() == md.uid()
            && bound.gid() == unsafe { libc::getegid() },
        "unexpected API socket or group"
    );
    Ok((listener, bound))
}

// UnixListener::bind starts listening before returning. Set the creation
// mask up front so even the first successful connection sees the right mode.
// All callers are dedicated single-threaded launchers. Restore their mask
// before any service, helper or API job can inherit it.
fn bind_listener(path: &Path, mode: u32) -> Result<(UnixListener, fs::Metadata)> {
    // SAFETY: no concurrent filesystem or thread creation in this process.
    let previous = unsafe { libc::umask(0o777 & !mode) };
    let listener = UnixListener::bind(path);
    unsafe {
        libc::umask(previous);
    }
    let listener = listener.context("binding Unix socket (path must be unused)")?;
    let bound = fs::symlink_metadata(path)?;
    ensure!(
        bound.file_type().is_socket() && bound.mode() & 0o777 == mode,
        "expected a private control socket"
    );
    Ok((listener, bound))
}

struct Control {
    endpoint: Endpoint,
    listener: UnixListener,
    bound: fs::Metadata,
    _old: Option<File>,
}
impl Control {
    fn bind(base: &Path, key: Key<'_>) -> Result<Self> {
        let endpoint = Endpoint::open(base, key.name, true)?;
        // SAFETY: retain the directory and its exclusive lease until shutdown.
        if unsafe { libc::flock(endpoint.dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error()).context("project is already running");
        }
        let old = key.claim(base, &endpoint)?;
        if let Ok(md) = endpoint.path.symlink_metadata() {
            ensure!(
                md.file_type().is_socket(),
                "refusing to replace a non-socket"
            );
            fs::remove_file(&endpoint.path)?;
        }
        let (listener, bound) = private_listener(&endpoint.path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            endpoint,
            listener,
            bound,
            _old: old,
        })
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        if self.endpoint.path.symlink_metadata().is_ok_and(|current| {
            (current.dev(), current.ino()) == (self.bound.dev(), self.bound.ino())
        }) {
            let _ = fs::remove_file(&self.endpoint.path);
        }
    }
}

pub fn list(base: &Path, json: bool) -> Result<i32> {
    let dir = base.join("services");
    let mut records = Vec::new();
    if !json {
        println!("NAME\tPID\tSTATUS");
    }
    let mut keys = Vec::new();
    if dir.try_exists()? {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if let Ok(key) = entry.file_name().into_string() {
                if key.starts_with("run-") && entry.file_type()?.is_dir() {
                    keys.push(key);
                }
            }
        }
    }
    keys.sort();
    for key in keys {
        let result = if json {
            standalone::inspect(base, &key).map(|row| records.push(row))
        } else {
            request(base, &key, "list", None).map(|_| ())
        };
        if let Err(e) = result {
            // A service may have exited after the directory scan.
            if !e.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                )
            }) {
                return Err(e);
            }
        }
    }
    if json {
        println!("{}", serde_json::Value::Array(records));
    }
    Ok(0)
}

pub(crate) fn connect(base: &Path, key: &str) -> Result<UnixStream> {
    let endpoint = Endpoint::open(base, key, false)?;
    UnixStream::connect(&endpoint.path).context("project is not running")
}

pub fn request(base: &Path, key: &str, action: &str, service: Option<&str>) -> Result<i32> {
    let header = format!("{action} {}", service.unwrap_or(""));
    send(base, key, &header, Duration::ZERO)
}

pub fn port(
    base: &Path,
    project: Option<&str>,
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<i32> {
    let usage = if project.is_some() {
        "usage: bolt compose port SERVICE CONTAINER_PORT[/tcp|/udp]"
    } else {
        "usage: bolt port NAME [CONTAINER_PORT[/tcp|/udp]]"
    };
    let name = args
        .next()
        .and_then(|s| s.into_string().ok())
        .context(usage)?;
    crate::mounts::validate_name(&name).context("invalid port lookup target")?;
    let target = match args.next() {
        // A supervisor of an earlier release knows plain TCP ports only.
        Some(s) => match network::ports::service(s.to_str().context(usage)?)? {
            (port, Protocol::Tcp) => port.to_string(),
            (port, protocol) => format!("{port}/{protocol}"),
        },
        None if project.is_none() => "*".to_owned(),
        None => anyhow::bail!(usage),
    };
    ensure!(args.next().is_none(), usage);
    // The colon is illegal in service names. An older supervisor rejects
    // this request instead of silently returning an empty mapping.
    let key = format!("run-{name}");
    request(
        base,
        project.unwrap_or(&key),
        "port",
        Some(&format!("{name}:{target}")),
    )
}

fn published(filter: &str, jobs: &BTreeMap<&str, Service<'_>>) -> Result<String> {
    let (name, target) = filter
        .split_once(':')
        .context("expected service and port")?;
    let service = jobs.get(name).context("unknown service")?;
    let port = match target {
        "*" => None,
        s => Some(network::ports::service(s)?),
    };
    service.task.job.network.published(port)
}

fn send(base: &Path, key: &str, header: &str, grace: Duration) -> Result<i32> {
    let mut client = response(base, key, header, grace)?;
    io::copy(&mut client, &mut io::stdout())?;
    Ok(0)
}

fn response(base: &Path, key: &str, header: &str, grace: Duration) -> Result<UnixStream> {
    let mut client = connect(base, key)?;
    let timeout = Duration::from_secs(10);
    client.set_read_timeout(Some(timeout + grace))?;
    client.set_write_timeout(Some(timeout))?;
    client.write_all(header.as_bytes())?;
    client.shutdown(std::net::Shutdown::Write)?;
    let mut status = [0];
    client.read_exact(&mut status)?;
    if status[0] != 0 {
        let mut message = String::new();
        client.take(4096).read_to_string(&mut message)?;
        anyhow::bail!("{message}")
    }
    Ok(client)
}

pub(crate) struct Startup {
    pub(crate) ack: File,
    pub(crate) ready: bool,
    /// Told when this attempt has started or failed, whichever comes first.
    pub(crate) waiter: Option<Rc<Cell<Option<bool>>>>,
    /// The launcher waits for files that an earlier server still holds.
    pub(crate) waits: bool,
    /// By now, people can notice that wait.
    pub(crate) noticeable: bool,
}

impl Drop for Startup {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter {
            waiter.set(Some(true));
        }
    }
}
impl Startup {
    pub(crate) fn new(ack: File) -> Self {
        Self {
            ack,
            ready: false,
            waiter: None,
            waits: false,
            noticeable: false,
        }
    }

    pub(crate) fn executed(&mut self) -> Result<bool> {
        let mut byte = [0];
        loop {
            match self.ack.read(&mut byte) {
                Ok(0) => {
                    ensure!(self.ready, "service exited during setup");
                    return Ok(true);
                }
                Ok(_) if byte[0] == b'R' && !self.ready => self.ready = true,
                Ok(_) if byte[0] == b'W' && !self.ready => {
                    self.noticeable = self.waits;
                    self.waits = true;
                }
                Ok(_) => anyhow::bail!("service could not execute its command"),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

// Exec commands have independent process handles and output streams. Only
// the final exit byte travels over the control channel. Keep monitoring the
// service and responding to stop/ps while a command or its consumer stalls.
struct Invocation {
    process: Process,
    client: UnixStream,
    slot: usize,
}

enum Process {
    Running(runtime::Child, Option<OwnedFd>),
    /// The service was dividing its cgroup. Only this command waits.
    Delayed(Box<Delayed>),
}

struct Delayed {
    service: String,
    options: crate::exec::Options,
    stdio: [OwnedFd; 3],
    retry: Option<runtime::Retry>,
}

impl Delayed {
    /// Look the service up each time, because it may have stopped meanwhile.
    fn start(mut self: Box<Self>, jobs: &BTreeMap<&str, Service<'_>>) -> Result<Process> {
        let (target, job) = jobs
            .get(self.service.as_str())
            .and_then(|s| s.live().map(|c| (c, &s.task.job)))
            .context("no running service with this name")?;
        match target.spawn_exec(job, &self.options, &self.stdio) {
            Ok(mut child) => {
                let pidfd = child.pidfd().ok();
                Ok(Process::Running(child, pidfd))
            }
            Err(e) => {
                self.retry = runtime::Retry::after(&e, self.retry, Instant::now());
                if self.retry.is_none() {
                    return Err(e);
                }
                Ok(Process::Delayed(self))
            }
        }
    }
}

/// A launcher diagnostic follows 125 only for setup failures. A program that
/// itself returns 125 sends just the status.
fn refuse(client: &mut UnixStream, error: &anyhow::Error) {
    let mut reply = vec![125];
    let _ = write!(reply, "{error:#}");
    let _ = client.write_all(&reply);
}

impl Invocation {
    fn watch(&mut self, fds: &mut Vec<libc::pollfd>, wake: &mut Instant) {
        self.slot = fds.len();
        let pidfd = match &self.process {
            Process::Running(_, Some(pidfd)) => Some(pidfd.as_raw_fd()),
            Process::Running(_, None) => {
                *wake = (*wake).min(Instant::now() + Duration::from_millis(50));
                None
            }
            Process::Delayed(delayed) => {
                *wake = delayed.retry.map_or(*wake, |r| r.next.min(*wake));
                None
            }
        };
        for fd in std::iter::once(self.client.as_raw_fd()).chain(pidfd) {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
    }

    /// Returns the command while it runs or waits.
    fn advance(mut self, fds: &[libc::pollfd], jobs: &BTreeMap<&str, Service<'_>>) -> Option<Self> {
        // The peer sends nothing after its request. A disconnect cancels
        // just this command via Child::drop. Never kill by a recorded PID.
        if fds[self.slot].revents != 0 {
            return None;
        }
        let code = match self.process {
            Process::Running(ref mut child, _) => match child.try_wait() {
                Ok(None) => return Some(self),
                Ok(Some(code)) => code,
                Err(_) => 125,
            },
            Process::Delayed(ref delayed)
                if delayed.retry.is_some_and(|r| Instant::now() < r.next) =>
            {
                return Some(self)
            }
            Process::Delayed(delayed) => match delayed.start(jobs) {
                Ok(process) => {
                    self.process = process;
                    return Some(self);
                }
                Err(e) => {
                    refuse(&mut self.client, &e);
                    return None;
                }
            },
        };
        let _ = self.client.write_all(&[code as u8]);
        None
    }
}

fn control_header(client: &mut UnixStream) -> Result<String> {
    // Legacy clients end the header with a write-side shutdown. Exec needs
    // the same connection after its newline. Bound total header time even
    // when a partial sender makes slow progress.
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut buf = [0u8; 160];
    let mut used = 0;
    loop {
        client.set_read_timeout(Some(
            deadline
                .checked_duration_since(Instant::now())
                .context("service request timed out")?,
        ))?;
        let n = client.read(&mut buf[used..])?;
        if n == 0 {
            break;
        }
        used += n;
        ensure!(used < buf.len(), "control command too long");
        if buf[used - 1] == b'\n' {
            used -= 1;
            break;
        }
    }
    Ok(std::str::from_utf8(&buf[..used])?.to_owned())
}

fn handle(
    mut client: UnixStream,
    commands: Option<&mut Vec<Invocation>>,
    jobs: &mut BTreeMap<&str, Service<'_>>,
    detached: bool,
) -> Result<Option<(UnixStream, Option<Duration>)>> {
    let timeout = Some(Duration::from_millis(250));
    client.set_write_timeout(timeout)?;
    let command = control_header(&mut client)?;
    let (action, filter) = command.split_once(' ').context("invalid command")?;
    if action == "restart-policy" {
        let update = filter.split_once(':').and_then(|(id, policy)| {
            let service = jobs.values_mut().next()?;
            if service.task.identity.as_ref()?.id != id
                || commands.is_none()
                || service.live().is_none()
            {
                return None;
            }
            Some((service, policy.parse::<Restart>().ok()?))
        });
        if let Some((service, policy)) = update {
            service.task.restart = policy;
            client.write_all(&[0])?;
        } else {
            client.write_all(
                b"\x01invalid policy or container changed or stopped, refresh the list",
            )?;
        }
        return Ok(None);
    }
    let (action, filter, log_option) = if matches!(action, "inspect-job" | "stop-id" | "logs-id") {
        let Some((service, identity)) = jobs
            .values()
            .next()
            .and_then(|s| s.task.identity.as_ref().map(|id| (s, id)))
        else {
            client.write_all(b"\x01expected a standalone job")?;
            return Ok(None);
        };
        if action == "inspect-job" {
            if filter != ":json" {
                client.write_all(b"\x01unsupported job inspection format")?;
                return Ok(None);
            }
            let info = service.inspect(identity, commands.is_none())?;
            let mut reply = vec![0];
            serde_json::to_writer(&mut reply, &info)?;
            client.write_all(&reply)?;
            return Ok(None);
        }
        let Some((id, option)) = filter.split_once(':') else {
            client.write_all(b"\x01invalid job identity request")?;
            return Ok(None);
        };
        if id != identity.id {
            client.write_all(b"\x01job identity changed, refresh the service list")?;
            return Ok(None);
        }
        // Continue on this same connection, with no second name lookup.
        if action == "stop-id" {
            ("shutdown", option, None)
        } else {
            (
                "logs",
                service.task.name,
                (!option.is_empty()).then_some(option),
            )
        }
    } else if action == "logs-tail" {
        let Some((name, option)) = filter.split_once(':') else {
            client.write_all(b"\x01expected service and log tail")?;
            return Ok(None);
        };
        ("logs", name, Some(option))
    } else {
        (action, filter, None)
    };
    let tail = if let Some(option) = log_option {
        let Some(count) = option
            .strip_prefix("tail=")
            .and_then(|s| logs::count(s).ok())
        else {
            client.write_all(b"\x01invalid log tail")?;
            return Ok(None);
        };
        Some(count)
    } else {
        None
    };
    if matches!(action, "exec" | "exec-tty") {
        let Some(commands) = commands else {
            client.write_all(b"\x01project is stopping")?;
            return Ok(None);
        };
        if jobs.get(filter).and_then(Service::live).is_none() {
            client.write_all(b"\x01no running service with this name")?;
            return Ok(None);
        }
        if commands.len() >= 32 {
            client.write_all(b"\x01too many simultaneous exec commands")?;
            return Ok(None);
        }
        client.set_read_timeout(timeout)?;
        client.write_all(&[0])?;
        let (options, stdio) = crate::exec::receive(&mut client, action == "exec-tty")?;
        client.set_nonblocking(true)?;
        let first = Box::new(Delayed {
            service: filter.to_owned(),
            options,
            stdio,
            retry: None,
        });
        match first.start(jobs) {
            Ok(process) => commands.push(Invocation {
                process,
                client,
                slot: 0,
            }),
            Err(e) => refuse(&mut client, &e),
        }
        return Ok(None);
    }
    if action == "port" {
        match published(filter, jobs) {
            Ok(ports) => write!(client, "\x00{ports}")?,
            Err(error) => write!(client, "\x01{error}")?,
        }
        return Ok(None);
    }
    if action == "shutdown" {
        let grace = filter
            .strip_prefix("timeout=")
            .and_then(|s| shutdown::parse_seconds(s).ok());
        if let Some(grace) = grace {
            return Ok(Some((client, Some(grace))));
        }
        client.write_all(b"\x01invalid stop timeout")?;
        return Ok(None);
    }
    if action == "logs" && !detached {
        client.write_all(b"\x01logs are available only for detached services")?;
        return Ok(None);
    }
    if !filter.is_empty() && !jobs.contains_key(filter) {
        client.write_all(b"\x01unknown or pending service")?;
        return Ok(None);
    }
    if action == "down" {
        return Ok(Some((client, None)));
    }
    client.write_all(&[0])?;
    match action {
        "ps" | "list" => {
            if action == "ps" {
                writeln!(client, "SERVICE\tPID\tSTATUS")?;
            }
            for service in jobs.values() {
                service.describe(&mut client, commands.is_none())?;
            }
        }
        "logs" => {
            // Resolve identity and validate the service even for --tail 0.
            if tail == Some(0) {
                return Ok(None);
            }
            for (name, job) in jobs {
                if !filter.is_empty() && *name != filter {
                    continue;
                }
                if filter.is_empty() {
                    writeln!(client, "== {name} ==")?;
                }
                if tail.is_none() && job.logs.truncated {
                    writeln!(client, "[earlier output truncated]")?;
                }
                let data: Vec<_> = job.logs.raw().collect();
                let data = tail.map_or(data.as_slice(), |n| logs::last_lines(&data, n));
                client.write_all(data)?;
                if filter.is_empty() && !data.ends_with(b"\n") {
                    writeln!(client)?;
                }
            }
        }
        _ => anyhow::bail!("unknown service command"),
    }
    Ok(None)
}

fn poll(fds: &mut [libc::pollfd], wake: Instant) -> Result<bool> {
    let wait = wake.saturating_duration_since(Instant::now());
    let interval = libc::timespec {
        tv_sec: wait.as_secs() as _,
        tv_nsec: wait.subsec_nanos() as _,
    };
    // SAFETY: all watched descriptors and the interval stay live across this
    // poll.
    let result = unsafe {
        libc::ppoll(
            fds.as_mut_ptr(),
            fds.len() as _,
            &interval,
            std::ptr::null(),
        )
    };
    if result < 0 {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(e.into());
    }
    Ok(true)
}

fn run<'a>(
    base: &Path,
    key: Key<'_>,
    mut tasks: Vec<Task<'a>>,
    mut notify: Option<&mut UnixStream>,
    exit_from: Option<&str>,
    wait: Option<Duration>,
    external_leases: Vec<File>,
) -> Result<i32> {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: signal handler only toggles an atomic flag. Exec resets it.
        ensure!(
            unsafe { libc::signal(sig, terminate as *const () as libc::sighandler_t) }
                != libc::SIG_ERR,
            "failed to install signal handler"
        );
    }
    let control = Control::bind(base, key)?;
    let budget = wait.unwrap_or(Duration::from_secs(120));
    let deadline = Instant::now() + budget;
    let mut session = network::Session::start(tasks.iter_mut().map(|task| &mut task.job))?;
    let detached = notify.is_some();
    let order: Vec<_> = tasks.iter().map(|task| task.name).collect();
    // An explicit completion dependency identifies a one-shot initializer.
    // Its successful exit satisfies --wait even though it is no longer live.
    let initializers: BTreeSet<_> = tasks
        .iter()
        .flat_map(|t| t.completed.iter().copied())
        .collect();
    let mut jobs: BTreeMap<_, _> = tasks
        .into_iter()
        .map(|t| (t.name, Service::new(t)))
        .collect();
    let mut commands = Vec::<Invocation>::new();
    let mut cgroups = crate::limits::Setup::default();
    let mut shutdown = None;
    let mut fds = Vec::new();
    let result = loop {
        if STOP.swap(false, Ordering::Relaxed) {
            shutdown = Some(Shutdown::new(None, None));
            break 130;
        }
        session.check()?;
        let now = Instant::now();
        if notify.is_some() {
            ensure!(
                now < deadline,
                "project startup exceeded {} seconds",
                budget.as_secs()
            );
        }
        // The supervisor checks network helpers at least once per second.
        let mut wake = now + Duration::from_secs(1);
        // Keep independent services moving during checks and restart delays.
        for &name in &order {
            if jobs[name].due(&jobs, now)? {
                let when = (jobs[name].task.job)
                    .delegate(&mut cgroups)
                    .with_context(|| format!("starting service {name}"))?;
                if let Some(when) = when {
                    wake = wake.min(when);
                    continue;
                }
                jobs.get_mut(name)
                    .unwrap()
                    .launch(detached)
                    .with_context(|| format!("starting service {name}"))?;
            }
        }
        fds.clear();
        fds.push(libc::pollfd {
            fd: control.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        if let Some(starter) = notify.as_ref() {
            wake = wake.min(deadline);
            fds.push(libc::pollfd {
                fd: starter.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        for job in jobs.values_mut() {
            job.watch(&mut fds, &mut wake);
        }
        for command in &mut commands {
            command.watch(&mut fds, &mut wake);
        }
        if !poll(&mut fds, wake)? {
            continue;
        }
        if notify.is_some() && fds[1].revents != 0 {
            anyhow::bail!("startup client disconnected");
        }
        commands = commands
            .into_iter()
            .filter_map(|command| command.advance(&fds, &jobs))
            .collect();
        let mut exit = None;
        for (&name, job) in &mut jobs {
            let selected = Some(name) == exit_from;
            if let Some(code) = job
                .advance(&fds, detached, selected)
                .with_context(|| format!("supervising service {name}"))?
            {
                if code != 0 {
                    if notify.is_some() {
                        let tail: Vec<_> = job.logs.raw().take(2048).collect();
                        anyhow::bail!(
                            "service {name} exited with {code}: {}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                    eprintln!("bolt: {name} exited with {code}");
                    exit = Some(code);
                } else if selected && exit.is_none() {
                    exit = Some(0);
                }
            }
        }
        session.check()?;
        if let Some(code) = exit {
            // A successful --exit-code-from job stops its siblings normally.
            // Any final failure in this poll still takes the fast cleanup path.
            if code == 0 {
                shutdown = Some(Shutdown::new(None, None));
            }
            break code;
        }
        if jobs.values().all(Service::completed) {
            ensure!(notify.is_none(), "all services exited before detaching");
            break 0;
        }
        if notify.is_some() {
            ensure!(
                Instant::now() < deadline,
                "project startup exceeded {} seconds",
                budget.as_secs()
            );
            let mut ready = true;
            for (&name, job) in &jobs {
                ready &= if wait.is_none() {
                    job.started()
                } else if initializers.contains(name) {
                    job.completed()
                } else {
                    job.ready()?
                };
            }
            if ready {
                notify.take().unwrap().write_all(&[0])?;
            }
        }
        if fds[0].revents & libc::POLLIN != 0 {
            if let Ok((client, _)) = control.listener.accept() {
                if let Ok(Some((client, grace))) =
                    handle(client, Some(&mut commands), &mut jobs, detached)
                {
                    shutdown = Some(Shutdown::new(Some(client), grace));
                    break 0;
                }
            }
        }
    };
    // Acknowledge down only after workers, listeners and volume locks are gone.
    drop(commands);
    if let Some(stop) = &mut shutdown {
        stop.wait(&control, &mut jobs, detached)?;
    }
    let anonymous: Vec<_> = jobs
        .values()
        .flat_map(|service| &service.task.job.mounts)
        .filter(|mount| mount.anonymous())
        .cloned()
        .collect();
    drop(jobs);
    drop(session);
    drop(external_leases);
    crate::mounts::remove_anonymous(base, &anonymous);
    drop(control);
    if let Some(stop) = shutdown {
        stop.acknowledge();
    }
    Ok(result)
}

pub fn start(
    base: &Path,
    key: Key<'_>,
    tasks: Vec<Task<'_>>,
    detached: bool,
    exit_from: Option<&str>,
    wait: Option<Duration>,
    external_leases: Vec<File>,
) -> Result<i32> {
    crate::runtime::identity::enter(base)?;
    if !detached {
        return run(base, key, tasks, None, exit_from, None, external_leases);
    }
    let (mut parent, mut child) = UnixStream::pair()?;
    // SAFETY: same single-threaded contract as runtime::launch. The child
    // never returns through the caller and has private standard streams.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error()).context("detaching project");
    }
    if pid == 0 {
        drop(parent);
        // The parent keeps preflight leases until startup completes.
        // Each detached service opens its own leases on every launch.
        drop(external_leases);
        let result = (|| -> Result<i32> {
            let null = File::options().read(true).write(true).open("/dev/null")?;
            unsafe {
                ensure!(libc::setsid() >= 0, "creating new session");
                for fd in 0..=2 {
                    ensure!(
                        libc::dup2(null.as_raw_fd(), fd) >= 0,
                        "redirecting standard streams"
                    );
                }
            }
            drop(null);
            // A detached job must not hold its caller's files or locks open.
            // Only the startup socket and the images of its services stay.
            let images = tasks.iter().map(|task| task.image.descriptor());
            let keep: BTreeSet<_> = images.chain([child.as_raw_fd()]).collect();
            runtime::close_except(keep.into_iter().map(|fd| fd as u32))?;
            run(base, key, tasks, Some(&mut child), None, wait, Vec::new())
        })();
        let code = match result {
            Ok(code) => code,
            Err(e) => {
                let _ = write!(child, "\x01{e:#}");
                125
            }
        };
        unsafe { libc::_exit(code) }
    }
    drop(child);
    parent.set_read_timeout(Some(
        wait.unwrap_or(Duration::from_secs(120)) + Duration::from_secs(5),
    ))?;
    let mut status = [0];
    parent
        .read_exact(&mut status)
        .context("supervisor exited during startup")?;
    if status[0] != 0 {
        let mut message = String::new();
        parent.take(8192).read_to_string(&mut message)?;
        anyhow::bail!("{message}");
    }
    println!("{}", key.name.strip_prefix("run-").unwrap_or(key.name));
    Ok(0)
}
