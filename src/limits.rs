//! Optional per-job cgroup v2 limits. The launcher owns the leaf until reap.
//! Never move the launcher or reconfigure the delegated parent's controllers.
use anyhow::{ensure, Context, Result};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    mem::MaybeUninit,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Default, Clone)]
pub struct Limits {
    pub memory_mb: Option<u64>,
    pub pids: Option<u64>,
    pub cpus: Option<f64>,
}

impl Limits {
    pub(crate) fn settings(&self) -> Result<Vec<(&'static str, String)>> {
        let mut settings = vec![];
        if let Some(mib) = self.memory_mb {
            ensure!(
                (1..=(i64::MAX as u64 >> 20)).contains(&mib),
                "--memory-mb must be positive and fit in a signed byte count"
            );
            settings.push(("memory.max", (mib << 20).to_string()));
        }
        if let Some(count) = self.pids {
            ensure!(
                (1..=i32::MAX as u64).contains(&count),
                "--pids-limit must be in 1..=2147483647"
            );
            settings.push(("pids.max", count.to_string()));
        }
        if let Some(cpus) = self.cpus {
            ensure!(
                (0.01..=100_000.0).contains(&cpus),
                "--cpus must be finite and in 0.01..=100000"
            );
            // Linux requires at least 1 ms of quota. Use a 100 ms period.
            let quota_us = (cpus * 100_000.0).round() as u64;
            settings.push(("cpu.max", format!("{quota_us} 100000")));
        }
        Ok(settings)
    }

    pub fn prepare(&self) -> Result<Option<Group>> {
        let settings = self.settings()?;
        if settings.is_empty() {
            return Ok(None);
        }
        let parent = env::var_os("BOLT_CGROUP_PARENT").context(
            "limits require BOLT_CGROUP_PARENT pointing to a delegated cgroup v2 directory",
        )?;
        let leaf = Leaf::create(Path::new(&parent))?;
        for (file, value) in settings {
            let path = leaf.path.join(file);
            // No O_CREAT. A missing control means the host did not delegate it.
            OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|mut f| f.write_all(value.as_bytes()))
                .with_context(|| format!("setting {file} failed, check controller delegation"))?;
            let actual = fs::read_to_string(&path).with_context(|| format!("verifying {file}"))?;
            ensure!(
                actual.trim() == value,
                "kernel did not apply requested {file}"
            );
        }
        let procs = OpenOptions::new()
            .write(true)
            .open(leaf.path.join("cgroup.procs"))
            .context("opening delegated cgroup.procs")?;
        Ok(Some(Group { procs, leaf }))
    }
}

pub struct Group {
    procs: File,
    leaf: Leaf,
}

impl Group {
    /// Pin our existing leaf for clone3(CLONE_INTO_CGROUP). An exec must
    /// consume a task slot from birth, even when pids.max is already full.
    pub(crate) fn directory(&self) -> Result<File> {
        File::open(&self.leaf.path).context("opening the running job's cgroup")
    }

    /// Only the freshly cloned child calls this. Write zero to migrate the caller.
    pub fn enter(&self) -> Result<()> {
        (&self.procs)
            .write_all(b"0\n")
            .context("joining cgroup v2 leaf, check common-ancestor cgroup.procs permissions")
    }
}

struct Leaf {
    path: PathBuf,
    // Keep the parent's fd alive for directory-relative operations on procfs.
    _parent: File,
}

impl Leaf {
    fn create(parent: &Path) -> Result<Self> {
        ensure!(parent.is_absolute(), "BOLT_CGROUP_PARENT must be absolute");
        let dir = File::open(parent)
            .with_context(|| format!("opening BOLT_CGROUP_PARENT {}", parent.display()))?;
        ensure!(dir.metadata()?.is_dir(), "expected a cgroup directory");
        let fd = dir.as_raw_fd();
        let mut stat = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: dir holds fd open and stat points to a writable statfs buffer.
        if unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error()).context("checking cgroup filesystem");
        }
        // SAFETY: fstatfs returned success and initialized the buffer above.
        let stat = unsafe { stat.assume_init() };
        ensure!(
            i128::from(stat.f_type) == i128::from(libc::CGROUP2_SUPER_MAGIC),
            "BOLT_CGROUP_PARENT is not on a cgroup v2 filesystem"
        );

        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = PathBuf::from(format!(
                "/proc/self/fd/{fd}/bolt-{}-{n}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, _parent: dir }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("creating delegated cgroup v2 leaf"),
            }
        }
        anyhow::bail!("cannot allocate a fresh cgroup name")
    }
}

impl Drop for Leaf {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir(&self.path) {
            eprintln!("bolt: failed to remove cgroup {}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_need_no_delegation() {
        assert!(Limits::default().prepare().unwrap().is_none());
    }

    #[test]
    fn controller_units() {
        let limits = Limits {
            memory_mb: Some(64),
            pids: Some(8),
            cpus: Some(0.375),
        };
        assert_eq!(
            limits.settings().unwrap(),
            vec![
                ("memory.max", "67108864".to_string()),
                ("pids.max", "8".to_string()),
                ("cpu.max", "37500 100000".to_string()),
            ]
        );
    }

    #[test]
    fn invalid_requests_fail_before_allocation() {
        for v in [0.0, -1.0, 0.009, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(Limits {
                cpus: Some(v),
                ..Default::default()
            }
            .settings()
            .is_err());
        }
        for v in [0, u64::MAX] {
            assert!(Limits {
                pids: Some(v),
                ..Default::default()
            }
            .settings()
            .is_err());
            assert!(Limits {
                memory_mb: Some(v),
                ..Default::default()
            }
            .settings()
            .is_err());
        }
        assert!(Leaf::create(Path::new(".")).is_err());
        assert!(Leaf::create(&std::env::temp_dir()).is_err());
    }
}
