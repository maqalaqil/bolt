//! One local, single-threaded supervisor per project. Control uses a private
//! Unix socket, never a PID read from disk. Services do not survive teardown.
use crate::{api::logs::Logs, network, runtime};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, FileTypeExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub struct Task<'a> {
    pub name: &'a str,
    pub image: PathBuf,
    pub job: runtime::Job,
    pub completed: Vec<&'a str>,
    pub started: Vec<&'a str>,
}

pub fn project_key(file: &Path) -> String {
    format!(
        "compose-{:.20}",
        format!("{:x}", Sha256::digest(file.as_os_str().as_bytes()))
    )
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

// UnixListener::bind starts listening before returning. Set the creation
// mask up front so even the first successful connection sees mode 0600.
// Both callers are dedicated single-threaded launchers. Restore their mask
// before any service, helper or API job can inherit it.
pub(crate) fn private_listener(path: &Path) -> Result<(UnixListener, fs::Metadata)> {
    // SAFETY: no concurrent filesystem or thread creation in this process.
    let previous = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(path);
    unsafe {
        libc::umask(previous);
    }
    let listener = listener.context("binding Unix socket (path must be unused)")?;
    let bound = fs::symlink_metadata(path)?;
    ensure!(
        bound.file_type().is_socket() && bound.mode() & 0o777 == 0o600,
        "expected a private control socket"
    );
    Ok((listener, bound))
}

struct Control {
    endpoint: Endpoint,
    listener: UnixListener,
    bound: fs::Metadata,
}
impl Control {
    fn bind(base: &Path, key: &str) -> Result<Self> {
        let endpoint = Endpoint::open(base, key, true)?;
        // SAFETY: retain the directory and its exclusive lease until shutdown.
        if unsafe { libc::flock(endpoint.dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error()).context("project is already running");
        }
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

pub fn list(base: &Path) -> Result<i32> {
    let dir = base.join("services");
    println!("NAME\tPID\tSTATUS");
    if !dir.try_exists()? {
        return Ok(0);
    }
    let mut keys = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Ok(key) = entry.file_name().into_string() {
            if key.starts_with("run-") && entry.file_type()?.is_dir() {
                keys.push(key);
            }
        }
    }
    keys.sort();
    for key in keys {
        if let Err(e) = request(base, &key, "list", None) {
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
    Ok(0)
}

pub(crate) fn connect(base: &Path, key: &str) -> Result<UnixStream> {
    let endpoint = Endpoint::open(base, key, false)?;
    UnixStream::connect(&endpoint.path).context("project is not running")
}

pub fn request(base: &Path, key: &str, action: &str, service: Option<&str>) -> Result<i32> {
    let mut client = connect(base, key)?;
    let timeout = Some(Duration::from_secs(10));
    client.set_read_timeout(timeout)?;
    client.set_write_timeout(timeout)?;
    write!(client, "{action} {}", service.unwrap_or(""))?;
    client.shutdown(std::net::Shutdown::Write)?;
    let mut status = [0];
    client.read_exact(&mut status)?;
    if status[0] != 0 {
        let mut message = String::new();
        client.take(4096).read_to_string(&mut message)?;
        anyhow::bail!("{message}")
    }
    io::copy(&mut client, &mut io::stdout())?;
    Ok(0)
}

pub(crate) struct Startup {
    pub(crate) ack: File,
    pub(crate) ready: bool,
}
impl Startup {
    pub(crate) fn executed(&mut self) -> Result<bool> {
        let mut byte = [0];
        loop {
            match self.ack.read(&mut byte) {
                Ok(0) => {
                    ensure!(self.ready, "service exited during setup");
                    return Ok(true);
                }
                Ok(_) if byte[0] == b'R' && !self.ready => self.ready = true,
                Ok(_) => anyhow::bail!("service could not execute its command"),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

struct Running {
    job: runtime::Job,
    pidfd: Option<OwnedFd>,
    startup: Option<Startup>,
    child: runtime::Child,
    logs: Logs,
    code: Option<i32>,
}

impl Running {
    // A foreground job retains its real exit code (including 126/127) on
    // startup failure. Only a successful exec can satisfy a dependency or
    // authorize another process to join the namespaces.
    fn check_startup(&mut self, detached: bool) -> Result<bool> {
        let Some(startup) = &mut self.startup else {
            return Ok(false);
        };
        match startup.executed() {
            Ok(false) => Ok(false),
            Ok(true) => {
                self.startup = None;
                Ok(true)
            }
            Err(e) if detached => Err(e),
            Err(_) => {
                self.startup = None;
                Ok(false)
            }
        }
    }
}

// Exec commands have independent process handles and output streams. Only
// the final exit byte travels over the control channel. Keep monitoring the
// service and responding to stop/ps while a command or its consumer stalls.
struct Invocation {
    child: runtime::Child,
    pidfd: Option<OwnedFd>,
    client: UnixStream,
    slot: usize,
}

impl Invocation {
    fn watch(&mut self, fds: &mut Vec<libc::pollfd>) {
        self.slot = fds.len();
        for fd in std::iter::once(self.client.as_raw_fd())
            .chain(self.pidfd.iter().map(AsRawFd::as_raw_fd))
        {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
    }

    fn pending(&mut self, fds: &[libc::pollfd]) -> bool {
        // The peer sends nothing after its request. A disconnect cancels
        // just this command via Child::drop. Never kill by a recorded PID.
        if fds[self.slot].revents != 0 {
            return false;
        }
        let code = match self.child.try_wait() {
            Ok(None) => return true,
            Ok(Some(code)) => code,
            Err(_) => 125,
        };
        let _ = self.client.write_all(&[code as u8]);
        false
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
    commands: &mut Vec<Invocation>,
    jobs: &BTreeMap<&str, Running>,
    started: &BTreeSet<&str>,
    detached: bool,
) -> Result<Option<UnixStream>> {
    let timeout = Some(Duration::from_millis(250));
    client.set_write_timeout(timeout)?;
    let command = control_header(&mut client)?;
    let (action, filter) = command.split_once(' ').context("invalid command")?;
    if action == "exec" {
        let Some(target) = jobs
            .get(filter)
            .filter(|j| j.code.is_none() && started.contains(filter))
        else {
            client.write_all(b"\x01no running service with this name")?;
            return Ok(None);
        };
        if commands.len() >= 32 {
            client.write_all(b"\x01too many simultaneous exec commands")?;
            return Ok(None);
        }
        client.set_read_timeout(timeout)?;
        client.write_all(&[0])?;
        let (options, stdio) = crate::exec::receive(&mut client)?;
        client.set_nonblocking(true)?;
        match target.child.spawn_exec(&target.job, &options, stdio) {
            Ok(mut child) => commands.push(Invocation {
                pidfd: child.pidfd().ok(),
                child,
                client,
                slot: 0,
            }),
            Err(e) => {
                // A launcher diagnostic follows 125 only for setup failures.
                // A program that itself returns 125 sends just the status.
                let mut reply = vec![125];
                let _ = write!(reply, "{e:#}");
                let _ = client.write_all(&reply);
            }
        }
        return Ok(None);
    }
    if action == "down" {
        return Ok(Some(client));
    }
    if action == "logs" && !detached {
        client.write_all(b"\x01logs are available only for detached services")?;
        return Ok(None);
    }
    if !filter.is_empty() && !jobs.contains_key(filter) {
        client.write_all(b"\x01unknown or pending service")?;
        return Ok(None);
    }
    client.write_all(&[0])?;
    match action {
        "ps" | "list" => {
            if action == "ps" {
                writeln!(client, "SERVICE\tPID\tSTATUS")?;
            }
            for (name, job) in jobs {
                if job.startup.is_some() {
                    writeln!(client, "{name}\t-\tstarting")?;
                    continue;
                }
                match job.code {
                    None => writeln!(client, "{name}\t{}\trunning", job.child.pid())?,
                    Some(code) => writeln!(client, "{name}\t-\texited ({code})")?,
                }
            }
        }
        "logs" => {
            for (name, job) in jobs {
                if !filter.is_empty() && *name != filter {
                    continue;
                }
                if filter.is_empty() {
                    writeln!(client, "== {name} ==")?;
                }
                if job.logs.truncated {
                    writeln!(client, "[earlier output truncated]")?;
                }
                let data: Vec<_> = job.logs.raw().collect();
                client.write_all(&data)?;
                if filter.is_empty() && !data.ends_with(b"\n") {
                    writeln!(client)?;
                }
            }
        }
        _ => anyhow::bail!("unknown service command"),
    }
    Ok(None)
}

fn run<'a>(
    base: &Path,
    key: &str,
    mut tasks: Vec<Task<'a>>,
    mut notify: Option<&mut UnixStream>,
    exit_from: Option<&str>,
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
    let mut session = network::Session::start(tasks.iter_mut().map(|task| &mut task.job.network))?;
    let detached = notify.is_some();
    let mut jobs: BTreeMap<&'a str, Running> = BTreeMap::new();
    let mut commands = Vec::<Invocation>::new();
    let mut completed = BTreeSet::new();
    let mut pending: Vec<_> = tasks.into_iter().map(Some).collect();
    let mut remaining = pending.len();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut started = BTreeSet::new();
    let mut shutdown = None;
    let mut fds = Vec::new();
    let mut announced = false;
    let result = loop {
        if STOP.load(Ordering::Relaxed) {
            break 130;
        }
        session.check()?;
        // Keep independent work moving even if an earlier service is still
        // waiting for its one-shot migration to complete.
        if detached && !announced {
            ensure!(
                Instant::now() < deadline,
                "project startup exceeded 120 seconds"
            );
        }
        if remaining > 0 {
            for slot in &mut pending {
                let Some(task) = slot.as_ref() else { continue };
                if !task.completed.iter().all(|n| completed.contains(n))
                    || !task.started.iter().all(|n| started.contains(n))
                {
                    continue;
                }
                let task = slot.take().unwrap();
                remaining -= 1;
                let mut logs = Logs::default();
                // Never expose a process for exec until it has pivoted to
                // its private root and successfully exec'd its first program.
                let (gate, ack) = crate::pool::Gate::immediate()?;
                let startup = Some(Startup { ack, ready: false });
                let mut child = if detached {
                    logs.spawn_gated(&task.image, &task.job, Some(gate))?
                } else {
                    eprintln!("bolt: starting {}", task.name);
                    runtime::spawn_gated(&task.image, &task.job, Some(gate), true)?
                };
                jobs.insert(
                    task.name,
                    Running {
                        job: task.job,
                        pidfd: child.pidfd().ok(),
                        child,
                        logs,
                        code: None,
                        startup,
                    },
                );
            }
        }
        fds.clear();
        fds.push(libc::pollfd {
            fd: control.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        if let Some(starter) = notify.as_ref() {
            fds.push(libc::pollfd {
                fd: starter.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        for job in jobs.values_mut() {
            job.logs.watch(&mut fds);
            if let Some(pidfd) = &job.pidfd {
                fds.push(libc::pollfd {
                    fd: pidfd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            if let Some(startup) = &job.startup {
                fds.push(libc::pollfd {
                    fd: startup.ack.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
        }
        for command in &mut commands {
            command.watch(&mut fds);
        }
        let timeout = if commands.iter().any(|c| c.pidfd.is_none())
            || jobs.values().any(|j| j.code.is_none() && j.pidfd.is_none())
        {
            50
        } else {
            1000
        };
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        if notify.is_some() && fds[1].revents != 0 {
            anyhow::bail!("startup client disconnected");
        }
        commands.retain_mut(|command| command.pending(&fds));
        let mut exit = None;
        for (&name, job) in &mut jobs {
            if job.code.is_some() {
                continue;
            }
            job.logs.drain(Some(&fds));
            let status = job.child.try_wait()?;
            if job
                .check_startup(detached)
                .with_context(|| format!("starting service {name}"))?
            {
                started.insert(name);
            }
            if let Some(code) = status {
                // The parent's wait guarantees that the final ack is now
                // readable, even for an executable that exits immediately.
                ensure!(job.startup.is_none(), "incomplete startup for {name}");
                job.pidfd = None;
                job.code = Some(code);
                job.logs.drain(None);
                completed.insert(name);
                if code != 0 {
                    if !announced && detached {
                        let tail: Vec<_> = job.logs.raw().take(2048).collect();
                        anyhow::bail!(
                            "service {name} exited with {code}: {}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                    eprintln!("bolt: {name} exited with {code}");
                    exit = Some(code);
                } else if Some(name) == exit_from && exit.is_none() {
                    exit = Some(0);
                }
            }
        }
        session.check()?;
        if let Some(code) = exit {
            break code;
        }
        if jobs.len() == completed.len() && remaining == 0 {
            ensure!(
                announced || !detached,
                "all services exited before detaching"
            );
            break 0;
        }
        if remaining == 0 && started.len() == jobs.len() && !announced {
            if let Some(ready) = notify.take() {
                ready.write_all(&[0])?;
            }
            announced = true;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            if let Ok((client, _)) = control.listener.accept() {
                if let Ok(Some(client)) = handle(client, &mut commands, &jobs, &started, detached) {
                    shutdown = Some(client);
                    break 0;
                }
            }
        }
    };
    // Acknowledge down only after workers, listeners and volume locks are gone.
    drop(commands);
    drop(jobs);
    drop(session);
    drop(control);
    if let Some(mut client) = shutdown {
        let _ = client.write_all(&[0]);
    }
    Ok(result)
}

pub fn start(
    base: &Path,
    key: &str,
    tasks: Vec<Task<'_>>,
    detached: bool,
    exit_from: Option<&str>,
) -> Result<i32> {
    if !detached {
        return run(base, key, tasks, None, exit_from);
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
            // Only the startup socket is live in this branch above stderr.
            let fd = child.as_raw_fd() as u32;
            ensure!(fd >= 3, "expected open standard descriptors");
            unsafe {
                if fd > 3 {
                    ensure!(
                        libc::syscall(libc::SYS_close_range, 3u32, fd - 1, 0u32) == 0,
                        "closing inherited descriptors"
                    );
                }
                ensure!(
                    libc::syscall(libc::SYS_close_range, fd + 1, u32::MAX, 0u32) == 0,
                    "closing inherited descriptors"
                );
            }
            run(base, key, tasks, Some(&mut child), None)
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
    parent.set_read_timeout(Some(Duration::from_secs(125)))?;
    let mut status = [0];
    parent
        .read_exact(&mut status)
        .context("supervisor exited during startup")?;
    if status[0] != 0 {
        let mut message = String::new();
        parent.take(8192).read_to_string(&mut message)?;
        anyhow::bail!("{message}");
    }
    println!("{}", key.strip_prefix("run-").unwrap_or(key));
    Ok(0)
}
