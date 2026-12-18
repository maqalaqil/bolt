//! Find the processes of a running container from outside its namespaces.
use super::{systemd, Group};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A client asks again within milliseconds.
const ABANDONED: Duration = Duration::from_millis(500);

/// The containers' processes and all their descendants. `roots` are children
/// of this launcher, so their IDs cannot be reused while it watches them.
pub(crate) fn tree(roots: &[libc::pid_t]) -> Result<BTreeSet<libc::pid_t>> {
    let mut found: BTreeSet<_> = roots.iter().copied().collect();
    let mut queue = roots.to_vec();
    while let Some(pid) = queue.pop() {
        let tasks = match fs::read_dir(format!("/proc/{pid}/task")) {
            Ok(tasks) => tasks,
            Err(_) => continue, // It exited.
        };
        for task in tasks.flatten() {
            let children = match fs::read_to_string(task.path().join("children")) {
                Ok(children) => children,
                // The thread exited, or this kernel has no such file.
                Err(_) if task.path().exists() => return scan(roots),
                Err(_) => continue,
            };
            for child in children.split_ascii_whitespace() {
                let child = child.parse().context("invalid child process ID")?;
                if found.insert(child) {
                    queue.push(child);
                }
            }
        }
    }
    Ok(found)
}

/// Kernels without CONFIG_PROC_CHILDREN need a pass over all processes.
fn scan(roots: &[libc::pid_t]) -> Result<BTreeSet<libc::pid_t>> {
    let mut parents = Vec::new();
    for entry in fs::read_dir("/proc")?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if let Some(stat) = Stat::read(pid) {
            parents.push((pid, stat.parent));
        }
    }
    let mut found: BTreeSet<_> = roots.iter().copied().collect();
    loop {
        let before = found.len();
        for (pid, parent) in &parents {
            if found.contains(parent) {
                found.insert(*pid);
            }
        }
        if found.len() == before {
            return Ok(found);
        }
    }
}

/// The fields of /proc/PID/stat that Bolt reports. Times are clock ticks.
#[derive(Debug, PartialEq)]
pub(crate) struct Stat {
    pub(crate) state: char,
    pub(crate) parent: libc::pid_t,
    pub(crate) terminal: i32,
    pub(crate) user: u64,
    pub(crate) system: u64,
    pub(crate) children: [u64; 2],
    pub(crate) threads: u64,
    pub(crate) started: u64,
    pub(crate) virtual_bytes: u64,
}

impl Stat {
    pub(crate) fn read(pid: libc::pid_t) -> Option<Self> {
        Self::parse(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    fn parse(text: &str) -> Option<Self> {
        // The name is in parentheses and can contain anything else.
        let fields: Vec<_> = text.rsplit_once(')')?.1.split_ascii_whitespace().collect();
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        Some(Self {
            state: fields.first()?.chars().next()?,
            parent: fields.get(1)?.parse().ok()?,
            terminal: fields.get(4)?.parse().ok()?,
            user: number(11)?,
            system: number(12)?,
            children: [number(13)?, number(14)?],
            threads: number(17)?,
            started: number(19)?,
            virtual_bytes: number(20)?,
        })
    }
}

/// The process is gone, or only its exit status remains.
fn ended(pid: libc::pid_t) -> bool {
    Stat::read(pid).is_none_or(|stat| matches!(stat.state, 'Z' | 'X'))
}

/// Moves a running container into a new cgroup. Containers without limits
/// start without one, so that they do not pay for features they may never
/// use. Memory that they already hold stays charged to the old cgroup.
///
/// If this fails halfway, the new cgroup has no limits yet and nothing is
/// suspended, so the container runs as before. The next request goes on.
pub(crate) struct Adoption {
    // Dropped before the cgroup that it fills.
    mover: Option<Mover>,
    group: Group,
    /// Where the container's processes were. Their children start there too.
    origins: BTreeSet<PathBuf>,
    asked: Instant,
}

impl Adoption {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            mover: None,
            group: Group::adopting()?,
            origins: BTreeSet::new(),
            asked: Instant::now(),
        })
    }

    pub(crate) fn finish(self) -> Group {
        self.group
    }

    /// Returns when to call again, or nothing once every process is inside.
    /// `roots` are the container and its running execs, all children of this
    /// process.
    pub(crate) fn advance(&mut self, roots: &[libc::pid_t]) -> Result<Option<Instant>> {
        // Nobody has seen a failure after its client left. Try again.
        let abandoned = self.asked.elapsed() > ABANDONED;
        self.asked = Instant::now();
        match self.mover.as_mut().map(Mover::outcome) {
            Some(None) => return Ok(Some(next_look())),
            Some(Some(Ok(()))) => return Ok(None),
            Some(Some(Err(reason))) => {
                self.mover = None;
                ensure!(abandoned, "moving the container into a cgroup: {reason}");
            }
            None => {}
        }
        for pid in std::iter::once("self".to_owned()).chain(roots.iter().map(i32::to_string)) {
            // A process that has just ended has no cgroup any more.
            let Ok(text) = fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
                continue;
            };
            let path = text.lines().find_map(|line| line.strip_prefix("0::/"));
            let path = super::parent::root().join(path.context("this host needs cgroup v2")?);
            if path != self.group.path {
                self.origins.insert(path);
            }
        }
        self.mover = Some(Mover::start(&self.group, &self.origins, roots)?);
        Ok(Some(next_look()))
    }

    /// Called before another process enters the container. It would start in
    /// the old cgroup, so it waits for a move in progress, and a finished one
    /// no longer counts.
    pub(crate) fn admit(&mut self) -> Option<Instant> {
        match self.mover.as_mut()?.outcome() {
            None => return Some(next_look()),
            Some(Ok(())) => self.mover = None,
            Some(Err(_)) => {}
        }
        None
    }
}

fn next_look() -> Instant {
    Instant::now() + Duration::from_millis(1)
}

/// The kernel lets every move wait for all processors, often for more than
/// ten milliseconds. This process does that, so that a server need not.
struct Mover {
    pid: libc::pid_t,
    error: UnixStream,
    since: Instant,
    /// Set once the process has been collected.
    outcome: Option<Result<(), String>>,
}

impl Mover {
    fn start(group: &Group, origins: &BTreeSet<PathBuf>, roots: &[libc::pid_t]) -> Result<Self> {
        let (error, mut report) = UnixStream::pair().context("creating a socket pair")?;
        let server = std::process::id();
        // SAFETY: the launcher is single threaded. The child never returns
        // to the caller's code.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("starting a process to move others");
        }
        if pid == 0 {
            let result = (|| {
                // SAFETY: integer arguments and a literal only. The parent
                // check covers a server that ended before the first call. The
                // alarm ends this process if nobody asks for its result.
                unsafe {
                    let signal = libc::SIGKILL as libc::c_ulong;
                    ensure!(libc::prctl(libc::PR_SET_PDEATHSIG, signal, 0, 0, 0) == 0);
                    ensure!(libc::getppid() as u32 == server, "the server has ended");
                    libc::prctl(libc::PR_SET_NAME, c"bolt-mover".as_ptr());
                    libc::signal(libc::SIGALRM, libc::SIG_DFL);
                    libc::alarm(systemd::TIMEOUT.as_secs() as u32 + 1);
                }
                // Sockets and pipes of the server's clients must not stay open.
                crate::runtime::close_except([report.as_raw_fd() as u32])?;
                group.gather(server as libc::pid_t, origins, roots)
            })();
            let code = match result {
                Ok(()) => 0,
                Err(e) => {
                    let _ = report.write_all(format!("{e:#}").as_bytes());
                    1
                }
            };
            // SAFETY: never run the server's exit handlers here.
            unsafe { libc::_exit(code) }
        }
        Ok(Self {
            pid,
            error,
            since: Instant::now(),
            outcome: None,
        })
    }

    /// Nothing while it works, and never for longer than the time limit.
    fn outcome(&mut self) -> Option<Result<(), String>> {
        if self.outcome.is_none() {
            let mut status = 0;
            // SAFETY: our own child, which nobody else waits for.
            let got = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if got == 0 {
                if self.since.elapsed() < systemd::TIMEOUT {
                    return None;
                }
                self.end();
                self.outcome = Some(Err(format!(
                    "not finished within {} seconds",
                    systemd::TIMEOUT.as_secs()
                )));
            } else if got == self.pid && status == 0 {
                self.outcome = Some(Ok(()));
            } else {
                let mut reason = String::new();
                if libc::WIFSIGNALED(status) {
                    reason = format!("its process ended with signal {}", libc::WTERMSIG(status));
                } else {
                    let _ = self.error.read_to_string(&mut reason);
                }
                self.outcome = Some(Err(reason));
            }
        }
        self.outcome.clone()
    }

    fn end(&mut self) {
        // SAFETY: the uncollected child still owns its ID. The kernel ends it
        // after the single move in progress.
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

impl Drop for Mover {
    fn drop(&mut self) {
        if self.outcome.is_none() {
            self.end();
        }
    }
}

/// Whether one of the roots is this process or an ancestor of it. Returns
/// nothing if the process has ended, or if those in between change too fast
/// to tell.
fn belongs(pid: libc::pid_t, roots: &BTreeSet<libc::pid_t>) -> Option<bool> {
    'again: for _ in 0..10 {
        let mut current = pid;
        for _ in 0..10_000 {
            if roots.contains(&current) {
                return Some(true);
            }
            // Its child has another parent once this one is gone.
            let Some(stat) = Stat::read(current) else {
                continue 'again;
            };
            match stat.parent {
                // Also shown for a process that the kernel is just removing.
                0 if Stat::read(current).is_none() => continue 'again,
                0 | 1 => return Some(false),
                parent => current = parent,
            }
        }
    }
    None
}

fn listed(file: &Path) -> Result<BTreeSet<libc::pid_t>> {
    let text = match fs::read_to_string(file) {
        // An old cgroup without processes can be gone.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        result => result.context("listing the container's processes")?,
    };
    text.lines()
        .map(|pid| pid.parse().context("invalid process ID"))
        .collect()
}

/// Tests hold the move after each step while this file exists. Release
/// builds do not look for it.
fn held_up() {
    if cfg!(debug_assertions) {
        if let Some(file) = std::env::var_os("BOLT_TEST_MOVE_HELD") {
            while Path::new(&file).exists() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl Group {
    pub(crate) fn members(&self) -> Result<BTreeSet<libc::pid_t>> {
        listed(&self.path.join("cgroup.procs"))
    }

    /// Move the container's processes in here, one after the other.
    ///
    /// A child starts in the cgroup of its parent, at the end of that
    /// cgroup's list. So nothing is left outside once the old lists hold only
    /// processes that are certainly strangers. One that has ended since it was
    /// listed may have started another that the list does not show. Following
    /// parents to their children could miss such a process for good.
    fn gather(
        &self,
        server: libc::pid_t,
        origins: &BTreeSet<PathBuf>,
        roots: &[libc::pid_t],
    ) -> Result<()> {
        let mut strangers = BTreeSet::new();
        let mut clean = 0;
        while clean < 2 {
            // The server may have collected a root, whose ID is then free.
            let own = |pid: &libc::pid_t| Stat::read(*pid).is_some_and(|s| s.parent == server);
            let roots: BTreeSet<_> = roots.iter().copied().filter(own).collect();
            let mut settled = true;
            let mut refused = Vec::new();
            // Look at strangers only once. Others on a busy host may end at
            // any time, and a long look would meet one in every round.
            let mut known = BTreeSet::new();
            for origin in origins {
                for pid in listed(&origin.join("cgroup.procs"))? {
                    if strangers.contains(&pid) {
                        known.insert(pid);
                        continue;
                    }
                    match belongs(pid, &roots) {
                        Some(false) => {
                            known.insert(pid);
                            continue;
                        }
                        Some(true) => settled = false,
                        None => {
                            settled = false;
                            continue;
                        }
                    }
                    match self.add(pid) {
                        Ok(()) => held_up(),
                        // The process exited.
                        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                        // The kernel lets an account move processes only
                        // inside its own subtree. systemd can move them.
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => refused.push(pid),
                        Err(e) => return Err(e).context("writing cgroup.procs"),
                    }
                }
            }
            strangers = known;
            refused.retain(|pid| !ended(*pid));
            if !refused.is_empty() {
                // systemd refuses them all if one has just exited.
                if let Err(e) = systemd::attach(&self.path, &refused) {
                    ensure!(refused.iter().any(|pid| ended(*pid)), e);
                }
                held_up();
            }
            clean = if settled { clean + 1 } else { 0 };
        }
        Ok(())
    }

    fn add(&self, pid: libc::pid_t) -> io::Result<()> {
        fs::write(self.path.join("cgroup.procs"), pid.to_string())
    }

    /// Stop or continue every process. Returns false if some have not stopped
    /// yet. The kernel usually needs microseconds. A process that waits for a
    /// device stops before it returns to its program, and the launcher must
    /// serve other containers until then.
    pub(crate) fn freeze(&self, frozen: bool) -> Result<bool> {
        let value = if frozen { "1" } else { "0" };
        fs::write(self.path.join("cgroup.freeze"), value).context("changing the cgroup state")?;
        if !frozen {
            return Ok(true);
        }
        let deadline = Instant::now() + Duration::from_millis(1);
        while !self.frozen()? {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        Ok(true)
    }

    /// Whether every process has stopped.
    pub(crate) fn frozen(&self) -> Result<bool> {
        // Tests imitate a process that waits for a device while this file
        // exists. Release builds do not look for it.
        if cfg!(debug_assertions)
            && std::env::var_os("BOLT_TEST_PAUSE_HELD")
                .is_some_and(|file| std::path::Path::new(&file).exists())
        {
            return Ok(false);
        }
        let events = self.read("cgroup.events")?;
        Ok(events.lines().any(|line| line == "frozen 1"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    #[test]
    fn stat_survives_hostile_names() {
        let stat = "7 (a) R 1 (b)) S 5 7 7 34816 7 0 0 0 0 0 11 12 13 14 20 0 3 0 999 4096 1";
        assert_eq!(
            Stat::parse(stat),
            Some(Stat {
                state: 'S',
                parent: 5,
                terminal: 34816,
                user: 11,
                system: 12,
                children: [13, 14],
                threads: 3,
                started: 999,
                virtual_bytes: 4096,
            })
        );
        assert_eq!(Stat::parse("7 (a) S 5"), None);
    }

    #[test]
    fn descendants_are_found_both_ways() {
        let mut shell = Command::new("/bin/sh")
            .args(["-c", "sleep 60 & echo ready; wait"])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut ready = [0; 6];
        io::Read::read_exact(shell.stdout.as_mut().unwrap(), &mut ready).unwrap();
        let pid = shell.id() as libc::pid_t;
        let found = tree(&[pid]).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found, scan(&[pid]).unwrap());
        // SAFETY: the unreaped shell owns this group ID.
        assert_eq!(unsafe { libc::kill(-pid, libc::SIGKILL) }, 0);
        shell.wait().unwrap();
        assert_eq!(tree(&[pid]).unwrap().len(), 1);
    }
}
