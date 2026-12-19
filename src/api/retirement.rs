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
// Require a full rolling sample of offline starts before speculating.
const MIN_STARTS: u8 = 8;
const MIN_STANDBY: usize = 8;
// Leave a small queue of ready roots beyond the eight in-flight
// preparations. Large batches also cause a burst of teardown on expiry.
const MAX_STANDBY: usize = 12;
// Loopback-only jobs have no tunnel teardown. Under repeated turnover
// keep extra ready roots, without increasing parallel preparation.
const MAX_LOOPBACK: usize = 32;
// Loopback-only kernels need no tunnel drain. Keep a small reserve across
// intermittent requests without changing tunnel pacing or rearm behavior.
const LOOPBACK_STARTS: u8 = 4;
pub(super) const LOOPBACK_IDLE: Duration = Duration::from_millis(350);
const SETUP_COST: Duration = Duration::from_micros(100);
const TUNNEL_SETUP_COST: Duration = Duration::from_micros(350);

#[derive(Default)]
pub(super) struct Retirement {
    budget: Option<Budget>,
    held: Vec<File>,
    last: Option<Instant>,
    next: Option<Instant>,
    draining: bool,
    deferred: u8,
    starts: u8,
    turnover: bool,
    gaps: u8,
    discarded: bool,
    slow_launches: u8,
}

#[derive(Clone, Copy, Default)]
struct Budget {
    loopback_only: bool,
    count: usize,
    high_fd: usize,
}

// A controller may be enabled only at an ancestor. Missing controls and
// "max" impose no limit, but a finite limit needs a readable usage counter.
fn cgroup_free(root: &Path, groups: &str, limit: &str, current: &str) -> Option<usize> {
    let Some(path) = groups.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Some(usize::MAX);
    };
    let mut dir = root.to_path_buf();
    for segment in Path::new(path.strip_prefix('/')?).components() {
        let Component::Normal(name) = segment else {
            return None;
        };
        dir.push(name);
    }
    let mut free = usize::MAX;
    loop {
        match fs::read_to_string(dir.join(limit)) {
            Ok(limit) if limit.trim() != "max" => {
                let max = limit.trim().parse::<usize>().ok()?;
                let used = fs::read_to_string(dir.join(current)).ok()?;
                free = free.min(max.saturating_sub(used.trim().parse().ok()?));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
            _ => {}
        }
        if dir == root {
            break;
        }
        dir.pop();
    }
    Some(free)
}

// Host MemAvailable is only an upper bound for a service in a cgroup.
pub(super) fn available_mib(groups: &str) -> Option<usize> {
    let mem = fs::read_to_string("/proc/meminfo").ok()?;
    let mib = mem
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<usize>()
        .ok()?
        / 1024;
    let free = cgroup_free(
        Path::new("/sys/fs/cgroup"),
        groups,
        "memory.max",
        "memory.current",
    )?;
    Some(mib.min(free >> 20))
}

fn memory_cap(slots: usize, mib: usize) -> usize {
    if mib < 128 {
        0
    } else {
        slots.min(mib / 12)
    }
}

fn standby_cap(slots: usize, ceiling: usize) -> usize {
    if slots < MIN_STANDBY {
        0
    } else {
        slots.min(ceiling)
    }
}

pub(super) fn quota(path: &str) -> usize {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

// The resource argument is signed on musl and unsigned on glibc.
pub(super) fn soft_limit(resource: u32) -> Option<usize> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes the supplied rlimit on success.
    if unsafe { libc::getrlimit(resource as _, &mut limit) } != 0 {
        return None;
    }
    Some(limit.rlim_cur as usize)
}

struct StandbyLimits {
    files: usize,
    open: usize,
    nproc: usize,
    free_pids: usize,
    namespaces: usize,
    free_mib: usize,
}

impl StandbyLimits {
    fn detect() -> Option<Self> {
        let groups = fs::read_to_string("/proc/self/cgroup").ok()?;
        let open = fs::read_dir("/proc/self/fd")
            .ok()?
            .try_fold(0, |n, entry| entry.ok().map(|_| n + 1))?;
        let namespaces = [
            "/proc/sys/user/max_user_namespaces",
            "/proc/sys/user/max_net_namespaces",
            "/proc/sys/user/max_mnt_namespaces",
            "/proc/sys/user/max_pid_namespaces",
            "/proc/sys/user/max_uts_namespaces",
            "/proc/sys/user/max_ipc_namespaces",
        ]
        .into_iter()
        .map(quota)
        .min()?;
        Some(Self {
            files: soft_limit(libc::RLIMIT_NOFILE as _)?,
            open,
            nproc: soft_limit(libc::RLIMIT_NPROC as _)?,
            free_pids: cgroup_free(
                Path::new("/sys/fs/cgroup"),
                &groups,
                "pids.max",
                "pids.current",
            )?,
            namespaces,
            free_mib: available_mib(&groups)?,
        })
    }

    fn capacity(&self) -> usize {
        // A parked child uses a socket and usually a pidfd. Leave at least
        // 64 descriptors for API traffic and half the remaining slots free.
        // NPROC is shared across the real UID, whose full usage may be
        // invisible here. Limit our share and back off on clone EAGAIN.
        let free_files = self.files.saturating_sub(self.open).saturating_sub(64);
        standby_cap(
            (self.files / 32)
                .min(self.namespaces / 64)
                .min(free_files / 4)
                .min(self.nproc / 8)
                .min(self.free_pids / 4)
                .min(self.free_mib.saturating_sub(256) / 24),
            MAX_LOOPBACK,
        )
    }
}

impl Budget {
    fn loopback_only(links: &str) -> bool {
        let mut names = links
            .lines()
            .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim()));
        names.next() == Some("lo") && names.next().is_none()
    }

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
            return Some(Self {
                loopback_only: Self::loopback_only(&links),
                ..Self::default()
            });
        }
        // A netns also keeps its owning user namespace alive. Do not
        // consume a large fraction of either per-user namespace quota.
        let mut budget = Self::from_limits(
            soft_limit(libc::RLIMIT_NOFILE as _).unwrap_or(0),
            quota("/proc/sys/user/max_net_namespaces"),
            quota("/proc/sys/user/max_user_namespaces"),
        );
        // On LinuxKit a retained network used about 0.65 MiB of slab.
        // Allow one per 12 MiB of headroom, and skip small environments.
        let mib = fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|groups| available_mib(&groups));
        budget.count = memory_cap(budget.count, mib.unwrap_or(0));
        Some(budget)
    }

    fn from_limits(soft: usize, net: usize, user: usize) -> Self {
        let slots = (soft / 8).min(net / 16).min(user / 16);
        Self {
            loopback_only: false,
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
    pub(super) fn loopback_only(&self) -> bool {
        self.budget.is_some_and(|b| b.loopback_only)
    }

    // A series of long-lived services may start together without needing
    // replacement workers. Only shorten the warm-up after actual turnover.
    pub(super) fn removed_offline(&mut self) {
        self.turnover = true;
    }

    // Distinguish an intermittent stream from a single scheduling stall.
    // Forget gaps as soon as the last eight offline starts are dense again.
    pub(super) fn intermittent(&self) -> bool {
        self.loopback_only() && self.gaps.count_ones() >= 2
    }

    // Called for every admission. Only the refill path probes the OS.
    pub(super) fn standby_capacity(&self, now: Instant) -> usize {
        let (starts, idle) = if self.loopback_only() {
            (
                if self.turnover {
                    LOOPBACK_STARTS
                } else {
                    MIN_STARTS
                },
                LOOPBACK_IDLE,
            )
        } else {
            (MIN_STARTS, QUIET)
        };
        if !self.draining
            || self.discarded
            || self.starts < starts
            || self
                .last
                .is_none_or(|last| now.duration_since(last) >= idle)
        {
            return 0;
        }
        if self.loopback_only() {
            // Keep a few ready roots beyond the in-flight preparations
            // while a directory sync briefly holds up new mounts.
            return if self.turnover {
                MAX_LOOPBACK
            } else {
                MAX_STANDBY
            };
        }
        self.budget
            .map_or(0, |b| standby_cap(b.count / 4, MAX_STANDBY))
    }

    pub(super) fn refresh_standby_budget(&self) -> usize {
        let ceiling = self.standby_capacity(Instant::now());
        if ceiling == 0 {
            return 0;
        }
        StandbyLimits::detect().map_or(0, |limits| ceiling.min(limits.capacity()))
    }

    fn record_start(&mut self, now: Instant) {
        let rearm = if self.loopback_only() {
            LOOPBACK_IDLE
        } else {
            REARM
        };
        if self
            .last
            .is_none_or(|last| now.duration_since(last) >= rearm)
            && self.held.is_empty()
        {
            self.draining = false;
            self.deferred = 0;
            self.starts = 0;
            self.turnover = false;
            self.gaps = 0;
            self.discarded = false;
            self.slow_launches = 0;
        }
        let gap = self
            .last
            .is_some_and(|last| (QUIET..rearm).contains(&now.duration_since(last)));
        self.gaps = (self.gaps << 1) | u8::from(gap);
        self.starts = self.starts.saturating_add(1);
        self.last = Some(now);
    }

    // Two expensive foreground launches in the last eight
    // eligible jobs are an early sign that setup is blocking the API loop.
    // Move to the existing gradual drain, without waiting out the full
    // retention window. No background work for short bursts or quiet hosts.
    pub(super) fn observe_launch(&mut self, elapsed: Duration) {
        // Even with only lo, allocating a private network in clone can
        // block the sole API thread. Let single-use workers do it during
        // a sustained, costly burst. No networks are pinned in this mode.
        if self.loopback_only() {
            if !self.draining && !self.discarded {
                self.slow_launches = (self.slow_launches << 1) | u8::from(elapsed >= SETUP_COST);
                self.draining =
                    self.starts >= LOOPBACK_STARTS && self.slow_launches.count_ones() >= 2;
            }
            return;
        }
        if self.draining
            || self.held.is_empty()
            || self
                .budget
                .is_none_or(|b| standby_cap(b.count / 4, MAX_STANDBY) == 0)
        {
            return;
        }
        self.slow_launches = (self.slow_launches << 1) | u8::from(elapsed >= TUNNEL_SETUP_COST);
        if self.starts >= MIN_STARTS && self.slow_launches.count_ones() >= 2 {
            self.draining = true;
            self.next = self.next.min(self.last);
        }
    }

    pub(super) fn track(&mut self, pid: libc::pid_t) {
        if self.budget.is_none() {
            self.budget = Budget::detect(pid);
        }
        let Some(budget) = self.budget else { return };
        if budget.count == 0 {
            if budget.loopback_only {
                self.record_start(Instant::now());
            }
            return;
        }
        let now = Instant::now();
        self.record_start(now);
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
        super::standby::pressure(err) && self.discard()
    }

    pub(super) fn discard(&mut self) -> bool {
        let freed = !self.held.is_empty();
        self.held.clear();
        self.next = None;
        self.draining = true;
        self.discarded = true;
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
    fn loopback_preparation_requires_positive_probe_and_repeated_cost() {
        let links = "Inter-| Receive | Transmit\n face |bytes\n    lo: 0 0 0\n";
        assert!(Budget::loopback_only(links));
        assert!(!Budget::loopback_only(""));
        assert!(!Budget::loopback_only(&format!("{links} sit0: 0 0 0")));
        assert!(!Budget::loopback_only(&format!("{links} eth0: 0 0 0")));
        let now = Instant::now();
        let mut q = Retirement {
            budget: Some(Budget {
                loopback_only: true,
                ..Budget::default()
            }),
            ..Retirement::default()
        };
        for _ in 1..LOOPBACK_STARTS {
            q.record_start(now);
            q.observe_launch(Duration::ZERO);
        }
        q.record_start(now);
        q.observe_launch(SETUP_COST);
        assert_eq!(q.standby_capacity(now), 0);
        q.record_start(now);
        q.observe_launch(SETUP_COST);
        assert_eq!(q.standby_capacity(now), 0);
        q.removed_offline();
        assert_eq!(q.standby_capacity(now), MAX_LOOPBACK);
        assert!(q.held.is_empty() && q.next.is_none());
        assert_eq!(
            q.standby_capacity(now + Duration::from_millis(150)),
            MAX_LOOPBACK
        );
        assert_eq!(q.standby_capacity(now + LOOPBACK_IDLE), 0);
        q.discard();
        assert_eq!(q.standby_capacity(now), 0);
        q.record_start(now + LOOPBACK_IDLE);
        assert_eq!(q.standby_capacity(now + LOOPBACK_IDLE), 0);
        assert!(!q.discarded && !q.draining && !q.turnover);

        let mut at = now + LOOPBACK_IDLE;
        for expected in [false, true] {
            at += Duration::from_millis(120);
            q.record_start(at);
            assert_eq!(q.intermittent(), expected);
        }
        for _ in 0..8 {
            at += Duration::from_millis(1);
            q.record_start(at);
        }
        assert!(!q.intermittent());
    }

    #[test]
    fn launch_pressure_advances_drain_only_for_a_sustained_burst() {
        let now = Instant::now();
        let (mut queue, mut peers) = pending(now, 3);
        queue.budget = Some(Budget::from_limits(1024, 65536, 65536));
        let slow = TUNNEL_SETUP_COST;
        let fast = slow - Duration::from_nanos(1);
        for _ in 1..MIN_STARTS {
            queue.record_start(now);
            queue.observe_launch(slow);
        }
        assert!(!queue.draining);
        assert_eq!(queue.next, Some(now + WINDOW));
        queue.record_start(now);
        queue.observe_launch(fast);
        assert_eq!(queue.next, Some(now));
        assert_eq!(queue.standby_capacity(now), MAX_STANDBY);
        queue.tick(now, &mut 500);
        assert_eq!(closed(&mut peers), 1);
        queue.record_start(now);
        queue.observe_launch(slow);
        assert_eq!(queue.next, Some(now + STEP));
        queue.tick(now + QUIET, &mut 500);
        assert_eq!(closed(&mut peers), 3);
        queue.record_start(now + REARM);
        assert_eq!(queue.slow_launches, 0);
        assert!(!queue.draining);
    }

    #[test]
    fn isolated_slow_launches_and_small_hosts_keep_the_normal_window() {
        let now = Instant::now();
        let slow = TUNNEL_SETUP_COST;
        let (mut queue, _peers) = pending(now, 3);
        queue.starts = MIN_STARTS;
        queue.budget = Some(Budget::from_limits(128, 65536, 65536));
        queue.observe_launch(slow);
        queue.observe_launch(slow);
        assert!(!queue.draining);
        queue.budget = Some(Budget::from_limits(1024, 65536, 65536));
        queue.observe_launch(slow);
        for _ in 0..7 {
            queue.observe_launch(Duration::ZERO);
        }
        queue.observe_launch(slow);
        assert!(!queue.draining);
        assert_eq!(queue.next, Some(now + WINDOW));
        for _ in 0..6 {
            queue.observe_launch(Duration::ZERO);
        }
        queue.observe_launch(slow);
        assert!(queue.draining);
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
            loopback_only: false,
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
                loopback_only: false,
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
    fn standby_requires_sustained_activity_and_a_large_enough_pin_budget() {
        let now = Instant::now();
        let mut queue = Retirement {
            budget: Some(Budget::from_limits(1024, 65536, 65536)),
            ..Retirement::default()
        };
        for _ in 1..MIN_STARTS {
            queue.record_start(now);
        }
        queue.draining = true;
        assert_eq!(queue.standby_capacity(now), 0);
        queue.record_start(now);
        queue.draining = false;
        assert_eq!(queue.standby_capacity(now), 0);
        queue.draining = true;
        assert_eq!(queue.standby_capacity(now), MAX_STANDBY);
        assert_eq!(
            queue.standby_capacity(now + QUIET - Duration::from_nanos(1)),
            MAX_STANDBY
        );
        assert_eq!(queue.standby_capacity(now + QUIET), 0);
        for _ in 0..=u8::MAX {
            queue.record_start(now);
        }
        assert_eq!(queue.standby_capacity(now), MAX_STANDBY);
        for (count, expected) in [(64, MAX_STANDBY), (40, 10), (32, 8), (31, 0), (0, 0)] {
            queue.budget = Some(Budget {
                loopback_only: false,
                count,
                high_fd: 1024,
            });
            assert_eq!(queue.standby_capacity(now), expected);
        }
        queue.budget = None;
        assert_eq!(queue.standby_capacity(now), 0);
    }

    #[test]
    fn pressure_blocks_standby_even_after_the_last_pin_was_released() {
        let now = Instant::now();
        let mut queue = Retirement {
            budget: Some(Budget::from_limits(1024, 65536, 65536)),
            starts: MIN_STARTS,
            draining: true,
            last: Some(now),
            ..Retirement::default()
        };
        assert_eq!(queue.standby_capacity(now), MAX_STANDBY);
        assert!(!queue.on_error(&std::io::Error::from_raw_os_error(libc::EAGAIN)));
        assert_eq!(queue.standby_capacity(now), 0);
        let busy = now + REARM - Duration::from_nanos(1);
        queue.record_start(busy);
        assert!(queue.discarded);
        assert_eq!(queue.standby_capacity(busy), 0);
        assert_eq!(queue.refresh_standby_budget(), 0);
        queue.record_start(busy + REARM);
        assert!(!queue.discarded && !queue.draining);
        assert_eq!(queue.starts, 1);
        assert_eq!(queue.standby_capacity(busy + REARM), 0);
    }

    #[test]
    fn standby_reserves_room_for_foreground_work() {
        let mut limits = StandbyLimits {
            files: 1024,
            open: 4,
            nproc: 1024,
            free_pids: usize::MAX,
            namespaces: 65536,
            free_mib: 2048,
        };
        // Make each resource the tightest bound in turn.
        assert_eq!(limits.capacity(), MAX_LOOPBACK);
        limits.free_mib = 256 + 24 * 18;
        assert_eq!(limits.capacity(), 18);
        limits.free_mib = 256 + 24 * 11;
        assert_eq!(limits.capacity(), 11);
        limits.namespaces = 64 * 10;
        assert_eq!(limits.capacity(), 10);
        limits.nproc = 8 * 9;
        assert_eq!(limits.capacity(), 9);
        limits.free_pids = 4 * 8;
        assert_eq!(limits.capacity(), MIN_STANDBY);
        limits.free_pids -= 1;
        assert_eq!(limits.capacity(), 0);
        limits.free_pids = usize::MAX;
        limits.files = 8 * 32;
        assert_eq!(limits.capacity(), MIN_STANDBY);
        limits.files -= 1;
        assert_eq!(limits.capacity(), 0);
        limits.files = 320;
        limits.open = 224;
        assert_eq!(limits.capacity(), MIN_STANDBY);
        limits.open += 1;
        assert_eq!(limits.capacity(), 0);
        limits.open = 4;
        limits.free_mib = 447;
        assert_eq!(limits.capacity(), 0);
        limits.free_mib = 448;
        assert_eq!(limits.capacity(), MIN_STANDBY);
        limits.free_pids = 31;
        assert_eq!(limits.capacity(), 0);
    }

    #[test]
    fn cgroup_headroom_uses_the_tightest_visible_ancestor() {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!("bolt-headroom-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let service = root.join("service");
        let leaf = service.join("worker");
        fs::create_dir_all(&leaf).unwrap();
        let groups = "0::/service/worker\n";
        let free = || cgroup_free(&root, groups, "pids.max", "pids.current");
        assert_eq!(free(), Some(usize::MAX));
        fs::write(root.join("pids.max"), "128\n").unwrap();
        fs::write(root.join("pids.current"), "96\n").unwrap();
        fs::write(leaf.join("pids.max"), "max\n").unwrap();
        assert_eq!(free(), Some(32));
        fs::write(service.join("pids.max"), "100\n").unwrap();
        assert_eq!(free(), None);
        fs::write(service.join("pids.current"), "90\n").unwrap();
        assert_eq!(free(), Some(10));
        fs::write(service.join("pids.current"), "101\n").unwrap();
        assert_eq!(free(), Some(0));
        fs::write(service.join("pids.current"), "invalid").unwrap();
        assert_eq!(free(), None);
        assert_eq!(
            cgroup_free(&root, "0::/../outside", "pids.max", "pids.current"),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn admission_errors_release_only_optional_references() {
        for code in [
            libc::EAGAIN,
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
            loopback_only: false,
            count: MAX_PINS,
            high_fd: 0,
        });
        queue.track(std::process::id() as libc::pid_t);
        assert_eq!(closed(&mut peers), 2);
        assert!(queue.held.is_empty() && queue.draining && queue.next.is_none());
        assert!(!queue.discard());
    }
}
