//! Find or obtain the cgroup in which this launcher may create children.
use super::systemd;
use anyhow::{ensure, Context, Result};
use std::{
    env, fs, io,
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

const ROOT: &str = "/sys/fs/cgroup";
const LAUNCHER: &str = "launcher";
/// Every controller that some Docker option uses.
const CONTROLLERS: [&str; 5] = ["cpu", "cpuset", "io", "memory", "pids"];
pub(super) const OVERRIDE: &str = "BOLT_CGROUP_PARENT";

/// This process's cgroup v2 path, relative to the mounted hierarchy.
pub(super) fn own_cgroup() -> Result<String> {
    let text = fs::read_to_string("/proc/self/cgroup").context("reading /proc/self/cgroup")?;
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
                if CONTROLLERS.contains(&name) {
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

fn obtain() -> Result<PathBuf> {
    check_filesystem(
        &fs::File::open(ROOT).context("opening /sys/fs/cgroup")?,
        ROOT,
    )?;
    let unit = match inherited()? {
        Some((parent, true)) => return Ok(parent),
        Some((current, false)) => current,
        None => {
            // A process ID alone could repeat while an old unit still exists.
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            systemd::delegate(&format!("bolt-{}-{now:x}.scope", std::process::id()))?;
            Path::new(ROOT).join(own_cgroup()?)
        }
    };
    subdivide(&unit)?;
    Ok(unit)
}

/// The parent for new cgroups. The first call may move this process.
pub(super) fn path() -> Result<&'static Path> {
    static PARENT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = PARENT.get() {
        return Ok(path);
    }
    let path = match env::var_os(OVERRIDE) {
        Some(path) => {
            let path = PathBuf::from(path);
            ensure!(path.is_absolute(), "{OVERRIDE} must be absolute");
            let dir = fs::File::open(&path)
                .with_context(|| format!("opening {OVERRIDE} {}", path.display()))?;
            check_filesystem(&dir, OVERRIDE)?;
            path
        }
        None => obtain()
            .context("resource limits need a delegated cgroup, see docs/limits.md#set-up-a-host")?,
    };
    Ok(PARENT.get_or_init(|| path))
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
