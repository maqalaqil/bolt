//! Every container of an API server runs in a cgroup of its own, so that it
//! can be paused or limited at any time. Making and removing one takes longer
//! than the rest of a start may afford, so the server does both while nobody
//! waits for it. Each cgroup serves one container only, because the kernel
//! cannot reset the counters and the cached pages that it leaves behind.
use super::{
    kills, leaf,
    maker::{Maker, Report},
    next_number, parent, remove as remove_all, Group, NESTING,
};
use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

/// Enough for requests that arrive together. Others make their own.
const READY: usize = 4;
/// A server that is never quiet makes the next one at once below this.
const FEWEST: usize = 2;
/// How many to keep at most while the server is never quiet.
const MOST_ENDED: usize = 64;
/// After this many made without a quiet moment, a helper process takes over.
/// That costs less than starting the helper did.
const PRESSED: usize = 32;
/// What the helper keeps ready, and how many requests it gets at once.
const BUSY_READY: usize = 16;
const BATCH: usize = 8;
/// The helper ends when no container has started for this long.
const CALM: Duration = Duration::from_millis(50);
/// Clients usually send their next request sooner. After that the server
/// mostly waits for containers.
pub(crate) const QUIET: Duration = Duration::from_micros(100);

static SERVER: AtomicBool = AtomicBool::new(false);
static POOL: Mutex<Pool> = Mutex::new(Pool {
    ready: Vec::new(),
    ended: VecDeque::new(),
    pressed: 0,
    taken: None,
    maker: None,
});

struct Pool {
    /// No process has ever been in one of these.
    ready: Vec<Group>,
    /// Only to be removed.
    ended: VecDeque<u64>,
    /// How many the server made itself since it was last quiet.
    pressed: usize,
    /// When a container last got one.
    taken: Option<Instant>,
    maker: Option<Maker>,
}

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A bridge container cannot be started again without a cgroup if the kernel
/// refuses one, so find out first.
fn supported() -> bool {
    // Tests of the move need containers that start without a cgroup.
    if cfg!(debug_assertions) && std::env::var_os("BOLT_TEST_MOVE_HELD").is_some() {
        return false;
    }
    // SAFETY: the kernel refuses a size of zero before it reads anything.
    let missing = unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0usize) } < 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS);
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let mut parts = release.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    let version = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    !missing && version >= (5, 7)
}

/// Called once by a server. Other commands end with their container.
pub(crate) fn enable() {
    SERVER.store(supported(), Ordering::Relaxed);
}

pub(super) fn enabled() -> bool {
    SERVER.load(Ordering::Relaxed) && parent::ready()
}

/// A cgroup for a container without limits, if this host offers any. The
/// container starts without one otherwise.
pub(crate) fn take() -> Option<Group> {
    if !enabled() || std::env::var_os("BOLT_TRIAL_OFF").is_some() {
        return None;
    }
    if std::env::var_os("BOLT_TRIAL_NO_JOIN").is_some() {
        let mut pool = pool();
        pool.taken = Some(Instant::now());
        let group = pool.ready.pop().or_else(|| Group::shared().ok())?;
        let number = group.forget();
        pool.ended.push_back(number);
        return None;
    }
    let ready = {
        let mut pool = pool();
        pool.taken = Some(Instant::now());
        pool.ready.pop()
    };
    ready.or_else(|| Group::shared().ok())
}

fn path(number: u64) -> Option<PathBuf> {
    Some(leaf(parent::path().ok()?, std::process::id(), number))
}

/// Returns false if a process that is still exiting keeps it.
fn remove(number: u64) -> bool {
    let Some(path) = path(number) else {
        return true;
    };
    match remove_all(&path, NESTING) {
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return false,
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            eprintln!("bolt: failed to remove cgroup {}: {e}", path.display());
        }
        _ => {}
    }
    true
}

impl Pool {
    /// Take over what the helper has done.
    fn collect(&mut self) {
        let Some(maker) = &mut self.maker else {
            return;
        };
        let Ok(reports) = maker.reports() else {
            return self.dismiss();
        };
        for report in reports {
            match report {
                // It cannot be opened without free descriptors, and then
                // it has been removed again.
                Report::Made(number) => self.ready.extend(Group::made(number)),
                Report::Kept(number) => self.ended.push_back(number),
            }
        }
    }

    /// End the helper. Its open requests may have been done or not.
    fn dismiss(&mut self) {
        if let Some(maker) = self.maker.take() {
            let (making, removing) = maker.end();
            self.ended.extend(making);
            self.ended.extend(removing);
        }
    }

    /// The server has no quiet moment, so let the helper do the work.
    fn delegate(&mut self) {
        let Some(maker) = &mut self.maker else {
            return;
        };
        let coming = self.ready.len() + maker.making();
        let mut make = Vec::new();
        if coming + BATCH <= BUSY_READY {
            make.extend((coming..BUSY_READY).map(|_| next_number()));
        }
        let mut remove = Vec::new();
        if self.ended.len() >= MOST_ENDED && maker.idle_removal() {
            remove.extend(self.ended.drain(..MOST_ENDED / 2));
        }
        if !(make.is_empty() && remove.is_empty()) && maker.ask(&make, &remove).is_err() {
            self.dismiss();
        }
    }

    fn make(&mut self) -> bool {
        let next = Group::shared();
        let made = next.is_ok();
        self.ready.extend(next);
        made
    }
}

/// Called once, as soon as the server can make cgroups.
pub(crate) fn stock() {
    if enabled() {
        // Opens the file now, so that the first container does not wait.
        kills::total();
        while refill(true).is_some() {}
    }
}

/// Called in every round of the server, which is quiet if nobody asked for
/// anything. Does one step at a time, so that nobody waits for long. Returns
/// when to call again at the latest, if there is more to do.
pub(crate) fn refill(quiet: bool) -> Option<Duration> {
    if !enabled() {
        return None;
    }
    let mut pool = pool();
    pool.collect();
    if std::env::var_os("BOLT_TRIAL_HELPER").is_some() {
        if pool.maker.is_none() {
            pool.maker = parent::path().ok().and_then(|p| Maker::start(p).ok());
        }
        if pool.maker.is_some() {
            pool.delegate();
            let busy = pool.maker.as_ref().is_some_and(|m| !m.idle());
            let _ = quiet;
            return (busy || pool.ended.len() >= MOST_ENDED || pool.ready.len() < BUSY_READY)
                .then_some(QUIET);
        }
    }
    if !quiet {
        if pool.maker.is_some() {
            pool.delegate();
        } else if pool.ready.len() < FEWEST {
            pool.pressed += 1;
            if pool.pressed >= PRESSED {
                pool.pressed = 0;
                // Without a helper the server goes on by itself.
                pool.maker = parent::path().ok().and_then(|p| Maker::start(p).ok());
                pool.delegate();
            } else if !pool.make() {
                return None;
            }
        }
        if pool.maker.is_none() && pool.ended.len() > MOST_ENDED {
            pool.remove_one();
        }
        return Some(QUIET);
    }
    pool.remove_one();
    if pool.ready.len() < READY && !pool.make() {
        return None;
    }
    let calm = pool.taken.map_or(CALM, |at| at.elapsed());
    if calm >= CALM {
        if pool.maker.as_ref().is_some_and(Maker::idle) {
            pool.dismiss();
        }
        // More than a server at rest should hold.
        if pool.maker.is_none() && pool.ready.len() > READY {
            let extra = pool.ready.pop().map(Group::forget);
            pool.ended.extend(extra);
        }
    }
    let busy = pool.maker.as_ref().is_some_and(|m| !m.idle());
    if busy || !pool.ended.is_empty() || pool.ready.len() < READY {
        return Some(QUIET);
    }
    pool.pressed = 0;
    (pool.maker.is_some() || pool.ready.len() > READY).then(|| CALM.saturating_sub(calm).max(QUIET))
}

impl Pool {
    fn remove_one(&mut self) {
        // One that a process still keeps goes to the end of the list.
        if let Some(number) = self.ended.pop_front() {
            if !remove(number) {
                self.ended.push_back(number);
            }
        }
    }
}

/// The container has ended, and its client should not wait for the cleanup.
pub(super) fn retire(group: Group) {
    if enabled() {
        pool().ended.push_back(group.forget());
    }
}

/// Nothing runs destructors for a static when the server ends.
pub(crate) fn discard() {
    let mut pool = pool();
    pool.dismiss();
    SERVER.store(false, Ordering::Relaxed);
    for number in std::mem::take(&mut pool.ended) {
        if !remove(number) {
            eprintln!("bolt: cgroup {number} is still in use");
        }
    }
    pool.ready.clear();
}
