//! Optional per-job resource limits. A cgroup v2 leaf holds the job from its
//! first instruction until the launcher reaps it. A command without limits
//! never touches any of this.
mod freezer;
mod kills;
mod maker;
mod members;
mod options;
mod parent;
pub(crate) mod spare;
mod systemd;
mod ulimit;
pub(crate) use freezer::Freezer;
pub(crate) use members::{tree, Adoption, Stat};
pub(crate) use options::{option, parse_host, HOST_FIELDS};
pub(crate) use parent::{delegation, Setup};
pub(crate) use ulimit::Ulimit;

use anyhow::{ensure, Context, Result};
use std::{
    cell::Cell,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const DEFAULT_PERIOD: u64 = 100_000;
/// The musl libc bindings do not provide this 64-bit Linux flag.
pub(crate) const CLONE_INTO_CGROUP: u64 = 1 << 33;
/// Below this the kernel kills most programs before they can start.
const MIN_MEMORY: u64 = 1 << 20;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Limits {
    /// Bytes of memory.
    pub memory: Option<u64>,
    /// Bytes of memory and swap together, or -1 for unlimited swap.
    pub memory_swap: Option<i64>,
    /// Bytes that the kernel tries not to reclaim.
    pub reservation: Option<u64>,
    pub pids: Option<u64>,
    /// Microseconds of CPU time per period.
    pub cpu_quota: Option<u64>,
    pub cpu_period: Option<u64>,
    /// Docker's relative weight, 1024 by default.
    pub cpu_shares: Option<u64>,
    pub cpuset_cpus: Option<String>,
    pub cpuset_mems: Option<String>,
    pub ulimits: Vec<Ulimit>,
    /// Bytes for a separate /dev/shm.
    pub shm: Option<u64>,
}

/// Marks an error that the user can fix, so that the API can pass it on.
#[derive(Debug)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot apply the resource limits")
    }
}

pub(crate) struct Setting {
    pub(crate) file: &'static str,
    pub(crate) value: String,
    /// A default that older kernels or hosts without swap may lack.
    optional: bool,
}

/// Convert Docker's 2..=262144 shares to a weight of 1..=10000, with 1024
/// shares at the default weight of 100, like runc.
fn weight(shares: u64) -> u64 {
    let log = (shares.clamp(2, 262_144) as f64).log2();
    let exponent = (log * log + 125.0 * log) / 612.0 - 7.0 / 34.0;
    (10f64.powf(exponent).ceil() as u64).clamp(1, 10_000)
}

fn interval(range: &str) -> Option<(u32, u32)> {
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let number = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };
    let (a, b) = (number(first)?, number(last)?);
    (a <= b).then_some((a, b))
}

fn list(value: &str, option: &str) -> Result<()> {
    ensure!(
        value.split(',').all(|part| interval(part).is_some()),
        "{option} must be a list such as 0-2,7"
    );
    Ok(())
}

// Merge adjacent and overlapping intervals without expanding a user-supplied
// range into a potentially enormous list of individual CPUs.
fn mask(value: &str) -> Option<Vec<(u32, u32)>> {
    let mut ranges = value.split(',').map(interval).collect::<Option<Vec<_>>>()?;
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1.saturating_add(1) {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    Some(merged)
}

fn placement(wanted: &str, effective: &str) -> bool {
    let (Some(allowed), Some(active)) = (mask(wanted), mask(effective)) else {
        return false;
    };
    active.iter().all(|&(start, end)| {
        let i = allowed.partition_point(|&(_, last)| last < start);
        allowed
            .get(i)
            .is_some_and(|&(first, last)| first <= start && last >= end)
    })
}

impl Limits {
    pub(crate) fn set_cpus(&mut self, cpus: f64) -> Result<()> {
        ensure!(
            (0.01..=100_000.0).contains(&cpus),
            "--cpus must be finite and in 0.01..=100000"
        );
        self.cpu_quota = Some((cpus * DEFAULT_PERIOD as f64).round() as u64);
        self.cpu_period = None;
        Ok(())
    }

    /// The CPU time limit as a number of CPUs, whichever way it was given.
    pub(crate) fn cpus(&self) -> Option<f64> {
        let period = self.cpu_period.unwrap_or(DEFAULT_PERIOD);
        Some(self.cpu_quota? as f64 / period as f64)
    }

    /// Validate every value and return what the cgroup needs.
    pub(crate) fn settings(&self) -> Result<Vec<Setting>> {
        let mut settings = vec![];
        let mut add = |file, value: String, optional| {
            settings.push(Setting {
                file,
                value,
                optional,
            });
        };
        if let Some(memory) = self.memory {
            ensure!(
                (MIN_MEMORY..=i64::MAX as u64).contains(&memory),
                "the memory limit must be at least 1 MiB and fit in a signed byte count"
            );
            add("memory.max", memory.to_string(), false);
        }
        match (self.memory_swap, self.memory) {
            (None, None) => {}
            // Docker allows as much swap as memory unless told otherwise.
            (None, Some(memory)) => add("memory.swap.max", memory.to_string(), true),
            (Some(-1), _) => add("memory.swap.max", "max".into(), true),
            (Some(total), Some(memory)) => {
                let swap = u64::try_from(total)
                    .ok()
                    .and_then(|total| total.checked_sub(memory))
                    .context("the memory and swap total must not be below the memory limit")?;
                add("memory.swap.max", swap.to_string(), false);
            }
            (Some(_), None) => anyhow::bail!("a swap limit requires a memory limit"),
        }
        if let Some(low) = self.reservation {
            ensure!(
                low <= self.memory.unwrap_or(i64::MAX as u64),
                "the memory reservation must not exceed the memory limit"
            );
            add("memory.low", low.to_string(), false);
        }
        if let Some(count) = self.pids {
            ensure!(
                (1..=i32::MAX as u64).contains(&count),
                "--pids-limit must be in 1..=2147483647"
            );
            add("pids.max", count.to_string(), false);
        }
        if self.cpu_quota.is_some() || self.cpu_period.is_some() {
            let period = self.cpu_period.unwrap_or(DEFAULT_PERIOD);
            ensure!(
                (1_000..=1_000_000).contains(&period),
                "the CPU period must be in 1000..=1000000 microseconds"
            );
            let quota = match self.cpu_quota {
                Some(quota) => {
                    ensure!(
                        (1_000..=u64::MAX / 1_000).contains(&quota),
                        "the CPU quota must be at least 1000 microseconds"
                    );
                    quota.to_string()
                }
                None => "max".into(),
            };
            add("cpu.max", format!("{quota} {period}"), false);
        }
        if let Some(shares) = self.cpu_shares {
            ensure!(
                (2..=262_144).contains(&shares),
                "CPU shares must be in 2..=262144"
            );
            add("cpu.weight", weight(shares).to_string(), false);
        }
        for (file, option, value) in [
            ("cpuset.cpus", "--cpuset-cpus", &self.cpuset_cpus),
            ("cpuset.mems", "--cpuset-mems", &self.cpuset_mems),
        ] {
            if let Some(value) = value {
                list(value, option)?;
                add(file, value.clone(), false);
            }
        }
        Ok(settings)
    }

    /// Everything that can be refused before an image is looked up.
    pub(crate) fn validate(&self) -> Result<()> {
        self.settings()?;
        if let Some(size) = self.shm {
            ensure!(
                (4096..=i64::MAX as u64).contains(&size),
                "the size of /dev/shm must be at least 4096 bytes"
            );
        }
        ulimit::validate(&self.ulimits)
    }

    /// Whether the job runs in a cgroup of its own.
    pub(crate) fn controlled(&self) -> bool {
        self.settings().is_ok_and(|settings| !settings.is_empty())
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn prepare(&self) -> Result<Option<Group>> {
        let settings = self.settings()?;
        if settings.is_empty() {
            return Ok(None);
        }
        let group = Group::create()?;
        group.apply(&settings)?;
        Ok(Some(group))
    }
}

/// Tasks in a cgroup and below it. Without the pids controller, which is
/// turned on only for limits, they are counted like pids.current does.
pub(crate) fn tasks(group: &Path) -> u64 {
    match fs::read_to_string(group.join("pids.current")) {
        Ok(text) if text.trim().parse::<u64>().is_ok() => text.trim().parse().unwrap_or(0),
        _ => threads(group),
    }
}

fn threads(group: &Path) -> u64 {
    let own = fs::read_to_string(group.join("cgroup.threads")).map_or(0, |t| t.lines().count());
    let below = fs::read_dir(group).into_iter().flatten().flatten();
    let below = below.filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()));
    own as u64 + below.map(|entry| threads(&entry.path())).sum::<u64>()
}

fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn leaf(parent: &Path, launcher: u32, number: u64) -> PathBuf {
    parent.join(format!("bolt-{launcher}-{number}"))
}

/// One job's cgroup. Dropping it removes the directory.
pub struct Group {
    path: PathBuf,
    number: u64,
    directory: File,
    /// Kills in all containers that were known when this cgroup was new.
    kills: u64,
    /// The job sees this cgroup as the root of the hierarchy. One that got it
    /// only to be paused, or to be limited later, keeps the launcher's view.
    private: bool,
    /// False while a container that moved in has no limits. The counters in
    /// here leave out what it used before.
    counts: Cell<bool>,
    removed: Cell<bool>,
}

impl Group {
    pub(crate) fn create() -> Result<Self> {
        let parent = parent::path()?;
        for _ in 0..128 {
            let number = next_number();
            let path = leaf(parent, std::process::id(), number);
            match fs::create_dir(&path) {
                Ok(()) => return Self::with_directory(path, number),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("creating delegated cgroup v2 leaf"),
            }
        }
        anyhow::bail!("cannot allocate a fresh cgroup name")
    }

    fn with_directory(path: PathBuf, number: u64) -> Result<Self> {
        let directory = File::open(&path).inspect_err(|_| {
            let _ = fs::remove_dir(&path);
        })?;
        Ok(Self {
            path,
            number,
            directory,
            kills: kills::known(),
            private: true,
            counts: Cell::new(true),
            removed: Cell::default(),
        })
    }

    /// One for a privileged container, which may divide it further.
    pub(crate) fn privileged(limits: Option<Self>) -> Option<Self> {
        let group = limits.or_else(|| Self::create().ok());
        if group.is_some() {
            parent::enable_all();
        }
        group
    }

    /// One for a container without limits.
    pub(crate) fn shared() -> Result<Self> {
        let mut group = Self::create()?;
        group.private = false;
        Ok(group)
    }

    /// The same, made by the helper.
    fn made(number: u64) -> Result<Self> {
        let path = leaf(parent::path()?, std::process::id(), number);
        let mut group = Self::with_directory(path, number)?;
        group.private = false;
        Ok(group)
    }

    /// One for a container that started outside.
    pub(crate) fn adopting() -> Result<Self> {
        let group = Self::shared()?;
        group.counts.set(false);
        Ok(group)
    }

    /// Somebody else removes the directory.
    fn forget(self) -> u64 {
        self.removed.set(true);
        self.number
    }

    /// The job has ended.
    pub(crate) fn release(self) {
        spare::retire(self);
    }

    pub(crate) fn apply(&self, settings: &[Setting]) -> Result<()> {
        for setting in settings {
            let file = setting.file;
            let path = self.path.join(file);
            // No O_CREAT. A missing file means a controller the host did
            // not delegate.
            let write = || {
                OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .and_then(|mut f| f.write_all(setting.value.as_bytes()))
            };
            let mut written = write();
            // Controllers other than memory and io are offered on first use.
            if matches!(&written, Err(e) if e.kind() == io::ErrorKind::NotFound)
                && parent::enable(file.split('.').next().unwrap_or(file))
            {
                written = write();
            }
            match written {
                Err(e) if setting.optional && e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let controller = file.split('.').next().unwrap_or(file);
                    return Err(e).with_context(|| {
                        format!("this host does not delegate the {controller} controller, see docs/limits.md#set-up-a-host")
                    });
                }
                result => {
                    result.with_context(|| format!("setting {file} to {:?}", setting.value))?
                }
            }
            // A disjoint cpuset can read back as requested while the kernel
            // grants the entire parent set. Resets intentionally inherit it.
            let check = if file.starts_with("cpuset.") && setting.value != "\n" {
                self.path.join(format!("{file}.effective"))
            } else {
                path
            };
            let actual = fs::read_to_string(check).with_context(|| format!("verifying {file}"))?;
            ensure!(
                accepted(file, &setting.value, actual.trim()),
                "kernel did not apply requested {file}"
            );
        }
        Ok(())
    }

    /// Pins the leaf for clone3(CLONE_INTO_CGROUP). An exec must consume a
    /// task slot from birth, even when pids.max is already full.
    pub(crate) fn descriptor(&self) -> RawFd {
        self.directory.as_raw_fd()
    }

    /// Open this cgroup, or the one below it that holds `member`, an unreaped
    /// process of the job.
    pub(crate) fn open(&self, member: Option<libc::pid_t>) -> Result<OwnedFd> {
        let Some(pid) = member else {
            return Ok(self.directory.try_clone()?.into());
        };
        let path = parent::cgroup_of(&pid.to_string())?;
        ensure!(
            path.starts_with(&self.path),
            "the container's first process left its cgroup"
        );
        let directory = File::open(&path).context("opening the cgroup of the container")?;
        Ok(directory.into())
    }

    /// Only a freshly cloned child calls this. It joins the cgroup if clone3
    /// was not available and then makes that cgroup the root of its view.
    pub fn settle(&self) -> Result<()> {
        let name = self.path.file_name().and_then(|n| n.to_str());
        if parent::own_cgroup()?.rsplit('/').next() != name {
            // Zero means the calling process.
            fs::write(self.path.join("cgroup.procs"), "0").context(
                "joining cgroup v2 leaf, check common-ancestor cgroup.procs permissions",
            )?;
        }
        // SAFETY: changes only this process's view of the hierarchy.
        if unsafe { libc::unshare(libc::CLONE_NEWCGROUP) } != 0 {
            return Err(io::Error::last_os_error()).context("creating a cgroup namespace");
        }
        Ok(())
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn read(&self, file: &str) -> io::Result<String> {
        fs::read_to_string(self.path.join(file))
    }

    /// Whether /proc/self/cgroup in the container shows this leaf as root.
    pub(crate) fn private_view(&self) -> bool {
        self.private
    }

    /// Whether the counters in here describe the job.
    pub(crate) fn counts(&self) -> bool {
        self.counts.get()
    }

    /// Change the limits of a running container. Settings that are no longer
    /// wanted return to the kernel's default.
    pub(crate) fn update(&self, old: &Limits, new: &Limits) -> Result<()> {
        self.counts.set(true);
        let settings = new.settings()?;
        let mut wanted: Vec<_> = old
            .settings()?
            .into_iter()
            .filter(|s| !settings.iter().any(|new| new.file == s.file))
            .map(|s| Setting {
                value: default(s.file).into(),
                ..s
            })
            .collect();
        wanted.extend(settings);
        self.apply(&wanted)
    }

    /// The kernel killed a process of this job for lack of memory.
    pub(crate) fn out_of_memory(&self) -> bool {
        // Usually no container has lost any process since this one started.
        if spare::enabled() && kills::total() == Some(self.kills) {
            return false;
        }
        let events = self.read("memory.events").ok();
        events.and_then(|text| kills::count(&text)) > Some(0)
    }
}

fn default(file: &str) -> &'static str {
    match file {
        "memory.low" => "0",
        "cpu.weight" => "100",
        "cpu.max" => "max 100000",
        file if file.starts_with("cpuset.") => "\n",
        _ => "max",
    }
}

/// The kernel rounds memory down to whole pages and normalizes CPU lists.
fn accepted(file: &str, wanted: &str, actual: &str) -> bool {
    if file.starts_with("cpuset.") {
        return if wanted == "\n" {
            actual.is_empty()
        } else {
            placement(wanted, actual)
        };
    }
    if wanted == actual {
        return true;
    }
    match (wanted.parse::<u64>(), actual.parse::<u64>()) {
        (Ok(wanted), Ok(actual)) if file.starts_with("memory.") => {
            actual <= wanted && wanted - actual < 65536
        }
        // Limits above the machine's largest counter read back as "max".
        (Ok(wanted), Err(_)) if file.starts_with("memory.") => {
            actual == "max" && wanted > i64::MAX as u64 - 65536
        }
        _ => false,
    }
}

/// How many levels below its own cgroup a job may leave behind.
const NESTING: usize = 64;

/// Privileged jobs can create cgroups below their own. All of their
/// processes have ended, so only the directories remain.
fn remove(path: &Path, levels: usize) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(e) if levels > 0 && e.kind() != io::ErrorKind::NotFound => {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    remove(&entry.path(), levels - 1)?;
                }
            }
            fs::remove_dir(path)
        }
        result => result,
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.removed.get() {
            return;
        }
        if let Err(e) = remove(&self.path, NESTING) {
            eprintln!("bolt: failed to remove cgroup {}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(limits: &Limits) -> Vec<(&'static str, String)> {
        limits
            .settings()
            .unwrap()
            .into_iter()
            .map(|s| (s.file, s.value))
            .collect()
    }

    #[test]
    fn disjoint_cpuset_fails_even_if_the_requested_mask_reads_back() {
        let number = next_number();
        let path = leaf(&std::env::temp_dir(), std::process::id(), number);
        fs::create_dir(&path).unwrap();
        let group = Group::with_directory(path.clone(), number).unwrap();
        let settings = Limits {
            cpuset_cpus: Some("4-5".into()),
            ..Limits::default()
        }
        .settings()
        .unwrap();
        let configured = path.join("cpuset.cpus");
        let effective = path.join("cpuset.cpus.effective");
        fs::write(&configured, "").unwrap();
        fs::write(&effective, "0-3\n").unwrap();
        let error = group.apply(&settings).unwrap_err();
        assert!(error
            .to_string()
            .contains("kernel did not apply requested cpuset.cpus"));
        assert_eq!(fs::read_to_string(&configured).unwrap(), "4-5");
        fs::write(&effective, "5\n").unwrap();
        group.apply(&settings).unwrap();
        fs::remove_file(configured).unwrap();
        fs::remove_file(effective).unwrap();
    }

    #[test]
    fn cpuset_checks_effective_placement_and_explicit_reset() {
        for file in ["cpuset.cpus", "cpuset.mems"] {
            assert!(!accepted(file, "4-5", "0-3"));
            assert!(!accepted(file, "0,2", "0-2"));
            assert!(!accepted(file, "0", ""));
            assert!(!accepted(file, "0", "invalid"));
            assert!(accepted(file, "2,0-1,1,7", "0-2,7"));
            assert!(accepted(file, "0-3,5-8", "1,3,7"));
            assert!(accepted(file, "0-4294967295", "1,4294967295"));
            assert!(accepted(file, "\n", ""));
            assert!(!accepted(file, "\n", "0"));
        }
    }

    #[test]
    fn defaults_need_no_delegation() {
        assert!(Limits::default().prepare().unwrap().is_none());
        assert!(Limits::default().is_empty());
        // Per-process limits and /dev/shm work without a cgroup.
        let limits = Limits {
            shm: Some(1 << 20),
            ulimits: vec![Ulimit::parse("core=0").unwrap()],
            ..Limits::default()
        };
        limits.validate().unwrap();
        assert!(limits.prepare().unwrap().is_none() && !limits.is_empty());
    }

    #[test]
    fn controller_units() {
        let mut limits = Limits {
            memory: Some(64 << 20),
            pids: Some(8),
            cpu_shares: Some(1024),
            cpuset_cpus: Some("0-1,3".into()),
            ..Limits::default()
        };
        limits.set_cpus(0.375).unwrap();
        assert_eq!(
            values(&limits),
            [
                ("memory.max", "67108864"),
                ("memory.swap.max", "67108864"),
                ("pids.max", "8"),
                ("cpu.max", "37500 100000"),
                ("cpu.weight", "100"),
                ("cpuset.cpus", "0-1,3"),
            ]
            .map(|(file, value)| (file, value.to_owned()))
        );
        limits.memory_swap = Some(96 << 20);
        assert_eq!(values(&limits)[1].1, (32u64 << 20).to_string());
        limits.memory_swap = Some(-1);
        assert_eq!(values(&limits)[1].1, "max");
        limits.memory_swap = Some(1 << 20);
        assert!(limits.settings().is_err());
        let period = Limits {
            cpu_period: Some(50_000),
            ..Limits::default()
        };
        assert_eq!(values(&period), [("cpu.max", "max 50000".to_owned())]);
    }

    #[test]
    fn weights_match_runc() {
        for (shares, expected) in [(2, 1), (1024, 100), (262_144, 10_000)] {
            assert_eq!(weight(shares), expected, "{shares}");
        }
        assert!(weight(512) < 100 && weight(2048) > 100);
    }

    #[test]
    fn invalid_requests_fail_before_allocation() {
        for cpus in [0.0, -1.0, 0.009, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(Limits::default().set_cpus(cpus).is_err(), "{cpus}");
        }
        let rejected = |change: fn(&mut Limits)| {
            let mut limits = Limits::default();
            change(&mut limits);
            assert!(limits.validate().is_err(), "{limits:?}");
        };
        rejected(|l| l.pids = Some(0));
        rejected(|l| l.pids = Some(u64::MAX));
        rejected(|l| l.memory = Some(0));
        rejected(|l| l.memory = Some(u64::MAX));
        rejected(|l| l.memory_swap = Some(1 << 30));
        rejected(|l| (l.memory, l.reservation) = (Some(2 << 20), Some(3 << 20)));
        rejected(|l| l.cpu_period = Some(999));
        rejected(|l| l.cpu_quota = Some(999));
        rejected(|l| l.cpu_shares = Some(1));
        rejected(|l| l.cpuset_cpus = Some("0-".into()));
        rejected(|l| l.cpuset_cpus = Some("2-1".into()));
        rejected(|l| l.cpuset_mems = Some("+0".into()));
        rejected(|l| l.shm = Some(1));
        for limit in ["nofile=2:1", "unknown=1", "core=-2"] {
            let mut limits = Limits::default();
            limits.ulimits.push(Ulimit::parse(limit).unwrap());
            assert!(limits.validate().is_err(), "{limit}");
        }
        let twice = Limits {
            ulimits: vec![Ulimit::parse("core=0").unwrap(); 2],
            ..Limits::default()
        };
        assert!(twice.validate().is_err());
        assert!(Ulimit::parse("core").is_err() && Ulimit::parse("core=a").is_err());
    }

    #[test]
    fn kernel_rounding_is_not_an_error() {
        assert!(accepted("memory.max", "1048577", "1048576"));
        assert!(!accepted("memory.max", "2097152", "1048576"));
        assert!(!accepted("pids.max", "9", "8"));
        assert!(!accepted("memory.max", "1048576", "max"));
    }
}
