//! Find or obtain the cgroup in which this launcher may create children.
use super::systemd::{self, Scope};
use anyhow::{ensure, Context, Result};
use std::{
    env, fs, io,
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ROOT: &str = "/sys/fs/cgroup";
const LAUNCHER: &str = "launcher";
/// Every controller that some Docker option uses.
const CONTROLLERS: [&str; 5] = ["cpu", "cpuset", "io", "memory", "pids"];
/// Turned on for every container, because `docker stats` and OOM reports
/// read them. Each costs time whenever a cgroup is made or removed, so the
/// others wait until a container asks for one of their limits.
const EAGER: [&str; 2] = ["io", "memory"];
pub(super) const OVERRIDE: &str = "BOLT_CGROUP_PARENT";

pub(super) fn root() -> &'static Path {
    Path::new(ROOT)
}

/// This process's cgroup v2 path, relative to the mounted hierarchy.
pub(super) fn own_cgroup() -> Result<String> {
    cgroup_path("self")
}

/// Where the cgroup of a process is in the file system. `process` is "self"
/// or a PID.
pub(super) fn cgroup_of(process: &str) -> Result<PathBuf> {
    Ok(Path::new(ROOT).join(cgroup_path(process)?))
}

fn cgroup_path(process: &str) -> Result<String> {
    let file = format!("/proc/{process}/cgroup");
    let text = fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
    text.lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .map(str::to_owned)
        .context("this host does not use cgroup v2")
}

pub(super) fn check_filesystem(dir: &fs::File, name: &str) -> Result<()> {
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: dir holds the descriptor and stat is a writable buffer.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("checking cgroup filesystem");
    }
    // SAFETY: fstatfs returned success and initialized the buffer above.
    let stat = unsafe { stat.assume_init() };
    ensure!(
        i128::from(stat.f_type) == i128::from(libc::CGROUP2_SUPER_MAGIC),
        "{name} is not on a cgroup v2 filesystem"
    );
    Ok(())
}

/// systemd marks units whose owner may subdivide them, from version 251 on.
fn delegated(path: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut value = [0u8; 2];
    // SAFETY: both strings end in NUL and value has the given length.
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"user.delegate".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    size == 1 && value[0] == b'1' && {
        // SAFETY: a live NUL-terminated path.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    }
}

/// A cgroup with controllers for its children cannot hold processes itself.
/// Move the members into one child, then offer every available controller.
fn subdivide(path: &Path) -> Result<()> {
    let launcher = path.join(LAUNCHER);
    match fs::create_dir(&launcher) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(e).context("creating the launcher's cgroup")
        }
        _ => {}
    }
    // A member can fork while this runs, so repeat until none remain.
    for _ in 0..100 {
        let members = fs::read_to_string(path.join("cgroup.procs"))?;
        if members.trim().is_empty() {
            let offered = fs::read_to_string(path.join("cgroup.controllers"))?;
            for name in offered.split_ascii_whitespace() {
                if EAGER.contains(&name) {
                    fs::write(path.join("cgroup.subtree_control"), format!("+{name}"))
                        .with_context(|| format!("enabling the {name} controller"))?;
                }
            }
            return Ok(());
        }
        for pid in members.lines() {
            match fs::write(launcher.join("cgroup.procs"), pid) {
                // The process exited after the list was read.
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                result => result.context("moving the launcher into its own cgroup")?,
            }
        }
    }
    anyhow::bail!("processes keep appearing in {}", path.display())
}

/// The delegated cgroup that this process lives in, if there is one.
fn inherited() -> Result<Option<(PathBuf, bool)>> {
    let current = Path::new(ROOT).join(own_cgroup()?);
    if delegated(&current) {
        return Ok(Some((current, false)));
    }
    // Started by a launcher that already subdivided the cgroup.
    Ok(current
        .parent()
        .filter(|parent| current.ends_with(LAUNCHER) && delegated(parent))
        .map(|parent| (parent.to_owned(), true)))
}

enum Found {
    Ready(PathBuf),
    /// Nothing yet, but systemd can create it.
    Ask(Scope),
}

fn find() -> Result<Found> {
    if let Some(path) = env::var_os(OVERRIDE) {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "{OVERRIDE} must be absolute");
        let dir = fs::File::open(&path)
            .with_context(|| format!("opening {OVERRIDE} {}", path.display()))?;
        check_filesystem(&dir, OVERRIDE)?;
        return Ok(Found::Ready(path));
    }
    let delegated = || {
        check_filesystem(
            &fs::File::open(ROOT).context("opening /sys/fs/cgroup")?,
            ROOT,
        )?;
        Ok(match inherited()? {
            Some((parent, true)) => Found::Ready(parent),
            Some((current, false)) => {
                subdivide(&current)?;
                Found::Ready(current)
            }
            None => {
                // A process ID alone could repeat while an old unit exists.
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros();
                let unit = format!("bolt-{}-{now:x}.scope", std::process::id());
                Found::Ask(Scope::new(unit))
            }
        })
    };
    explained(delegated())
}

fn explained<T>(result: Result<T>) -> Result<T> {
    result.context("resource limits need a delegated cgroup, see docs/limits.md#set-up-a-host")
}

/// Use the unit that systemd has just moved this process into.
fn enter() -> Result<PathBuf> {
    let unit = Path::new(ROOT).join(own_cgroup()?);
    subdivide(&unit)?;
    Ok(unit)
}

static PARENT: OnceLock<PathBuf> = OnceLock::new();
/// Set once this process uses Setup, so that nothing else in it ever waits.
static SERVER: AtomicBool = AtomicBool::new(false);

/// The parent for new cgroups. The first call may move this process, and it
/// waits for systemd. A server uses Setup instead.
pub(super) fn path() -> Result<&'static Path> {
    if let Some(path) = PARENT.get() {
        return Ok(path);
    }
    ensure!(!SERVER.load(Ordering::Relaxed), "no delegated cgroup");
    let path = match find()? {
        Found::Ready(path) => path,
        Found::Ask(scope) => explained(scope.finish().and_then(|()| enter()))?,
    };
    Ok(PARENT.get_or_init(|| path))
}

/// Offers a controller that no container needed so far to all of them.
/// Returns false if it cannot be offered: a parent named by the
/// administrator stays as configured, and the host may not delegate it.
pub(super) fn enable(name: &str) -> bool {
    let Some(path) = PARENT.get() else {
        return false;
    };
    if env::var_os(OVERRIDE).is_some() || !CONTROLLERS.contains(&name) {
        return false;
    }
    fs::write(path.join("cgroup.subtree_control"), format!("+{name}")).is_ok()
}

/// Privileged containers manage cgroups below their own, and the software in
/// them expects every controller that the host delegates.
pub(super) fn enable_all() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.load(Ordering::Relaxed) && PARENT.get().is_some() {
        for name in CONTROLLERS {
            enable(name);
        }
        DONE.store(true, Ordering::Relaxed);
    }
}

pub(super) fn ready() -> bool {
    PARENT.get().is_some()
}

/// Requests that waited together all get the same answer. Anything later
/// asks systemd again.
const SHARED: Duration = Duration::from_millis(100);

/// Obtains the parent in steps, so that a server can serve everybody else
/// while systemd works, or does not answer.
#[derive(Default)]
pub(crate) struct Setup {
    scope: Option<Scope>,
    failed: Option<(Instant, String)>,
}

impl Setup {
    /// Returns when to call again, or nothing once cgroups can be created.
    pub(crate) fn advance(&mut self) -> Result<Option<Instant>> {
        if PARENT.get().is_some() {
            return Ok(None);
        }
        SERVER.store(true, Ordering::Relaxed);
        if let Some((when, reason)) = &self.failed {
            ensure!(when.elapsed() >= SHARED, "{reason}");
            self.failed = None;
        }
        let scope = match &mut self.scope {
            Some(scope) => scope,
            None => match find()? {
                Found::Ready(path) => {
                    PARENT.get_or_init(|| path);
                    return Ok(None);
                }
                Found::Ask(scope) => self.scope.insert(scope),
            },
        };
        let result = match scope.advance() {
            Ok(false) => return Ok(Some(Instant::now() + scope.pause())),
            Ok(true) => enter(),
            Err(e) => Err(e),
        };
        self.scope = None;
        match explained(result) {
            Ok(path) => {
                PARENT.get_or_init(|| path);
                Ok(None)
            }
            Err(e) => {
                self.failed = Some((Instant::now(), format!("{e:#}")));
                Err(e)
            }
        }
    }
}

/// Which controllers would be usable, without moving or creating anything.
pub(crate) fn delegation() -> Result<Vec<String>> {
    let path = match env::var_os(OVERRIDE) {
        Some(path) => PathBuf::from(path),
        None => match inherited()? {
            Some((path, _)) => path,
            None => systemd::manager_cgroup()
                .context("resource limits need a systemd user session or a delegated cgroup")?,
        },
    };
    check_filesystem(
        &fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?,
        "the delegated directory",
    )?;
    let offered = fs::read_to_string(path.join("cgroup.controllers"))?;
    Ok(offered
        .split_ascii_whitespace()
        .filter(|name| CONTROLLERS.contains(name))
        .map(str::to_owned)
        .collect())
}
