//! One fresh child per job. The optional pool parks each child before exec.
//!
//! This module assumes a single-threaded caller. The raw clone is fork-like
//! (no CLONE_VM/CLONE_FILES). Never use this launcher from a thread pool.
mod exec;
pub(crate) mod identity;
mod layer;
mod probe;
mod resolver;
pub(crate) mod standby;
use anyhow::{bail, Context, Result};
use std::{
    ffi::{CStr, CString, OsString},
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::{ffi::OsStrExt, fs::symlink, process::CommandExt},
    path::Path,
    process::Command,
    ptr,
};

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("This prototype only supports Linux x86-64 and aarch64");

pub struct Job {
    pub user: crate::config::User,
    pub restart_layer: Option<layer::Layer>,
    pub args: Vec<OsString>,
    // None inherits the image entrypoint. Some([]) clears it. After
    // resolution the effective prefix is also present at the start of args.
    pub entrypoint: Option<Vec<OsString>>,
    // An omitted command can inherit CMD unless the caller cleared it.
    pub clear_cmd: bool,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: OsString,
    pub hostname: String,
    pub scratch_mb: u32,
    pub read_only: bool,
    pub trace: bool,
    pub limits: crate::limits::Limits,
    pub snapshot: Option<String>,
    pub mounts: Vec<crate::mounts::Mount>,
    pub network: crate::network::Mode,
}

fn check(rv: libc::c_int) -> io::Result<()> {
    if rv == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn mount(
    src: &CStr,
    dst: &CStr,
    kind: &CStr,
    flags: libc::c_ulong,
    data: Option<&CStr>,
) -> Result<()> {
    // SAFETY: all strings remain live and NUL-terminated for mount(2).
    check(unsafe {
        libc::mount(
            src.as_ptr(),
            dst.as_ptr(),
            kind.as_ptr(),
            flags,
            data.map_or(ptr::null(), |s| s.as_ptr().cast()),
        )
    })
    .with_context(|| format!("mount {kind:?} at {dst:?}"))
}

fn setup_root(
    image: &Path,
    job: &Job,
    private_session: bool,
    publish: Option<&std::os::unix::net::UnixStream>,
) -> Result<()> {
    // All subsequent mount points live inside this mount namespace. Paths in
    // overlay options are relative to the store so commas in HOME are harmless.
    mount(c"none", c"/", c"", libc::MS_REC | libc::MS_PRIVATE, None)?;
    let store = image
        .parent()
        .and_then(Path::parent)
        .context("invalid image path")?;
    std::env::set_current_dir(store)?;
    let sha = image.file_name().context("missing digest")?.as_bytes();
    if sha.len() != 64 || !sha.iter().all(u8::is_ascii_hexdigit) {
        bail!("invalid image digest");
    }
    let digest = std::str::from_utf8(sha)?;
    const SAFE: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID;
    let nameserver = job.network.resolver();
    if job.read_only && nameserver.is_none() && job.user.is_root() {
        // A non-recursive private bind needs no tmpfs upper, work directories
        // or overlay superblock.
        let lower = CString::new(format!("images/{digest}"))?;
        mount(&lower, c"launch", c"", libc::MS_BIND, None)?;
        std::env::set_current_dir("launch")?;
    } else {
        let size = CString::new(format!("size={}m,mode=700", job.scratch_mb))?;
        mount(c"tmpfs", c"launch", c"tmpfs", SAFE, Some(&size))?;
        for name in ["launch/upper", "launch/work", "launch/root"] {
            fs::create_dir(name)?;
        }
        let restored = job
            .restart_layer
            .as_ref()
            .map(layer::Layer::restore)
            .transpose()?
            .unwrap_or(false);
        if !restored {
            let overlay = CString::new(format!(
                "lowerdir=images/{digest},upperdir=launch/upper,workdir=launch/work,userxattr"
            ))?;
            mount(c"overlay", c"launch/root", c"overlay", SAFE, Some(&overlay))?;
            if !job.user.is_root() {
                crate::image::restore_owners(store, digest, Path::new("launch/root"))?;
            }
        }
        if let Some(channel) = publish {
            layer::publish_root(channel, c"launch/root")?;
        }
        // The job's own overlay can supply a missing resolver mount point
        // even for a read-only image. Never create it in the shared lower.
        if let Some(address) = nameserver {
            resolver::install(address, &job.mounts)
                .context("installing private /etc/resolv.conf")?;
        }
        std::env::set_current_dir("launch/root")?;
    }
    if job.read_only {
        mount(
            c"none",
            c".",
            c"",
            libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | SAFE,
            None,
        )?;
    }
    if !job.mounts.is_empty() {
        crate::mounts::install(store, &job.mounts, job.read_only)?;
    }
    mount(
        c"proc",
        c"proc",
        c"proc",
        SAFE | libc::MS_NOEXEC | libc::MS_RDONLY,
        None,
    )?;
    mount(
        c"tmpfs",
        c"dev",
        c"tmpfs",
        SAFE | libc::MS_NOEXEC,
        Some(c"size=4m,mode=755"),
    )?;
    // /dev/tty resolves to the calling process's controlling terminal. Only
    // expose it in sessions that cannot inherit the launcher's terminal. An
    // exec can allocate its own PTY even when PID 1 only has pipes.
    let devices = ["null", "zero", "random", "urandom", "full"];
    let tty = (private_session && Path::new("/dev/tty").exists()).then_some("tty");
    for name in devices.into_iter().chain(tty) {
        let target = format!("dev/{name}");
        fs::File::create(&target)?;
        mount(
            &CString::new(format!("/{target}"))?,
            &CString::new(target)?,
            c"",
            libc::MS_BIND,
            None,
        )?;
    }
    for (link, target) in [
        ("dev/fd", "/proc/self/fd"),
        ("dev/stdin", "/proc/self/fd/0"),
        ("dev/stdout", "/proc/self/fd/1"),
        ("dev/stderr", "/proc/self/fd/2"),
    ] {
        symlink(target, link)?;
    }
    // SAFETY: Linux pivot_root(".", ".") places the old mount over the
    // new root. Detach it immediately, then reset cwd. No host chroot fallback.
    unsafe {
        check(libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) as i32)
            .context("pivot_root")?;
        check(libc::umount2(c".".as_ptr(), libc::MNT_DETACH)).context("detach old root")?;
        check(libc::chdir(c"/".as_ptr()))?;
    }
    Ok(())
}

pub(crate) fn drop_capabilities() -> Result<()> {
    restrict_identity(&crate::config::User::default())
}

fn restrict_identity(user: &crate::config::User) -> Result<()> {
    // Linux capabilities v3. Clear effective, permitted, inheritable, bounding
    // and ambient sets. SECURE_NOROOT + lock stops UID zero regaining them.
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    struct Caps {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header {
        version: 0x20080522,
        pid: 0,
    };
    let empty = [
        Caps {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
        Caps {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    // SAFETY: documented integer arguments to prctl; capset reads header + 2 words per set.
    unsafe {
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
        check(libc::prctl(libc::PR_SET_SECUREBITS, 3, 0, 0, 0))?;
        for cap in 0..64 {
            if let Err(e) = check(libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0)) {
                if e.raw_os_error() == Some(libc::EINVAL) {
                    break;
                }
                return Err(e.into());
            }
        }
        identity::switch(user)?;
        check(libc::syscall(libc::SYS_capset, &header, empty.as_ptr()) as i32)?;
    }
    Ok(())
}

fn restrict(gate: Option<&crate::pool::Gate>, archive: Option<&fs::File>, job: &Job) -> Result<()> {
    restrict_identity(&job.user)?;
    let archive = archive.into_iter().map(|f| f.as_raw_fd() as u32);
    close_except(archive.chain(gate.into_iter().flat_map(crate::pool::Gate::descriptors)))
}

/// Keep standard I/O and the supplied descriptors in ascending order.
fn close_except(keep: impl IntoIterator<Item = u32>) -> Result<()> {
    // SAFETY: the cloned child has a private file descriptor table.
    unsafe {
        let mut first = 3u32;
        for fd in keep {
            anyhow::ensure!(fd >= first, "invalid launch descriptor");
            if first < fd {
                check(libc::syscall(libc::SYS_close_range, first, fd - 1, 0u32) as i32)
                    .context("close inherited descriptors")?;
            }
            first = fd + 1;
        }
        check(libc::syscall(libc::SYS_close_range, first, u32::MAX, 0u32) as i32)
            .context("close inherited descriptors")?;
    }
    Ok(())
}

fn die_with_parent() -> io::Result<()> {
    // SAFETY: process-local setting in the disposable child.
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) })
}

fn set_hostname(name: &str) -> io::Result<()> {
    // SAFETY: in our own UTS namespace. The hostname is passed by length.
    check(unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) })
}

fn map_identity(uid: u32, gid: u32) -> Result<()> {
    fs::write("/proc/self/uid_map", format!("0 {uid} 1\n")).context("map caller uid")?;
    fs::write("/proc/self/setgroups", "deny\n").context("deny setgroups")?;
    fs::write("/proc/self/gid_map", format!("0 {gid} 1\n")).context("map caller gid")?;
    Ok(())
}

fn child(
    job: &Job,
    image: &Path,
    identity: (u32, u32, Option<crate::network::Link>),
    io: JobIo,
    start: std::time::Instant,
    gate: Option<crate::pool::Gate>,
    group: Option<&crate::limits::Group>,
) -> Result<i32> {
    let private_session = matches!(io, JobIo::Captured(..));
    let mut publish = None;
    let archive = match io {
        JobIo::Inherited => None,
        JobIo::Snapshot(file) => Some(file),
        JobIo::Captured(capture, channel) => {
            publish = channel;
            Capture::start_session()?;
            capture.install()?;
            None
        }
    };
    let (uid, gid, link) = identity;
    die_with_parent()?;
    set_hostname(&job.hostname)?;
    if job.user.is_root() {
        map_identity(uid, gid)?;
    }
    job.network.configure_api_loopback()?;
    if let Some(link) = link {
        link.configure()?;
    }
    if let Some(group) = group {
        group.enter()?;
    }
    if job.trace {
        eprintln!("bolt: namespace and id setup {:?}", start.elapsed());
    }
    setup_root(image, job, private_session, publish.as_ref())?;
    drop(publish);
    run_payload(job, archive, start, gate)
}

fn run_payload(
    job: &Job,
    archive: Option<fs::File>,
    start: std::time::Instant,
    mut gate: Option<crate::pool::Gate>,
) -> Result<i32> {
    if let Some(out) = archive {
        // Snapshot jobs use PID 1 to supervise the payload and archive the
        // merged filesystem only after *all* processes have exited. No host
        // directories or writable archive descriptors are given to the payload.
        restrict(None, Some(&out), job)?;
        unsafe {
            check(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0))?;
        }
        // SAFETY: this is still the single-threaded launch path.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error().into());
        }
        if pid > 0 {
            let mut code = None;
            let mut status = 0;
            loop {
                // SAFETY: PID 1 reaps only its own children in its PID namespace.
                let got = unsafe { libc::waitpid(-1, &mut status, 0) };
                if got < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if e.raw_os_error() == Some(libc::ECHILD) {
                        break;
                    }
                    return Err(e.into());
                }
                if got == pid {
                    code = Some(if libc::WIFEXITED(status) {
                        libc::WEXITSTATUS(status)
                    } else {
                        128 + libc::WTERMSIG(status)
                    });
                }
            }
            let code = code.context("snapshot payload status lost")?;
            if code == 0 {
                crate::snapshot::archive(out)?;
            }
            return Ok(code);
        }
        drop(out);
    } else {
        restrict(gate.as_ref(), None, job)?;
    }
    std::env::set_current_dir(&job.cwd).context("set working directory")?;
    if job.trace {
        eprintln!("bolt: pre-exec {:?}", start.elapsed());
    }
    let mut command = process_for(job, &job.args[0]);
    command.args(&job.args[1..]);
    if let Some(gate) = &mut gate {
        gate.park()?;
    }
    let e = command.exec();
    if let Some(gate) = &mut gate {
        gate.failed();
    }
    eprintln!("bolt: exec {:?}: {e}", job.args[0]);
    Ok(if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

fn process_for(job: &Job, program: &std::ffi::OsStr) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("HOME", if job.user.is_root() { "/root" } else { "/" })
        .env("HOSTNAME", &job.hostname)
        .envs(job.env.iter().map(|(k, v)| (k, v)));
    command
}

pub fn run(image: &crate::image::Resolved, mut job: Job) -> Result<i32> {
    let mut session = if job.network.enabled() {
        let announce = job.network.needs_assignment();
        let session = crate::network::Session::start([&mut job])?;
        if announce {
            eprint!("{}", job.network.published(None)?);
        }
        session
    } else {
        crate::network::Session::default()
    };
    if let Some(tag) = job.snapshot.as_deref() {
        return crate::snapshot::save(image, &job, tag, &mut session);
    }
    let mut process = spawn(&image.root, &job)?;
    let code = session.wait(&mut process)?;
    if job.trace {
        eprintln!("bolt: reaped {:?}", process.start.elapsed());
    }
    Ok(code)
}

pub fn spawn(image: &Path, job: &Job) -> Result<Child> {
    launch(image, job, None, JobIo::Inherited, false)
}

pub fn spawn_gated(
    image: &Path,
    job: &Job,
    gate: Option<crate::pool::Gate>,
    monitored: bool,
) -> Result<Child> {
    launch(image, job, gate, JobIo::Inherited, monitored)
}
pub fn spawn_snapshot(image: &Path, job: &Job, out: fs::File) -> Result<Child> {
    launch(image, job, None, JobIo::Snapshot(out), false)
}

enum JobIo {
    Inherited,
    Snapshot(fs::File),
    Captured(Capture, Option<std::os::unix::net::UnixStream>),
}

/// Only daemon-created pipes or the slave of a fresh private terminal.
pub(crate) struct Capture {
    pub(crate) stdin: Option<OwnedFd>,
    pub(crate) stdout: OwnedFd,
    pub(crate) stderr: OwnedFd,
    pub(crate) tty: bool,
}

impl Capture {
    fn start_session() -> Result<()> {
        // SAFETY: leave the parent session before exposing /dev/tty to a job.
        check(unsafe { libc::setsid() }).context("creating job session")
    }

    fn install(self) -> Result<()> {
        // SAFETY: the cloned child owns its descriptor table and session.
        unsafe {
            if let Some(stdin) = self.stdin {
                check(libc::dup2(stdin.as_raw_fd(), 0))?;
            }
            check(libc::dup2(self.stdout.as_raw_fd(), 1))?;
            check(libc::dup2(self.stderr.as_raw_fd(), 2))?;
            if self.tty {
                check(libc::ioctl(0, libc::TIOCSCTTY as _, 0)).context("attaching job terminal")?;
            }
        }
        Ok(())
    }
}

pub fn spawn_captured(
    image: &Path,
    job: &Job,
    capture: Capture,
    gate: Option<crate::pool::Gate>,
) -> Result<Child> {
    anyhow::ensure!(
        (!capture.tty || capture.stdin.is_some())
            && capture.stdin.as_ref().is_none_or(|fd| fd.as_raw_fd() >= 3)
            && capture.stdout.as_raw_fd() >= 3
            && capture.stderr.as_raw_fd() >= 3,
        "invalid capture descriptors"
    );
    let publish = job
        .restart_layer
        .as_ref()
        .map(layer::Layer::begin)
        .transpose()?;
    launch(image, job, gate, JobIo::Captured(capture, publish), true).inspect_err(|_| {
        if let Some(layer) = &job.restart_layer {
            layer.cancel();
        }
    })
}

/// Atomically obtain the process handle for poll-based schedulers. Serial
/// jobs use the original fork-like clone and never allocate a pidfd.
fn clone_job(flags: i32, monitored: bool) -> (libc::pid_t, Option<OwnedFd>) {
    if monitored {
        let mut fd = -1i32;
        // SAFETY: zero selects the caller's stack for a fork-like clone
        // without CLONE_VM. The kernel writes pidfd only in the parent.
        let mut args: libc::clone_args = unsafe { std::mem::zeroed() };
        args.flags = (flags | libc::CLONE_PIDFD) as u64;
        args.exit_signal = libc::SIGCHLD as u64;
        args.pidfd = std::ptr::addr_of_mut!(fd) as u64;
        let pid = unsafe {
            libc::syscall(libc::SYS_clone3, &args, std::mem::size_of_val(&args)) as libc::pid_t
        };
        if pid >= 0 {
            let handle = if pid > 0 && fd >= 0 {
                // SAFETY: CLONE_PIDFD returned a new owned CLOEXEC fd.
                Some(unsafe { OwnedFd::from_raw_fd(fd) })
            } else {
                None
            };
            return (pid, handle);
        }
        // Older kernels and some host policies expose only clone. Preserve
        // exactly the same namespaces. Don't retry allocation/limit errors.
        if !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOSYS | libc::EPERM)
        ) {
            return (pid, None);
        }
    }
    // SAFETY: x86_64/aarch64 only, private memory, no stack or TLS override.
    let pid = unsafe {
        libc::syscall(
            libc::SYS_clone,
            flags | libc::SIGCHLD,
            0usize,
            0usize,
            0usize,
            0usize,
        ) as libc::pid_t
    };
    (pid, None)
}

const PRIVATE_NAMESPACES: i32 = libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUTS;

fn launch(
    image: &Path,
    job: &Job,
    gate: Option<crate::pool::Gate>,
    io: JobIo,
    monitored: bool,
) -> Result<Child> {
    anyhow::ensure!(
        !job.args.is_empty() && !job.cwd.is_empty(),
        "unresolved job"
    );
    let volumes = if job.mounts.is_empty() {
        Vec::new()
    } else {
        anyhow::ensure!(
            !matches!(io, JobIo::Snapshot(_)),
            "mounts cannot be included in snapshots"
        );
        let store = image
            .parent()
            .and_then(Path::parent)
            .context("invalid image directory")?;
        crate::mounts::hold_volumes(store, &job.mounts)?
    };
    let group = job.limits.prepare()?;
    let start = std::time::Instant::now();
    let flags = PRIVATE_NAMESPACES | job.network.clone_flags()?;
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let owner = job.network.bridge_owner();
    anyhow::ensure!(
        job.user.is_root() || !matches!(io, JobIo::Snapshot(_)),
        "non-root filesystem snapshots are unsupported"
    );
    let mapping = if job.user.is_root() || owner.is_some() {
        None
    } else {
        Some(identity::Mapping::prepare(
            uid,
            gid,
            job.network.mapped_parent,
        )?)
    };
    let mut link = job.network.link()?;
    let (pid, handle) = if let Some(owner) = owner {
        anyhow::ensure!(
            job.user.is_root() || job.network.supports_mapped_user(),
            "internal bridge lacks subordinate ID mappings"
        );
        (
            exec::bridge_child(owner, flags, &mut link, !job.user.is_root())?,
            None,
        )
    } else {
        clone_job(flags, monitored)
    };
    // The nested child maps the bridge owner's namespace-local identity.
    let (uid, gid) = if owner.is_some() { (0, 0) } else { (uid, gid) };
    if pid < 0 {
        return Err(io::Error::last_os_error())
            .context("clone Linux namespaces (enable unprivileged user namespaces)");
    }
    if pid == 0 {
        if let Some(mapping) = mapping {
            if let Err(error) = mapping.wait() {
                eprintln!("bolt: {error:#}");
                // SAFETY: exit this uninitialized clone without unwinding.
                unsafe { libc::_exit(125) }
            }
        }
        let code = child(
            job,
            image,
            (uid, gid, link),
            io,
            start,
            gate,
            group.as_ref(),
        )
        .unwrap_or_else(|e| {
            eprintln!("bolt: {e:#}");
            125
        });
        // SAFETY: child must never return through the parent's Rust stack.
        unsafe { libc::_exit(code) }
    }
    let child = Child {
        exec_group: false,
        pid,
        handle,
        code: None,
        start,
        group,
        volumes,
    };
    if let Some(mapping) = mapping {
        mapping.install(pid)?;
    }
    if let Some(link) = link {
        // On failure Child::drop terminates and reaps the waiting child.
        link.attach(pid)?;
    }
    job.network.activate()?;
    Ok(child)
}

/// An unreaped child owns its PID until the one launcher thread calls waitpid.
pub struct Child {
    exec_group: bool,
    handle: Option<OwnedFd>,
    pid: libc::pid_t,
    code: Option<i32>,
    group: Option<crate::limits::Group>,
    volumes: Vec<fs::File>,
    start: std::time::Instant,
}
impl Child {
    pub fn pid(&self) -> libc::pid_t {
        self.pid
    }
    /// Transfer this attempt's leases to the supervisor so a volume stays
    /// protected during restart backoff, including the gap between children.
    pub(crate) fn take_volume_leases(&mut self) -> Vec<fs::File> {
        std::mem::take(&mut self.volumes)
    }

    /// A pollable handle for the single-threaded API and pool schedulers.
    /// The unreaped child still owns its PID, even if it has already exited.
    pub fn pidfd(&mut self) -> Result<OwnedFd> {
        anyhow::ensure!(self.code.is_none(), "child already reaped");
        if let Some(fd) = self.handle.take() {
            return Ok(fd);
        }
        // SAFETY: pidfd_open returns a new, close-on-exec file descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0u32) } as i32;
        check(fd).context("opening child pidfd")?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn reap(&mut self, flags: i32) -> Result<Option<i32>> {
        if self.code.is_some() {
            return Ok(self.code);
        }
        let mut status = 0;
        loop {
            // SAFETY: exact child PID returned above, valid status slot.
            let got = unsafe { libc::waitpid(self.pid, &mut status, flags) };
            if got == 0 {
                return Ok(None);
            }
            if got == self.pid {
                break;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e.into());
            }
        }
        drop(self.group.take());
        self.volumes.clear();
        self.code = Some(if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            128 + libc::WTERMSIG(status)
        });
        Ok(self.code)
    }

    pub fn wait(&mut self) -> Result<i32> {
        self.reap(0)?.context("child did not exit")
    }
    pub fn try_wait(&mut self) -> Result<Option<i32>> {
        self.reap(libc::WNOHANG)
    }

    /// Ask the namespace's PID 1 to flush state. Its supervisor owns the
    /// deadline and keeps draining both output streams while waiting.
    pub(crate) fn terminate(&self) -> Result<()> {
        self.signal(libc::SIGTERM)
    }

    pub(crate) fn signal(&self, signal: i32) -> Result<()> {
        anyhow::ensure!(
            !self.exec_group && self.code.is_none() && self.pid > 1,
            "expected an unreaped service"
        );
        // SAFETY: the single-threaded launcher owns this unreaped child,
        // so its PID cannot be reused between the check and the signal.
        if let Err(e) = check(unsafe { libc::kill(self.pid, signal) }) {
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e).context("signalling service");
            }
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<i32> {
        if self.code.is_none() && self.exec_group {
            // The unreaped leader pins its PID and hence the process group.
            // Kill the leader first to cover cancellation before setsid and
            // then terminate the rest of its session's initial group. No
            // unrelated group can have this ID while the PID is reserved.
            anyhow::ensure!(self.pid > 1, "invalid exec PID");
            for target in [self.pid, -self.pid] {
                // SAFETY: the sole waiter has not yet reaped this child.
                if let Err(e) = check(unsafe { libc::kill(target, libc::SIGKILL) }) {
                    if e.raw_os_error() != Some(libc::ESRCH) {
                        return Err(e.into());
                    }
                }
            }
        } else if self.try_wait()?.is_none() {
            // SAFETY: this PID still belongs to our unreaped child.
            check(unsafe { libc::kill(self.pid, libc::SIGKILL) })?;
        }
        self.wait()
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if self.code.is_none() {
            let _ = self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::ExitStatusExt,
        process::Stdio,
        time::{Duration, Instant},
    };

    #[test]
    fn probe_completion_cleans_the_group_and_preserves_the_leader_status() {
        // Keep the leader alive until the second process has joined its
        // group. Both are direct children so this test can reap them both.
        let leader = Command::new("/bin/sh")
            .args(["-c", "read line; exit 17"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = leader.id() as libc::pid_t;
        let mut probe = Child {
            exec_group: true,
            handle: None,
            pid,
            code: None,
            group: None,
            volumes: Vec::new(),
            start: Instant::now(),
        };
        let mut member = Command::new("/bin/sleep")
            .arg("5")
            .process_group(pid)
            .spawn()
            .unwrap();
        assert_eq!(probe.try_wait().unwrap(), None);
        drop(leader); // Close stdin. The runtime owns the wait on this PID.
        probe::finish(&mut probe, Instant::now() + Duration::from_secs(3)).unwrap();
        assert_eq!(probe.wait().unwrap(), 17);
        assert_eq!(member.wait().unwrap().signal(), Some(libc::SIGKILL));
    }
}
