//! One fresh child per job. The optional pool parks each child before exec.
//!
//! This module assumes a single-threaded caller. The raw clone is fork-like
//! (no CLONE_VM/CLONE_FILES). Never use this launcher from a thread pool.
pub(crate) mod accounts;
pub(crate) mod capabilities;
mod exec;
pub(crate) use exec::Retry;
mod files;
mod hosts;
pub(crate) mod identity;
mod init;
mod k3s;
mod labels;
pub(crate) mod layer;
pub(crate) mod occupied;
pub(crate) mod paths;
mod privileges;
mod probe;
pub(crate) mod reaper;
mod resolver;
pub(crate) mod scratch;
pub(crate) mod seccomp;
pub(crate) mod standby;
mod terminal;
use accounts::Account;
use anyhow::{bail, Context, Result};
pub(crate) use files::{account_ids, join_files, mount_files, unmount_files};
pub(crate) use privileges::{
    bounding, drop_capabilities, known as known_capabilities, set_capability_sets, NO_ROOT,
};
use std::{
    ffi::{CStr, CString, OsString},
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, FileTypeExt, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::Command,
    ptr,
    rc::Rc,
};

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("This prototype only supports Linux x86-64 and aarch64");

#[derive(Default)]
pub struct Job {
    pub user: crate::config::User,
    pub groups: Vec<String>,
    pub privileges: capabilities::Privileges,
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
    /// Without a limit the writable layer can use half of the memory, or the
    /// store's disk on kernels before 6.6.
    pub scratch_mb: Option<u32>,
    /// Write into this directory, which outlives the container.
    pub disk: Option<Rc<scratch::Directory>>,
    pub read_only: bool,
    /// Run a small init process as PID 1, above the command.
    pub init: bool,
    pub trace: bool,
    pub limits: crate::limits::Limits,
    pub snapshot: Option<String>,
    pub mounts: Vec<crate::mounts::Mount>,
    /// Mounts that a build made for one step.
    pub prepared: Vec<crate::build::Prepared>,
    pub network: crate::network::Mode,
}

impl Job {
    /// Obtain the parent of this job's cgroup, if it uses one. Returns when to
    /// call again, or nothing once the job can start.
    pub(crate) fn delegate(
        &self,
        setup: &mut crate::limits::Setup,
    ) -> Result<Option<std::time::Instant>> {
        if self.limits.controlled() {
            return setup.advance().context(crate::limits::Refused);
        }
        if self.privileges.privileged {
            // Nobody asked for a limit, so run without a cgroup on other hosts.
            return Ok(setup.advance().unwrap_or_default());
        }
        Ok(None)
    }
}

pub(crate) fn check(rv: libc::c_int) -> io::Result<()> {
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

/// Allocators and language runtimes read the CPU topology from sysfs. It
/// shows the devices of the job's own network namespace.
fn mount_sys(flags: libc::c_ulong) -> Result<()> {
    let Err(error) = mount(c"sysfs", c"sys", c"sysfs", flags, None) else {
        return Ok(());
    };
    match error.downcast_ref::<io::Error>().map(io::Error::kind) {
        // Minimal images have no /sys. Only a private root may gain one.
        Some(io::ErrorKind::NotFound) => {
            if fs::create_dir("sys").is_ok() {
                return mount(c"sysfs", c"sys", c"sysfs", flags, None);
            }
            Ok(())
        }
        // A job with one mapped identity can share a network namespace that
        // belongs to its supervisor. The kernel reserves sysfs for the owner.
        Some(io::ErrorKind::PermissionDenied) if !identity::mapped() => Ok(()),
        _ => Err(error),
    }
}

/// Only the host's own user namespace may mount a new sysfs for its network.
fn share_sys(read_only: bool) -> Result<()> {
    if !Path::new("sys").is_dir() && fs::create_dir("sys").is_err() {
        return Ok(());
    }
    mount(c"/sys", c"sys", c"", libc::MS_BIND | libc::MS_REC, None)?;
    let mut attributes = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_NODEV | libc::MOUNT_ATTR_NOSUID | libc::MOUNT_ATTR_NOEXEC,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    if read_only {
        // This includes the mounts below, such as the account's own cgroups.
        attributes.attr_set |= libc::MOUNT_ATTR_RDONLY;
    }
    // SAFETY: a live path and an initialized structure of the stated size.
    check(unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            libc::AT_FDCWD,
            c"sys".as_ptr(),
            libc::AT_RECURSIVE,
            &attributes,
            size_of_val(&attributes),
        )
    } as i32)
    .context("protecting the host's /sys (requires Linux 5.12+)")
}

/// Give a privileged container the host's device nodes. The launching
/// account's own permissions still decide which of them can be opened.
fn share_devices(host: &Path, target: &Path) -> Result<()> {
    // Terminals and message queues belong to sessions outside the container.
    const PRIVATE: [&str; 6] = ["pts", "ptmx", "shm", "mqueue", "console", "tty"];
    for entry in fs::read_dir(host)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let path = target.join(&name);
        let private = host == Path::new("/dev") && PRIVATE.iter().any(|p| name == *p);
        if private || kind.is_symlink() || path.symlink_metadata().is_ok() {
            continue;
        }
        if kind.is_dir() {
            fs::create_dir(&path)?;
            match share_devices(&entry.path(), &path) {
                // For example a directory that only an administrator can list.
                Err(e)
                    if e.downcast_ref().map(io::Error::kind)
                        == Some(io::ErrorKind::PermissionDenied) => {}
                result => result?,
            }
        } else if kind.is_char_device() || kind.is_block_device() {
            fs::File::create(&path)?;
            mount(
                &CString::new(entry.path().as_os_str().as_bytes())?,
                &CString::new(path.as_os_str().as_bytes())?,
                c"",
                libc::MS_BIND,
                None,
            )?;
        }
    }
    Ok(())
}

fn setup_root(
    image: &Path,
    job: &Job,
    private_session: bool,
    publish: Option<&std::os::unix::net::UnixStream>,
    disk: Option<scratch::Disk>,
    own_cgroup: bool,
) -> Result<()> {
    // All subsequent mount points live inside this mount namespace. Paths in
    // overlay options are relative to the store so commas in HOME are harmless.
    let follow = job.mounts.iter().any(crate::mounts::Mount::follows_host);
    let propagation = if follow {
        libc::MS_SLAVE
    } else {
        libc::MS_PRIVATE
    };
    mount(c"none", c"/", c"", libc::MS_REC | propagation, None)?;
    let store = image
        .parent()
        .and_then(Path::parent)
        .context("invalid image path")?;
    std::env::set_current_dir(store)?;
    let sha = image.file_name().context("missing digest")?.as_bytes();
    let stacked = crate::image::layers::is_stack(image);
    if !stacked && (sha.len() != 64 || !sha.iter().all(u8::is_ascii_hexdigit)) {
        bail!("invalid image digest");
    }
    let digest = std::str::from_utf8(sha)?;
    const SAFE: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID;
    // Setuid programs and file capabilities work in the image's own tree,
    // once several identities exist. They never do on mounted host data.
    let image_flags = if identity::mapped() && !job.privileges.no_new_privileges {
        libc::MS_NODEV
    } else {
        SAFE
    };
    let nameserver = job.network.resolver();
    let mut continued = false;
    let names = job.network.hosts_file(&job.hostname);
    let tree = Path::new("images").join(digest);
    // A missing mount target needs a layer of the job's own to be created in.
    // Never create it in the shared image.
    let shared = job.read_only
        && !stacked
        && nameserver.is_none()
        && (names.is_none() || hosts::targets_exist(&tree))
        && (job.mounts.is_empty() || crate::mounts::present(&tree, &job.mounts));
    if shared {
        // A non-recursive private bind needs no tmpfs upper, work directories
        // or overlay superblock.
        let lower = CString::new(format!("images/{digest}"))?;
        mount(&lower, c"launch", c"", libc::MS_BIND, None)?;
        std::env::set_current_dir("launch")?;
    } else {
        let size = CString::new(match job.scratch_mb {
            Some(limit) => format!("size={limit}m,mode=700"),
            None => "mode=700".to_owned(),
        })?;
        mount(c"tmpfs", c"launch", c"tmpfs", SAFE, Some(&size))?;
        fs::create_dir("launch/root")?;
        let layer = disk.map_or("launch", |disk| disk.path);
        if disk.is_none() {
            for name in ["launch/upper", "launch/work"] {
                fs::create_dir(name)?;
            }
        }
        continued = job
            .restart_layer
            .as_ref()
            .map(layer::Layer::restore)
            .transpose()?
            .unwrap_or(false);
        if !continued {
            let lowers = if stacked {
                crate::image::layers::lowers(&tree)?
            } else {
                Vec::new()
            };
            // Another server may have started this container before.
            let used = || Path::new(&format!("{layer}/work/work")).exists();
            let made = disk.is_none_or(|disk| disk.made);
            continued = disk.is_some() && made && !job.mounts.is_empty() && used();
            prepare_layer(lowers.first().unwrap_or(&tree), layer, made)?;
            let overlay = CString::new(format!(
                "lowerdir=images/{digest},upperdir={layer}/upper,workdir={layer}/work,userxattr"
            ))?;
            let attach = |options: &CStr| {
                let target = c"launch/root";
                mount(c"overlay", target, c"overlay", image_flags, Some(options))
            };
            // Nobody reads a disposable layer after the job. Do not wait for
            // the disk at exit. Kernels before 5.10 lack this option.
            let disposable = disk.is_some() && job.restart_layer.is_none();
            if stacked {
                // A build syncs its layers itself, after the last step.
                let extra = if job.disk.is_some() { "volatile" } else { "" };
                let writable = Some((Path::new(layer), extra));
                let target = Path::new("launch/root");
                crate::image::layers::mount(&lowers, writable, target, image_flags)?;
            } else {
                let fast = [overlay.as_bytes(), b",volatile"].concat();
                if !disposable || attach(&CString::new(fast)?).is_err() {
                    attach(&overlay)?;
                }
            }
        }
        if let Some(channel) = publish {
            layer::publish_root(channel, c"launch/root")?;
        }
        // The job's own overlay can supply a missing resolver mount point
        // even for a read-only image. Never create it in the shared lower.
        if let Some(contents) = &nameserver {
            resolver::install(contents, &job.mounts)
                .context("installing private /etc/resolv.conf")?;
        }
        if names.is_some() && job.read_only {
            hosts::prepare(Path::new("launch/root"))?;
        }
        std::env::set_current_dir("launch/root")?;
    }
    if !shared && !job.mounts.is_empty() {
        crate::mounts::install(store, &job.mounts, !continued)?;
    }
    if job.read_only {
        mount(
            c"none",
            c".",
            c"",
            libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | image_flags,
            None,
        )?;
    }
    if shared && !job.mounts.is_empty() {
        crate::mounts::install(store, &job.mounts, true)?;
    }
    // Privileged containers may change settings of their own namespaces.
    let kernel_flags = if job.privileges.privileged {
        0
    } else {
        libc::MS_RDONLY
    };
    let unconfined = job.privileges.privileged || job.privileges.paths_unconfined;
    paths::mount_proc(unconfined)?;
    if job.network.on_host() {
        share_sys(!job.privileges.privileged)?;
    } else {
        mount_sys(SAFE | libc::MS_NOEXEC | kernel_flags)?;
        if own_cgroup && Path::new("sys/fs/cgroup").exists() {
            // Language runtimes size their heaps and pools from this. A privileged
            // container may divide it further, as systemd and Kubernetes do.
            let flags = SAFE | libc::MS_NOEXEC | kernel_flags;
            mount(c"cgroup2", c"sys/fs/cgroup", c"cgroup2", flags, None)?;
            if job.k3s_node() {
                k3s::delegate(Path::new("sys/fs/cgroup"))?;
            }
        }
    }
    mount(
        c"tmpfs",
        c"dev",
        c"tmpfs",
        SAFE | libc::MS_NOEXEC,
        Some(c"size=64m,mode=755"),
    )?;
    fs::create_dir("dev/shm")?;
    fs::set_permissions("dev/shm", fs::Permissions::from_mode(0o1777))?;
    // A snapshot contains only files of the image and the job.
    if let Some(names) = names.filter(|_| job.snapshot.is_none()) {
        hosts::install(job, &names)?;
    }
    // /dev/tty resolves to the calling process's controlling terminal. Only
    // expose it in sessions that cannot inherit the launcher's terminal. An
    // exec can allocate its own PTY even when PID 1 only has pipes.
    let devices = ["null", "zero", "random", "urandom", "full"];
    let tty = (private_session && Path::new("/dev/tty").exists()).then_some("tty");
    for name in devices.into_iter().chain(tty) {
        let host = CString::new(format!("/dev/{name}"))?;
        let target = &host.as_c_str()[1..];
        // An empty regular file is enough for a mount point. mknod avoids
        // opening and closing it on every launch.
        // SAFETY: target is a live, NUL-terminated suffix of the host path.
        check(unsafe { libc::mknod(target.as_ptr(), libc::S_IFREG | 0o666, 0) })?;
        mount(&host, target, c"", libc::MS_BIND, None)?;
    }
    if !unconfined {
        paths::mask()?;
    }
    if job.privileges.privileged {
        share_devices(Path::new("/dev"), Path::new("dev"))?;
    }
    if let Some(size) = job.limits.shm {
        let options = CString::new(format!("size={size},mode=1777"))?;
        let flags = SAFE | libc::MS_NOEXEC;
        mount(c"tmpfs", c"dev/shm", c"tmpfs", flags, Some(&options))?;
    }
    for (link, target) in [
        ("dev/fd", "/proc/self/fd"),
        ("dev/stdin", "/proc/self/fd/0"),
        ("dev/stdout", "/proc/self/fd/1"),
        ("dev/stderr", "/proc/self/fd/2"),
    ] {
        symlink(target, link)?;
    }
    for mount in &job.prepared {
        mount.attach()?;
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

fn close_unrelated(gate: Option<&crate::pool::Gate>, archive: Option<&fs::File>) -> Result<()> {
    let archive = archive.into_iter().map(|f| f.as_raw_fd() as u32);
    close_except(archive.chain(gate.into_iter().flat_map(crate::pool::Gate::descriptors)))
}

/// Keep standard I/O and the supplied descriptors in ascending order.
pub(crate) fn close_except(keep: impl IntoIterator<Item = u32>) -> Result<()> {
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

/// The name of this machine.
pub(crate) fn hostname() -> Result<String> {
    let name = fs::read_to_string("/proc/sys/kernel/hostname")?;
    Ok(name.trim().to_owned())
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
    (image, disk): (&Path, Option<scratch::Disk>),
    (uid, gid, link): (u32, u32, Option<crate::network::Link>),
    (account, io): (Option<Account>, JobIo),
    start: std::time::Instant,
    gate: Option<crate::pool::Gate>,
    group: Option<&crate::limits::Group>,
) -> Result<i32> {
    let private_session = matches!(io, JobIo::Captured(..));
    let mut publish = None;
    if !private_session && seccomp::shares_terminal() {
        Capture::start_session()?;
    }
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
    die_with_parent()?;
    // Files created by the job must not depend on the launcher's own mask.
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(0o022) };
    set_hostname(&job.hostname)?;
    job.network.set_domain()?;
    if !identity::mapped() && job.network.lender()?.is_none() {
        map_identity(uid, gid)?;
    }
    job.network.configure_api_loopback()?;
    if let Some(link) = link {
        link.configure()?;
    }
    // A shared loopback already has this. Offline root jobs need no extra
    // work, because root may use low ports and can drop to another user.
    let own = job.network.shared().is_none();
    if own && (job.network.owns_namespace() || !job.user.is_root()) {
        crate::network::allow_low_ports()?;
    }
    if let Some(group) = group.filter(|g| g.private_view()) {
        group.settle()?;
    }
    if job.trace {
        eprintln!("bolt: namespace and id setup {:?}", start.elapsed());
    }
    if let (Some(layer), Some(disk)) = (&job.restart_layer, disk) {
        if !layer.saved() {
            std::env::set_current_dir(store(image)?)?;
            // The owner hears of a wait when it begins and when it gets long.
            let mut first = true;
            occupied::settle(
                disk.path,
                || {
                    let publish = publish.iter().map(|channel| channel.as_raw_fd() as u32);
                    let gate = gate.iter().flat_map(crate::pool::Gate::descriptors);
                    let mut keep: Vec<_> = publish.chain(gate).collect();
                    keep.sort_unstable();
                    close_except(keep)
                },
                |report| {
                    let news = std::mem::take(&mut first) || report;
                    if let Some(gate) = gate.as_ref().filter(|_| news) {
                        gate.waiting();
                    }
                    true
                },
            )?;
        }
    }
    setup_root(
        image,
        job,
        private_session,
        publish.as_ref(),
        disk,
        group.is_some_and(crate::limits::Group::private_view),
    )?;
    drop(publish);
    run_payload(job, account, archive, start, gate, private_session)
}

fn run_payload(
    job: &Job,
    account: Option<Account>,
    archive: Option<fs::File>,
    start: std::time::Instant,
    mut gate: Option<crate::pool::Gate>,
    own_streams: bool,
) -> Result<i32> {
    let account = match account {
        Some(account) => account,
        None => accounts::lookup(&job.user, &job.groups)?,
    };
    if own_streams {
        privileges::own_streams(&account)?;
    }
    let terminal = !own_streams && seccomp::shares_terminal();
    let mut filter = Some(seccomp::Filter::new(&job.privileges, terminal)?);
    let mut init = None;
    if let Some(out) = archive {
        // Snapshot jobs use PID 1 to supervise the payload and archive the
        // merged filesystem only after *all* processes have exited. No host
        // directories or writable archive descriptors are given to the payload.
        close_unrelated(None, Some(&out))?;
        privileges::confine(None, &job.privileges, filter.take().as_ref())?;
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
        die_with_parent()?;
    } else {
        close_unrelated(gate.as_ref(), None)?;
        // A snapshot already has a PID 1 of its own above the command.
        init = job.init.then(init::Program::prepare).transpose()?;
    }
    for limit in &job.limits.ulimits {
        limit.apply()?;
    }
    privileges::confine(Some(&account), &job.privileges, filter.as_ref())?;
    std::env::set_current_dir(&job.cwd).context("set working directory")?;
    if job.trace {
        eprintln!("bolt: pre-exec {:?}", start.elapsed());
    }
    let mut command = process_for(job, &account, &job.args[0]);
    command.args(&job.args[1..]);
    if let Some(init) = init {
        init.start()?;
    }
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

fn process_for(job: &Job, account: &Account, program: &std::ffi::OsStr) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("HOME", &account.home)
        .env("HOSTNAME", &job.hostname)
        .envs(job.env.iter().map(|(k, v)| (k, v)));
    command
}

/// Find the store that owns a resolved image directory.
fn store(image: &Path) -> Result<&Path> {
    image
        .parent()
        .and_then(Path::parent)
        .context("invalid image directory")
}

pub fn run(image: &crate::image::Resolved, mut job: Job) -> Result<i32> {
    identity::enter(store(&image.root)?)?;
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
    let launched = terminal::Private::allocate().and_then(|terminal| match terminal {
        Some(terminal) => {
            if !job.env.iter().any(|(key, _)| key == "TERM") {
                job.env.push(("TERM".into(), "xterm".into()));
            }
            terminal.run(&image.root, &job, &mut session)
        }
        None => {
            let mut process = spawn(&image.root, &job)?;
            let code = session.wait(&mut process)?;
            Ok((process, code))
        }
    });
    let (mut process, code) = match launched {
        Ok(result) => result,
        Err(error) => {
            crate::mounts::remove_anonymous(store(&image.root)?, &job.mounts);
            return Err(error);
        }
    };
    if !job.mounts.is_empty() {
        // No container is left that could use them again.
        drop(process.take_volume_leases());
        crate::mounts::remove_anonymous(store(&image.root)?, &job.mounts);
    }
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
fn clone_job(
    flags: i32,
    monitored: bool,
    group: Option<&crate::limits::Group>,
) -> (libc::pid_t, Option<OwnedFd>) {
    if monitored || group.is_some() {
        let mut fd = -1i32;
        // SAFETY: zero selects the caller's stack for a fork-like clone
        // without CLONE_VM. The kernel writes pidfd only in the parent.
        let mut args: libc::clone_args = unsafe { std::mem::zeroed() };
        args.flags = (flags | libc::CLONE_PIDFD) as u64;
        args.exit_signal = libc::SIGCHLD as u64;
        args.pidfd = std::ptr::addr_of_mut!(fd) as u64;
        if let Some(group) = group {
            // Born in its cgroup, the job needs no slow migration.
            args.flags |= crate::limits::CLONE_INTO_CGROUP;
            args.cgroup = group.descriptor() as u64;
        }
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
        if group.is_some_and(|g| !g.private_view()) {
            return (pid, None);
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

/// Start a foreground job without copying the launcher's page tables. The
/// launcher sleeps until the job execs or exits, so both can use one memory.
/// The job gets a stack of its own.
fn clone_waiting(flags: i32, job: impl FnOnce() -> i32) -> Result<libc::pid_t> {
    // Setup needs far less. Untouched pages are never allocated.
    const STACK: usize = 8 << 20;
    extern "C" fn enter<F: FnOnce() -> i32>(job: *mut libc::c_void) -> i32 {
        // SAFETY: the pointer below, used once while the launcher sleeps.
        let job = unsafe { ptr::read(job.cast::<F>()) };
        let code = job();
        // SAFETY: never run the launcher's exit handlers in the job.
        unsafe { libc::_exit(code) }
    }
    fn entry<F: FnOnce() -> i32>(_: &F) -> extern "C" fn(*mut libc::c_void) -> i32 {
        enter::<F>
    }
    // SAFETY: a fresh private mapping with a guard page below the stack. The
    // job owns the closure from here on, so the launcher never drops it.
    unsafe {
        let stack = libc::mmap(
            ptr::null_mut(),
            STACK,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_STACK | libc::MAP_NORESERVE,
            -1,
            0,
        );
        if stack == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("allocating a setup stack");
        }
        check(libc::mprotect(stack, 64 << 10, libc::PROT_NONE))?;
        let mut job = std::mem::ManuallyDrop::new(job);
        let pid = libc::clone(
            entry(&*job),
            stack.byte_add(STACK),
            flags | libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD,
            ptr::from_mut(&mut job).cast(),
        );
        let error = io::Error::last_os_error();
        libc::munmap(stack, STACK);
        if pid < 0 {
            return Err(error)
                .context("clone Linux namespaces (enable unprivileged user namespaces)");
        }
        Ok(pid)
    }
}

const PRIVATE_NAMESPACES: i32 =
    libc::CLONE_NEWPID | libc::CLONE_NEWNS | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;

/// Make a writable layer for the image whose top is `top`, or give the root
/// of an existing one the image's mode if the container never used it. `made`
/// means that its folders exist. Nobody may have the layer mounted.
fn prepare_layer(top: &Path, layer: &str, made: bool) -> Result<()> {
    // The merged root directory takes its attributes from the upper.
    let mode = fs::metadata(top)?.mode() & 0o777;
    // Restarting keeps changes that the container made to it.
    let used = || Path::new(&format!("{layer}/work/work")).exists();
    if !made {
        scratch::make(layer, mode).context("preparing the writable layer")?;
    } else {
        // A copy that was cut off left its mark.
        clear_volatile(layer)?;
        if mode != 0o755 && !used() {
            fs::set_permissions(format!("{layer}/upper"), fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// A volatile overlay marks its work directory, and the kernel refuses to
/// mount the layer again until the mark is gone. Remove it once the layer is
/// unmounted. As in Docker, written files reach the disk with the kernel's own
/// writeback.
pub(crate) fn clear_volatile(layer: &str) -> Result<()> {
    match fs::remove_dir_all(format!("{layer}/work/work/incompat")) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).context("clearing the mark of a volatile mount")
        }
        _ => Ok(()),
    }
}

/// A restarted container continues with the layer it already has.
fn writable_layer(image: &Path, job: &Job) -> Result<Option<Rc<scratch::Directory>>> {
    // A build brings its own folder.
    if job.disk.is_some() {
        return Ok(job.disk.clone());
    }
    let store = store(image)?;
    let Some(layer) = &job.restart_layer else {
        return Ok(scratch::Directory::prepare(store, job)?.map(Rc::new));
    };
    if layer.used() {
        return Ok(layer.held());
    }
    // An explicit size limit needs memory, which alone enforces it.
    if job.scratch_mb.is_some() {
        return Ok(None);
    }
    let directory = Rc::new(scratch::Directory::retained(store));
    layer.hold(Some(directory.clone()));
    Ok(Some(directory))
}

/// Several Linux users need delegated IDs. A root-only job runs without them.
/// Return root's account if this job is certain to see the image's own files.
fn prepare_identity(image: &Path, job: &Job) -> Result<Option<Account>> {
    let root_only = job.user.is_root() && job.groups.is_empty();
    if !identity::mapped() {
        if !root_only {
            identity::require()?;
        }
        return Ok(None);
    }
    if crate::image::layers::is_stack(image) {
        for layer in crate::image::layers::lowers(image)? {
            let key = layer.file_name().and_then(std::ffi::OsStr::to_str);
            let key = key.context("invalid layer name")?;
            crate::image::claim_owners(store(image)?, key, root_only)?;
        }
        return Ok(None);
    }
    let digest = image.file_name().and_then(std::ffi::OsStr::to_str);
    let root = crate::image::claim_owners(
        store(image)?,
        digest.context("invalid image digest")?,
        root_only,
    )?;
    let fresh = job.mounts.is_empty() && job.restart_layer.as_ref().is_none_or(|l| !l.used());
    Ok(root.filter(|_| fresh && root_only && job.user.parts().1.is_none()))
}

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
        crate::mounts::hold_volumes(store(image)?, &job.mounts)?
    };
    let mut group = match job.limits.prepare().context(crate::limits::Refused)? {
        // Without a limit, run without a cgroup on hosts that offer none.
        group if job.privileges.privileged => crate::limits::Group::privileged(group),
        None if monitored => crate::limits::spare::take(),
        group => group,
    };
    let start = std::time::Instant::now();
    let account = prepare_identity(image, job)?;
    let scratch = writable_layer(image, job)?;
    let disk = scratch.as_ref().and_then(|directory| directory.relative());
    let lender = job.network.lender()?;
    // Only the other container's user namespace has authority over its network.
    let user = match lender {
        Some(_) => 0,
        None => identity::namespace_flag(),
    };
    let flags = user | PRIVATE_NAMESPACES | job.network.clone_flags()?;
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let owner = lender.or(job.network.bridge_owner());
    let mut link = job.network.link()?;
    // An init process keeps running, so it cannot borrow the launcher's memory.
    if matches!(io, JobIo::Inherited)
        && !monitored
        && !job.init
        && group.is_none()
        && gate.is_none()
        && owner.is_none()
        && link.is_none()
    {
        let pid = clone_waiting(flags, || {
            let identity = (uid, gid, None);
            child(
                job,
                (image, disk),
                identity,
                (account, io),
                start,
                None,
                None,
            )
            .unwrap_or_else(|e| {
                eprintln!("bolt: {e:#}");
                125
            })
        })?;
        if identity::mapped() {
            // Changing to another user marked the shared memory as private.
            // The job has its own memory now, so restore the launcher's flag.
            // SAFETY: documented integer arguments.
            check(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) })?;
        }
        job.network.activate()?;
        return Ok(Child {
            exec_group: false,
            pid,
            handle: None,
            code: None,
            start,
            group,
            volumes,
            scratch,
            out_of_memory: false,
        });
    }
    let (pid, handle) = if let Some(owner) = owner {
        (
            exec::bridge_child(
                owner,
                flags,
                group.as_ref().map(crate::limits::Group::descriptor),
                &mut link,
            )?,
            None,
        )
    } else {
        let mut cloned = clone_job(flags, monitored, group.as_ref());
        if cloned.0 < 0 && group.as_ref().is_some_and(|g| !g.private_view()) {
            // Nobody asked for this cgroup, so it must not prevent the start.
            group = None;
            cloned = clone_job(flags, monitored, None);
        }
        cloned
    };
    // The nested child maps the bridge owner's namespace-local identity.
    let (uid, gid) = if owner.is_some() { (0, 0) } else { (uid, gid) };
    if pid < 0 {
        return Err(io::Error::last_os_error())
            .context("clone Linux namespaces (enable unprivileged user namespaces)");
    }
    if pid == 0 {
        let code = child(
            job,
            (image, disk),
            (uid, gid, link),
            (account, io),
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
        scratch,
        out_of_memory: false,
    };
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
    scratch: Option<Rc<scratch::Directory>>,
    out_of_memory: bool,
}
impl Child {
    pub(crate) fn group(&self) -> Option<&crate::limits::Group> {
        self.group.as_ref()
    }

    /// The container was moved into this cgroup after its start.
    pub(crate) fn set_group(&mut self, group: crate::limits::Group) {
        self.group = Some(group);
    }

    /// The kernel killed part of this finished job at its memory limit.
    pub(crate) fn out_of_memory(&self) -> bool {
        self.out_of_memory
    }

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
        if let Some(group) = self.group.take() {
            self.out_of_memory = group.out_of_memory();
            group.release();
        }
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

    /// Ask the namespace's PID 1 to act. Its supervisor owns any deadline
    /// and keeps draining both output streams while waiting.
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
        self.kill()?;
        self.wait()
    }

    fn kill(&mut self) -> Result<()> {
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
        Ok(())
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if self.code.is_some() {
            return;
        }
        if !reaper::enabled() {
            let _ = self.stop();
        } else if matches!(self.stop_within(reaper::PATIENCE), Ok(None)) {
            let child = Child {
                exec_group: self.exec_group,
                handle: None,
                pid: self.pid,
                code: None,
                group: self.group.take(),
                volumes: std::mem::take(&mut self.volumes),
                start: self.start,
                scratch: self.scratch.take(),
                out_of_memory: false,
            };
            reaper::adopt(child, None);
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
            scratch: None,
            out_of_memory: false,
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
