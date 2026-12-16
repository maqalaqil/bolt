//! The container's first process, from its creation to the program.
use super::{
    config::{self, Capabilities, Config, Process, User},
    rootfs::Tree,
    sys::{c, check},
};
use crate::runtime::{capabilities, seccomp::Filter};
use anyhow::{bail, ensure, Context, Result};
use std::{
    convert::Infallible,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
};

/// The specification leaves the default open. Other runtimes use this one
/// instead of the caller's.
const UMASK: libc::mode_t = 0o022;

pub(super) struct Launch<'a> {
    pub config: &'a Config,
    pub bundle: &'a Path,
    pub rootfs: &'a Path,
    pub filter: Option<&'a Filter>,
    pub keep_keyring: bool,
}

/// Everything that execve needs, prepared while errors can be reported.
struct Program {
    path: CString,
    args: Vec<CString>,
    env: Vec<CString>,
}

/// Returns the exit status if the program cannot start. The caller ends the
/// process with it. Until the setup is complete, errors go to the process
/// that creates the container.
pub(super) fn run(launch: &Launch, mut channel: UnixStream, pipe: &File) -> i32 {
    let program = match prepare(launch, &mut channel, pipe) {
        Ok(program) => program,
        Err(error) => {
            let _ = channel.write_all(format!("\0{error:#}").as_bytes());
            return 1;
        }
    };
    if channel.write_all(&[1]).is_err() {
        return 1;
    }
    drop(channel);
    let error = match wait_and_execute(launch, program, pipe) {
        Ok(never) => match never {},
        Err(error) => error,
    };
    eprintln!("bolt: {error:#}");
    let missing = error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound);
    if missing {
        127
    } else {
        126
    }
}

fn prepare(launch: &Launch, channel: &mut UnixStream, pipe: &File) -> Result<Option<Program>> {
    let config = launch.config;
    let linux = &config.linux;
    // The ID maps are complete after this byte.
    channel
        .read_exact(&mut [0])
        .context("the creating process has ended")?;
    reset_signals()?;
    // SAFETY: integer arguments. umask has no failure mode.
    unsafe {
        check(libc::setsid()).context("creating a session")?;
        if linux.namespace("user").is_some() {
            check(libc::setresgid(0, 0, 0)).context("becoming group 0 of the container")?;
            check(libc::setresuid(0, 0, 0)).context("becoming user 0 of the container")?;
        }
        if linux.creates("cgroup") {
            check(libc::unshare(libc::CLONE_NEWCGROUP)).context("creating a cgroup namespace")?;
        }
        libc::umask(UMASK);
    }
    set_names(config)?;
    if linux.creates("network") {
        crate::network::bring_up_loopback()?;
    }
    let mut tree = Tree::open(launch.rootfs)?;
    tree.populate(config, launch.bundle)?;
    tree.protect(config)?;
    let process = config.process.as_ref();
    let accounts = tree.read("/etc/passwd");
    if let Some(process) = process {
        // These need the host's /proc. A container may not have one.
        if let Some(score) = process.oom_score_adj {
            fs::write("/proc/self/oom_score_adj", score.to_string())
                .context("setting oomScoreAdj")?;
        }
        select_profile(&process.apparmor_profile)?;
    }
    tree.pivot(&linux.rootfs_propagation)?;
    if let Some(personality) = &linux.personality {
        // SAFETY: an integer argument.
        check(unsafe { libc::personality(personality.number()?) })
            .context("setting the personality")?;
    }
    // The only descriptors of the container are its standard streams. The
    // others close when the program starts, also those of the caller.
    // SAFETY: integer arguments.
    check(unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } as i32)
    .context("closing inherited descriptors")?;
    debug_assert!(pipe.as_raw_fd() > 2);
    if !launch.keep_keyring {
        crate::runtime::seccomp::new_keyring(false)?;
    }
    process
        .map(|process| confine(launch, process, &accounts))
        .transpose()
}

fn set_names(config: &Config) -> Result<()> {
    let (host, domain) = (&config.hostname, &config.domainname);
    // SAFETY: both names are passed with their length.
    unsafe {
        if !host.is_empty() {
            check(libc::sethostname(host.as_ptr().cast(), host.len()))
                .context("setting the hostname")?;
        }
        if !domain.is_empty() {
            check(libc::setdomainname(
                domain.as_ptr().cast(),
                domain.len() as _,
            ))
            .context("setting the domainname")?;
        }
    }
    Ok(())
}

/// The program must not inherit what this process or its caller blocked or
/// ignored.
fn reset_signals() -> Result<()> {
    // SAFETY: installs default actions and an empty, initialized mask.
    unsafe {
        for signal in 1..=64 {
            // Two signals cannot change, and the C library reserves some.
            libc::signal(signal, libc::SIG_DFL);
        }
        let mut none = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        check(libc::sigprocmask(
            libc::SIG_SETMASK,
            &none,
            std::ptr::null_mut(),
        ))
        .context("resetting the signal mask")
    }
}

/// Enter an AppArmor profile together with the program.
fn select_profile(name: &str) -> Result<()> {
    if name.is_empty() || name == "unconfined" {
        return Ok(());
    }
    fs::write(
        "/proc/thread-self/attr/apparmor/exec",
        format!("exec {name}"),
    )
    .with_context(|| format!("selecting the AppArmor profile {name:?}"))
}

/// Take the limits and the identity of the program. Only the filter of a
/// process without new privileges is left for later.
fn confine(launch: &Launch, process: &Process, accounts: &[u8]) -> Result<Program> {
    for limit in &process.rlimits {
        let value = libc::rlimit {
            rlim_cur: limit.soft,
            rlim_max: limit.hard,
        };
        let kind = config::rlimit(&limit.kind)?;
        // SAFETY: the kernel reads a live, initialized structure.
        check(unsafe { libc::setrlimit(kind as _, &value) })
            .with_context(|| format!("setting {}", limit.kind))?;
    }
    share_streams(&process.user)?;
    // A directory may only be open to root, or only to the user.
    let entered = std::env::set_current_dir(&process.cwd).is_ok();
    // Other processes of a shared PID namespace must not inspect this one
    // while it still has the caller's files open. execve ends this.
    // SAFETY: integer arguments.
    check(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) })?;
    // Without new privileges a filter needs no capability, so it can wait
    // until the last moment. Others need root.
    if let Some(filter) = launch.filter.filter(|_| !process.no_new_privileges) {
        filter.load()?;
    }
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(process.user.umask.map_or(UMASK, |mask| mask as _)) };
    switch(process)?;
    if !entered {
        std::env::set_current_dir(&process.cwd)
            .with_context(|| format!("entering the directory {:?}", process.cwd))?;
    }
    let env = environment(process, accounts)?;
    Ok(Program {
        path: c(find(&process.args[0], &env)?)?,
        args: strings(&process.args)?,
        env: strings(&env)?,
    })
}

fn strings(list: &[String]) -> Result<Vec<CString>> {
    list.iter()
        .map(|text| Ok(CString::new(text.as_str())?))
        .collect()
}

/// The configured variables and, as with other runtimes, a home directory.
fn environment(process: &Process, accounts: &[u8]) -> Result<Vec<String>> {
    let mut env = process.env.clone();
    if !env.iter().any(|entry| entry.starts_with("HOME=")) {
        let user = crate::config::User::parse(&process.user.uid.to_string())?;
        let account = crate::runtime::accounts::resolve(&user, &[], accounts, &[])?;
        env.push(format!("HOME={}", account.home.to_string_lossy()));
    }
    Ok(env)
}

/// Look for the program before `create` returns, like execvp would later.
fn find(name: &str, env: &[String]) -> Result<PathBuf> {
    let runnable = |path: &Path| {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    };
    let describe = |error: io::Error| {
        anyhow::Error::new(error).context(format!("cannot run {name:?} in the container"))
    };
    if name.contains('/') {
        runnable(Path::new(name)).map_err(describe)?;
        return Ok(name.into());
    }
    let mut error = io::Error::from(io::ErrorKind::NotFound);
    let path = env
        .iter()
        .rev()
        .find_map(|entry| entry.strip_prefix("PATH="));
    for directory in path.unwrap_or_default().split(':') {
        // An empty entry means the working directory.
        let candidate = Path::new(if directory.is_empty() { "." } else { directory }).join(name);
        match runnable(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => error = e,
            Err(_) => {}
        }
    }
    Err(describe(error))
}

/// Let another user open its own streams again, for example /dev/stdout.
fn share_streams(user: &User) -> Result<()> {
    if user.uid == 0 {
        return Ok(());
    }
    use std::os::fd::AsFd;
    let (input, output, error) = (io::stdin(), io::stdout(), io::stderr());
    for stream in [input.as_fd(), output.as_fd(), error.as_fd()] {
        // A caller can leave a stream closed.
        let Ok(metadata) = stream
            .try_clone_to_owned()
            .and_then(|fd| File::from(fd).metadata())
        else {
            continue;
        };
        let stream = stream.as_raw_fd();
        // SAFETY: isatty and fchown only take a descriptor and integers.
        unsafe {
            if (metadata.file_type().is_fifo() || libc::isatty(stream) == 1)
                && libc::fchown(stream, user.uid, u32::MAX) < 0
            {
                let error = io::Error::last_os_error();
                // The owner can have no ID here. The open stream still works.
                let refused = [libc::EPERM, libc::EINVAL, libc::EROFS];
                ensure!(
                    error
                        .raw_os_error()
                        .is_some_and(|code| refused.contains(&code)),
                    "passing the streams to the user: {error}"
                );
            }
        }
    }
    Ok(())
}

fn set(names: &[String]) -> u64 {
    // Names that this version does not know were reported by the creator.
    names
        .iter()
        .filter_map(|name| capabilities::bit(name))
        .fold(0, |a, b| a | b)
}

/// Change the user and leave exactly the configured capabilities.
fn switch(process: &Process) -> Result<()> {
    let none = Capabilities::default();
    let wanted = process.capabilities.as_ref().unwrap_or(&none);
    let known = crate::runtime::known_capabilities();
    let bounding = set(&wanted.bounding) & known;
    crate::runtime::bounding(bounding)?;
    let User {
        uid,
        gid,
        additional_gids: groups,
        ..
    } = &process.user;
    // SAFETY: a single-threaded process changes its own credentials. The
    // kernel reads the live list of groups.
    unsafe {
        check(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0))?;
        let result =
            check(libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) as i32);
        // With one mapped group the kernel keeps the list as it is.
        let fixed = groups.is_empty()
            && result
                .as_ref()
                .is_err_and(|e| e.raw_os_error() == Some(libc::EPERM));
        if !fixed {
            result.context("setting additionalGids, which needs delegated group IDs")?;
        }
        check(libc::syscall(libc::SYS_setresgid, *gid, *gid, *gid) as i32)
            .with_context(|| format!("changing to group {gid}"))?;
        check(libc::syscall(libc::SYS_setresuid, *uid, *uid, *uid) as i32)
            .with_context(|| format!("changing to user {uid}"))?;
    }
    // Nobody can gain what this process no longer has.
    let permitted = set(&wanted.permitted) & known;
    let effective = set(&wanted.effective) & permitted;
    let inheritable = set(&wanted.inheritable) & known;
    crate::runtime::set_capability_sets(effective, permitted, inheritable)?;
    for bit in 0..64 {
        if set(&wanted.ambient) & permitted & inheritable & 1 << bit != 0 {
            // SAFETY: integer arguments.
            check(unsafe {
                libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE, bit, 0, 0)
            })
            .context("setting the ambient capabilities")?;
        }
    }
    if process.no_new_privileges {
        // SAFETY: integer arguments.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })
            .context("setting noNewPrivileges")?;
    }
    Ok(())
}

fn wait_and_execute(
    launch: &Launch,
    program: Option<Program>,
    mut pipe: &File,
) -> Result<Infallible> {
    pipe.read_exact(&mut [0]).context("waiting for start")?;
    let Some(program) = program else {
        bail!("the configuration has no process");
    };
    let process = launch.config.process.as_ref();
    let sealed = process.is_some_and(|process| process.no_new_privileges);
    if let Some(filter) = launch.filter.filter(|_| sealed) {
        filter.load()?;
    }
    let pointers = |list: &[CString]| -> Vec<*const libc::c_char> {
        let end = std::iter::once(std::ptr::null());
        list.iter().map(|text| text.as_ptr()).chain(end).collect()
    };
    let (args, env) = (pointers(&program.args), pointers(&program.env));
    // SAFETY: both lists end with null and point to live strings.
    unsafe { libc::execve(program.path.as_ptr(), args.as_ptr(), env.as_ptr()) };
    Err(io::Error::last_os_error()).with_context(|| format!("running {:?}", program.path))
}
