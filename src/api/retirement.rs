//! Short bursts of offline jobs can get stuck behind Linux tearing down
//! unused fallback tunnels from the preceding job. Keep only a reference to
//! each private network, then release references in small groups. No namespace
//! is entered, configured or reused here. The payload always gets CLONE_NEWNET.
use std::{
    fs::{self, File},
    os::fd::AsRawFd,
    path::{Component, Path},
    time::{Duration, Instant},
};

const MAX_PINS: usize = 128;
const QUIET: Duration = Duration::from_millis(32);
// A short stall from kernel teardown is not a new burst. Require a
// longer gap before rearming, or sustained demand can rebuild the queue.
const REARM: Duration = Duration::from_millis(100);
const WINDOW: Duration = Duration::from_millis(200);
const STEP: Duration = Duration::from_millis(5);
const DROP_COUNT: usize = 8;

#[derive(Default)]
pub(super) struct Retirement {
    budget: Option<Budget>,
    held: Vec<File>,
    last: Option<Instant>,
    next: Option<Instant>,
    draining: bool,
    deferred: u8,
}

#[derive(Clone, Copy, Default)]
struct Budget {
    count: usize,
    high_fd: usize,
}

// Use MemAvailable as an upper bound. A service in a cgroup can have
// considerably less headroom than the host. Honor visible v2 ancestors too.
fn available_mib() -> Option<usize> {
    let mem = fs::read_to_string("/proc/meminfo").ok()?;
    let mut mib = mem
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<usize>()
        .ok()?
        / 1024;
    let groups = fs::read_to_string("/proc/self/cgroup").ok()?;
    let Some(relative) = groups.lines().find_map(|line| line.strip_prefix("0::/")) else {
        return Some(mib);
    };
    let mut dir = Path::new("/sys/fs/cgroup").to_path_buf();
    for segment in Path::new(relative).components() {
        let Component::Normal(name) = segment else {
            return None;
        };
        dir.push(name);
    }
    while dir.starts_with("/sys/fs/cgroup") {
        match fs::read_to_string(dir.join("memory.max")) {
            Ok(limit) if limit.trim() != "max" => {
                let max = limit.trim().parse::<usize>().ok()?;
                let used = fs::read_to_string(dir.join("memory.current")).ok()?;
                mib = mib.min(max.saturating_sub(used.trim().parse().ok()?) >> 20);
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
            _ => {}
        }
        dir.pop();
    }
    Some(mib)
}

fn memory_cap(slots: usize, mib: usize) -> usize {
    if mib < 128 {
        0
    } else {
        slots.min(mib / 12)
    }
}

impl Budget {
    fn detect(pid: libc::pid_t) -> Option<Self> {
        // A fresh offline job normally has only lo. Probe the child's actual
        // interfaces once, since kernel settings and loaded drivers vary.
        let links = match fs::read_to_string(format!("/proc/{pid}/net/dev")) {
            Ok(links) => links,
            // A short first job may have exited already. Try the next one.
            Err(e) if matches!(e.raw_os_error(), Some(libc::ESRCH | libc::ENOENT)) => return None,
            Err(_) => return Some(Self::default()),
        };
        if !links
            .lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(name, _)| {
                matches!(
                    name.trim(),
                    "tunl0" | "sit0" | "gre0" | "ip6tnl0" | "ip_vti0" | "ip6_vti0"
                )
            })
        {
            return Some(Self::default());
        }
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit only writes the supplied rlimit on success.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return Some(Self::default());
        }
        // A netns also keeps its owning user namespace alive. Do not
        // consume a large fraction of either per-user namespace quota.
        let quota = |path| {
            fs::read_to_string(path)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(0)
        };
        let mut budget = Self::from_limits(
            limit.rlim_cur as usize,
            quota("/proc/sys/user/max_net_namespaces"),
            quota("/proc/sys/user/max_user_namespaces"),
        );
        // On LinuxKit a retained network used about 0.65 MiB of slab.
        // Allow one per 12 MiB of headroom, and skip small environments.
        budget.count = memory_cap(budget.count, available_mib().unwrap_or(0));
        Some(budget)
    }

    fn from_limits(soft: usize, net: usize, user: usize) -> Self {
        let slots = (soft / 8).min(net / 16).min(user / 16);
        Self {
            count: if slots < DROP_COUNT || soft <= 64 {
                0
            } else {
                MAX_PINS.min(slots)
            },
            high_fd: soft.saturating_sub(64),
        }
    }
}

impl Retirement {
    pub(super) fn track(&mut self, pid: libc::pid_t) {
        if self.budget.is_none() {
            self.budget = Budget::detect(pid);
        }
        let Some(budget) = self.budget else { return };
        if budget.count == 0 {
            return;
        }
        let now = Instant::now();
        if self
            .last
            .is_none_or(|last| now.duration_since(last) >= REARM)
            && self.held.is_empty()
        {
            self.draining = false;
            self.deferred = 0;
        }
        self.last = Some(now);
        if self.draining {
            return;
        }
        // Keep Linux reclaiming networks throughout a burst. Deferring
        // every job fills the queue faster and creates a cleanup spike
        // when two bursts overlap. Let every third job retire normally.
        if self.deferred == 2 {
            self.deferred = 0;
            return;
        }
        // An unreaped child pins its PID. If it already exited, or the
        // host restricts procfs, leave cleanup entirely to the kernel.
        let net = match File::open(format!("/proc/{pid}/ns/net")) {
            Ok(net) => net,
            Err(e) => {
                self.on_error(&e);
                return;
            }
        };
        if net.as_raw_fd() as usize >= budget.high_fd {
            self.discard();
            return;
        }
        if self.held.is_empty() {
            self.next = Some(now + WINDOW);
        }
        self.held.push(net);
        self.deferred += 1;
        if self.held.len() == budget.count {
            self.draining = true;
            self.next = Some(now);
        }
    }

    pub(super) fn on_error(&mut self, err: &std::io::Error) -> bool {
        matches!(
            err.raw_os_error(),
            Some(libc::EMFILE | libc::ENFILE | libc::ENOSPC | libc::EUSERS | libc::ENOMEM)
        ) && self.discard()
    }

    pub(super) fn discard(&mut self) -> bool {
        let freed = !self.held.is_empty();
        self.held.clear();
        self.next = None;
        self.draining = true;
        freed
    }

    pub(super) fn tick(&mut self, now: Instant, timeout: &mut i32) {
        let Some(mut due) = self.next else { return };
        if !self.draining {
            if let Some(last) = self.last {
                due = due.min(last + QUIET);
            }
        }
        if now >= due {
            // Once full or old, fall back to regular cleanup until a quiet
            // period. Never move the deadline forward for new arrivals.
            self.draining = true;
            let active = self
                .last
                .is_some_and(|last| now.duration_since(last) < QUIET);
            // During continuous traffic the kernel is already retiring each
            // new job. Add only one older reference per tick to that work.
            let count = if active { 1 } else { DROP_COUNT };
            self.held.truncate(self.held.len().saturating_sub(count));
            if self.held.is_empty() {
                self.next = None;
                return;
            }
            due = now + STEP;
            self.next = Some(due);
        }
        *timeout = (*timeout).min((due - now).as_nanos().div_ceil(1_000_000) as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::fd::OwnedFd, os::unix::net::UnixStream};

    // Socket peers give a direct EOF check when a pin closes. No tests need
    // to allocate a namespace, adjust process limits or sleep until a timer.
    fn pending(start: Instant, count: usize) -> (Retirement, Vec<UnixStream>) {
        let (held, peers) = (0..count)
            .map(|_| {
                let (pin, peer) = UnixStream::pair().unwrap();
                peer.set_nonblocking(true).unwrap();
                (File::from(OwnedFd::from(pin)), peer)
            })
            .unzip();
        let queue = Retirement {
            held,
            last: Some(start),
            next: Some(start + WINDOW),
            ..Retirement::default()
        };
        (queue, peers)
    }

    fn closed(peers: &mut [UnixStream]) -> usize {
        peers
            .iter_mut()
            .map(|peer| match peer.read(&mut [0]) {
                Ok(0) => 1usize,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
                other => panic!("unexpected pin state: {other:?}"),
            })
            .sum()
    }

    #[test]
    fn quiet_deadline_rounds_up_and_respects_earlier_poll_timeouts() {
        let start = Instant::now();
        let (mut queue, mut peers) = pending(start, 1);
        let mut earlier = 0;
        queue.tick(start, &mut earlier);
        assert_eq!(earlier, 0);
        let mut timeout = i32::MAX;
        queue.tick(start + QUIET - Duration::from_nanos(1), &mut timeout);
        assert_eq!(timeout, 1);
        assert_eq!(closed(&mut peers), 0);
        queue.tick(start + QUIET, &mut timeout);
        assert_eq!(closed(&mut peers), 1);
        assert!(queue.next.is_none());
    }

    #[test]
    fn arrivals_cannot_postpone_the_window_or_force_unbounded_cleanup() {
        let start = Instant::now();
        let due = start + WINDOW;
        let (mut queue, mut peers) = pending(start, 2 * DROP_COUNT + 1);
        queue.last = Some(due - Duration::from_nanos(1));
        let mut timeout = i32::MAX;
        queue.tick(due, &mut timeout);
        assert!(queue.draining);
        assert_eq!(queue.next, Some(due + STEP));
        assert_eq!(timeout, STEP.as_nanos().div_ceil(1_000_000) as i32);
        queue.tick(due, &mut timeout);
        assert_eq!(closed(&mut peers), 1);
        // Even a late poll releases only one group, with no catch-up loop.
        queue.tick(due + QUIET * 2, &mut timeout);
        assert_eq!(closed(&mut peers), DROP_COUNT + 1);
        queue.tick(due + QUIET * 2 + STEP, &mut timeout);
        assert_eq!(closed(&mut peers), peers.len());
        assert!(queue.next.is_none());
    }

    #[test]
    fn disabled_and_full_budgets_do_not_admit_more_pins() {
        let pid = std::process::id() as libc::pid_t;
        let mut queue = Retirement {
            budget: Some(Budget::default()),
            ..Retirement::default()
        };
        queue.track(pid);
        assert!(queue.held.is_empty() && queue.last.is_none() && queue.next.is_none());

        // Pin the test process's own network using a one-slot test budget.
        queue.budget = Some(Budget {
            count: 1,
            high_fd: usize::MAX,
        });
        queue.track(pid);
        let full = queue.last.unwrap();
        assert!(queue.draining);
        queue.track(pid);
        assert_eq!(queue.next, Some(full));
        assert_eq!(queue.held.len(), 1);
        assert!(queue.discard());
        assert!(!queue.discard());
    }

    #[test]
    fn keep_retiring_networks_throughout_a_burst() {
        let pid = std::process::id() as libc::pid_t;
        let mut q = Retirement {
            budget: Some(Budget {
                count: 8,
                high_fd: usize::MAX,
            }),
            ..Retirement::default()
        };
        for count in [1, 2, 2, 3, 4, 4] {
            q.track(pid);
            assert_eq!(q.held.len(), count);
        }
    }

    #[test]
    fn a_missing_first_child_does_not_cache_a_negative_probe() {
        let mut queue = Retirement::default();
        queue.track(-1);
        assert!(queue.budget.is_none());
        assert!(queue.held.is_empty());
    }

    #[test]
    fn limits_reserve_process_and_namespace_capacity() {
        assert_eq!(memory_cap(MAX_PINS, 0), 0);
        assert_eq!(memory_cap(MAX_PINS, 127), 0);
        assert_eq!(memory_cap(MAX_PINS, 384), 32);
        assert_eq!(memory_cap(4, 4096), 4);
        assert_eq!(Budget::from_limits(1024, 65536, 65536).count, MAX_PINS);
        assert_eq!(Budget::from_limits(512, 65536, 65536).count, 64);
        assert_eq!(Budget::from_limits(1024, 256, 65536).count, 16);
        assert_eq!(Budget::from_limits(1024, 65536, 512).count, 32);
        for (files, net, users) in [(64, 4096, 4096), (1024, 0, 4096), (1024, 4096, 32)] {
            assert_eq!(Budget::from_limits(files, net, users).count, 0);
        }
    }

    #[test]
    fn admission_errors_release_only_optional_references() {
        for code in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOSPC,
            libc::EUSERS,
            libc::ENOMEM,
        ] {
            let (mut queue, mut peers) = pending(Instant::now(), 2);
            assert!(!queue.on_error(&std::io::Error::from_raw_os_error(libc::ESRCH)));
            assert_eq!(closed(&mut peers), 0);
            assert!(queue.on_error(&std::io::Error::from_raw_os_error(code)));
            assert_eq!(closed(&mut peers), 2);
        }
    }

    #[test]
    fn descriptor_pressure_immediately_reclaims_all_pins() {
        let (mut queue, mut peers) = pending(Instant::now(), 2);
        queue.budget = Some(Budget {
            count: MAX_PINS,
            high_fd: 0,
        });
        queue.track(std::process::id() as libc::pid_t);
        assert_eq!(closed(&mut peers), 2);
        assert!(queue.held.is_empty() && queue.draining && queue.next.is_none());
        assert!(!queue.discard());
    }
}
