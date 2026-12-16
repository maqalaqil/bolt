//! Find the processes of a running container from outside its namespaces.
use super::{systemd, Group};
use anyhow::{Context, Result};
use std::{collections::BTreeSet, fs, io};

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

impl Group {
    /// Move a running container into a new cgroup. Containers without limits
    /// start without one, so that they do not pay for features they may never
    /// use. Memory that they already hold stays charged to the old cgroup.
    pub(crate) fn adopt(roots: &[libc::pid_t]) -> Result<Self> {
        let mut group = Self::create()?;
        group.adopted = true;
        // A process can fork while this runs. Its child then starts in the
        // old cgroup, so repeat until a pass finds nothing outside.
        for _ in 0..100 {
            let inside = group.members()?;
            let outside: Vec<_> = tree(roots)?.difference(&inside).copied().collect();
            // Zombies cannot move. Try them anyway, because other threads of
            // such a process may still run.
            let done = outside.iter().all(|pid| ended(*pid));
            for pid in outside {
                match group.add(pid) {
                    Ok(()) => {}
                    // The process exited.
                    Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                    // The kernel lets an account move processes only inside
                    // its own subtree. systemd can move them into it.
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        match systemd::attach(&group.path, pid) {
                            Err(e) if !ended(pid) => return Err(e),
                            _ => {}
                        }
                    }
                    Err(e) => return Err(e).context("moving the container into a cgroup"),
                }
            }
            if done {
                return Ok(group);
            }
        }
        anyhow::bail!("the container starts processes faster than Bolt can move them")
    }

    pub(crate) fn members(&self) -> Result<BTreeSet<libc::pid_t>> {
        self.read("cgroup.procs")
            .context("listing the container's processes")?
            .lines()
            .map(|pid| pid.parse().context("invalid process ID"))
            .collect()
    }

    fn add(&self, pid: libc::pid_t) -> io::Result<()> {
        fs::write(self.path.join("cgroup.procs"), pid.to_string())
    }

    /// Stop or continue every process. The kernel usually stops them within
    /// microseconds. One that waits for a device stops before it returns to
    /// its program, so do not hold up the launcher for it.
    pub(crate) fn freeze(&self, frozen: bool) -> Result<()> {
        let value = if frozen { "1" } else { "0" };
        fs::write(self.path.join("cgroup.freeze"), value).context("changing the cgroup state")?;
        if !frozen {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        while std::time::Instant::now() < deadline {
            let events = self.read("cgroup.events")?;
            if events.lines().any(|line| line == "frozen 1") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        Ok(())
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
