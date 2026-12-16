//! The caller's side of a new container: namespaces, ID maps and records.
use super::{
    config::{Config, NAMESPACES},
    init, log, mapping,
    state::{self, Container, Record},
    sys::{self, check},
};
use crate::runtime::seccomp::Filter;
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(super) struct Options {
    pub bundle: PathBuf,
    pub pid_file: Option<PathBuf>,
    pub keep_keyring: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bundle: ".".into(),
            pid_file: None,
            keep_keyring: false,
        }
    }
}

pub(super) fn create(
    root: &Path,
    id: &str,
    options: &Options,
    log: &log::Log,
) -> Result<Container> {
    let bundle = fs::canonicalize(&options.bundle)
        .with_context(|| format!("opening the bundle {:?}", options.bundle))?;
    let path = bundle.join("config.json");
    let json = fs::read(&path).with_context(|| format!("reading {path:?}"))?;
    let config = Config::parse(&json)?;
    for warning in config.validate()? {
        log.warning(&warning);
    }
    require_user_namespace(&config)?;
    let rootfs = bundle.join(&config.root.as_ref().context("root is missing")?.path);
    let rootfs = fs::canonicalize(&rootfs)
        .ok()
        .filter(|path| path.is_dir())
        .with_context(|| format!("the root filesystem {rootfs:?} is not a directory"))?;
    let filter = match &config.linux.seccomp {
        Some(profile) if !profile.is_null() => {
            Some(Filter::from_profile(&profile.to_string()).context("reading linux.seccomp")?)
        }
        _ => None,
    };

    let mut container = Container::reserve(root, id)?;
    let launch = init::Launch {
        config: &config,
        bundle: &bundle,
        rootfs: &rootfs,
        filter: filter.as_ref(),
        keep_keyring: options.keep_keyring,
    };
    let result = spawn(&launch, &container).and_then(|process| {
        container.save(Record {
            pid: process.0,
            started: sys::started(process.0).context("the container's process has ended")?,
            bundle: bundle.clone(),
            rootfs: rootfs.clone(),
            created: sys::timestamp(SystemTime::now()),
            annotations: config.annotations.clone(),
            program: config.process.is_some(),
            private_pids: config.linux.creates("pid"),
        })?;
        if let Some(path) = &options.pid_file {
            state::replace(path, process.0.to_string().as_bytes())
                .with_context(|| format!("writing {path:?}"))?;
        }
        // From here on the process belongs to the record.
        std::mem::forget(process);
        Ok(())
    });
    if let Err(error) = result {
        container.discard();
        return Err(error);
    }
    Ok(container)
}

/// Containers are confined by a user namespace. It can be a new one or that
/// of the caller, for example below rootless Docker.
fn require_user_namespace(config: &Config) -> Result<()> {
    if config.linux.namespace("user").is_some() || !mapping::on_host() {
        return Ok(());
    }
    bail!(
        "linux.namespaces needs a user namespace, because Bolt does not run containers with the \
         identity of the host. `runc spec --rootless` writes an example"
    )
}

/// A new process that is not yet recorded ends together with its creation.
struct Process(libc::pid_t);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: an unreaped child of this process.
        unsafe { libc::kill(self.0, libc::SIGKILL) };
        let _ = sys::reap(self.0);
    }
}

fn spawn(launch: &init::Launch, container: &Container) -> Result<Process> {
    let pipe = container.pipe()?;
    let (mut ours, theirs) = UnixStream::pair()?;
    let linux = &launch.config.linux;
    // The cgroup namespace shows the cgroup in which it was created, so the
    // process creates it later by itself.
    let flags = NAMESPACES
        .iter()
        .filter(|(kind, ..)| linux.creates(kind) && *kind != "cgroup")
        .fold(0, |flags, (_, flag, _)| flags | flag);
    let joins = linux
        .namespaces
        .iter()
        .any(|ns| !ns.path.as_os_str().is_empty());
    let body = |channel: UnixStream| {
        // SAFETY: the new process runs the program or ends with _exit, so it
        // drops nothing that it shares with this one.
        unsafe { container.close_inherited_lock() };
        init::run(launch, channel, &pipe)
    };
    let process = if joins {
        // Joining would change this process as well, so a helper does it and
        // then creates the container's process as a sibling of itself.
        let opened = open_namespaces(launch.config)?;
        let (mut report, number) = UnixStream::pair()?;
        // SAFETY: the single-threaded helper never returns from this block.
        let helper = unsafe { libc::fork() };
        check(helper).context("starting a helper")?;
        if helper == 0 {
            drop((ours, report));
            let code = helper_main(&opened, flags, theirs, number, body);
            // SAFETY: ends the helper without running the caller's handlers.
            unsafe { libc::_exit(code) }
        }
        drop((theirs, number));
        let mut message = Vec::new();
        report.read_to_end(&mut message)?;
        sys::reap(helper)?;
        match message.split_first_chunk::<4>() {
            Some((pid, [])) => Process(libc::pid_t::from_ne_bytes(*pid)),
            _ => bail!(
                "{}",
                String::from_utf8_lossy(message.get(4..).unwrap_or(b"the helper ended"))
            ),
        }
    } else {
        let pid = clone(flags | libc::SIGCHLD)?;
        if pid == 0 {
            drop(ours);
            let code = body(theirs);
            // SAFETY: ends the child without running the caller's handlers.
            unsafe { libc::_exit(code) }
        }
        drop(theirs);
        Process(pid)
    };
    drop(pipe);
    if linux.creates("user") {
        mapping::install(process.0, linux)?;
    }
    ours.write_all(&[1])
        .context("the container's process has ended")?;
    let mut message = Vec::new();
    ours.read_to_end(&mut message)?;
    match message.split_first() {
        Some((1, [])) => Ok(process),
        Some((0, error)) => bail!("{}", String::from_utf8_lossy(error)),
        _ => bail!("the container's process ended during its setup"),
    }
}

/// The parent gets the new PID and the child zero, as with fork.
fn clone(flags: i32) -> Result<libc::pid_t> {
    // SAFETY: without CLONE_VM the child has its own memory, and a null
    // stack selects a copy of the current one. Both sides are single threaded.
    let pid = unsafe { libc::syscall(libc::SYS_clone, flags, 0usize, 0usize, 0usize, 0usize) };
    check(pid as i32).context("creating the namespaces")?;
    Ok(pid as libc::pid_t)
}

struct Joined {
    file: File,
    flag: i32,
    kind: String,
}

fn open_namespaces(config: &Config) -> Result<Vec<Joined>> {
    let mut joined = Vec::new();
    for (kind, flag, _) in NAMESPACES {
        let Some(ns) = config.linux.namespace(kind) else {
            continue;
        };
        if ns.path.as_os_str().is_empty() {
            continue;
        }
        let file = File::open(&ns.path).with_context(|| format!("opening the {kind} namespace"))?;
        joined.push(Joined {
            file,
            flag,
            kind: kind.into(),
        });
    }
    Ok(joined)
}

fn helper_main(
    opened: &[Joined],
    flags: i32,
    channel: UnixStream,
    mut report: UnixStream,
    body: impl FnOnce(UnixStream) -> i32,
) -> i32 {
    match join(opened).and_then(|()| clone(flags | libc::CLONE_PARENT | libc::SIGCHLD)) {
        Ok(0) => {
            drop(report);
            body(channel)
        }
        Ok(pid) => i32::from(report.write_all(&pid.to_ne_bytes()).is_err()),
        Err(error) => {
            let _ = report.write_all(format!("\0\0\0\0{error:#}").as_bytes());
            1
        }
    }
}

/// A namespace can belong to the caller's user namespace or to the one that
/// the container joins, so try the others on both sides of that step.
fn join(opened: &[Joined]) -> Result<()> {
    let enter = |ns: &Joined| {
        // SAFETY: a live descriptor. The kernel checks its type.
        check(unsafe { libc::setns(ns.file.as_raw_fd(), ns.flag) })
            .with_context(|| format!("joining the {} namespace", ns.kind))
    };
    let (users, others): (Vec<_>, Vec<_>) =
        opened.iter().partition(|ns| ns.flag == libc::CLONE_NEWUSER);
    let Some(user) = users.first() else {
        return others.into_iter().try_for_each(enter);
    };
    let later: Vec<_> = others.into_iter().filter(|ns| enter(ns).is_err()).collect();
    enter(user)?;
    later.into_iter().try_for_each(enter)
}

/// Create and start a container, forward signals to it and return its exit
/// status.
pub(super) fn foreground(
    root: &Path,
    id: &str,
    options: &Options,
    log: &log::Log,
    keep: bool,
) -> Result<i32> {
    let mut signals = Signals::block()?;
    let mut container = create(root, id, options, log)?;
    let pid = container.record.as_ref().context("missing state")?.pid;
    container.start().inspect_err(|_| container.discard())?;
    // Other commands can use the container while it runs.
    drop(container);
    let handle = sys::pidfd(pid)?;
    loop {
        let mut events = [
            sys::interest(&handle, libc::POLLIN),
            sys::interest(&signals.0, libc::POLLIN),
        ];
        sys::wait_for(&mut events, -1)?;
        if events[0].revents != 0 {
            break;
        }
        let signal = signals.next()?;
        // SAFETY: the child has not been reaped, so the PID is still its own.
        unsafe { libc::kill(pid, signal) };
    }
    let code = sys::reap(pid)?;
    if !keep {
        match Container::open(root, id) {
            // Another command was faster.
            Err(error) if state::missing(&error) => {}
            container => container?.delete()?,
        }
    }
    Ok(code)
}

/// Signals for this process, read one after the other instead of handled.
struct Signals(File);

impl Signals {
    fn block() -> Result<Self> {
        // SAFETY: the set is initialized before use, and signalfd returns a
        // new descriptor.
        unsafe {
            let mut set = std::mem::zeroed();
            libc::sigfillset(&mut set);
            for own in [
                libc::SIGCHLD,
                libc::SIGURG,
                libc::SIGSEGV,
                libc::SIGBUS,
                libc::SIGILL,
                libc::SIGFPE,
                libc::SIGABRT,
                libc::SIGTRAP,
                libc::SIGSYS,
            ] {
                libc::sigdelset(&mut set, own);
            }
            check(libc::sigprocmask(
                libc::SIG_BLOCK,
                &set,
                std::ptr::null_mut(),
            ))?;
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC);
            check(fd).context("reading signals")?;
            Ok(Self(File::from_raw_fd(fd)))
        }
    }

    fn next(&mut self) -> io::Result<i32> {
        let mut info = [0; std::mem::size_of::<libc::signalfd_siginfo>()];
        self.0.read_exact(&mut info)?;
        // The record starts with the signal number.
        Ok(i32::from_ne_bytes([info[0], info[1], info[2], info[3]]))
    }
}
