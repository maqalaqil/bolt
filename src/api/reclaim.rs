//! Delete the files of removed containers outside the API loop. Unmounting an
//! overlay on a disk makes the kernel write back the entire filesystem, which
//! takes milliseconds, and seconds while the disk is busy. Meanwhile new
//! containers can wait for the same disk. So the files go at once, but their
//! mounts in groups that share a write. The helper also unmounts what is left
//! when the server stops, so that nobody has to wait for the disk then.
use crate::{
    exec,
    runtime::{layer::Discarded, occupied, scratch},
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io::{self, Read, Write as _},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub(crate) const COMMAND: &str = "__reclaim";
const IDLE: Duration = Duration::from_millis(320);
const REAP: Duration = Duration::from_millis(5);
/// For deleting files.
const THREADS: usize = 4;
const BACKLOG: usize = 128;
/// For closing mounts. They only wait, and those that wait together share one
/// write.
const CLOSERS: usize = 128;
/// Spread forced drains across more threads to reduce sequential waits.
/// Quiet drains and shutdown still use the smaller budget.
const BUSY_CLOSERS: usize = 256;
/// A group is complete after this time or with this many mounts.
const GATHER: Duration = Duration::from_secs(5);
const GROUP: usize = 12 * CLOSERS;
// Once a burst exceeds the initial budget, limit each drain to two
// closes per thread until there is time to catch up.
const STEADY: usize = 4 * CLOSERS;
const QUIET: Duration = Duration::from_millis(75);
/// Enough to close files.
const STACK: usize = 64 << 10;
/// Sent in place of a directory if only the mount has to go.
const KEEP: &str = "/dev/null";
/// Follows every directory.
const CLOSED: &[u8] = b"C";

#[derive(Default)]
pub(super) struct Reclaimer {
    worker: Option<Worker>,
    // Finishing what it received after its socket was closed.
    finishing: Vec<Child>,
}

struct Worker {
    sender: UnixStream,
    child: Child,
    last: Instant,
}

impl Reclaimer {
    pub(super) fn submit(&mut self, discarded: Discarded) {
        // The container was never launched.
        if fs::symlink_metadata(&discarded.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return;
        }
        if let Err(error) = self.send(&discarded) {
            // A full queue or a failed launch only costs time here.
            eprintln!("bolt: deleting container files in the server: {error:#}");
            self.retire();
            remove(&discarded);
            return;
        }
        // Whoever closes the mount last waits for the disk. The helper does
        // not start before this server has closed its copy.
        drop(discarded);
        if let Some(Worker { sender, .. }) = &mut self.worker {
            if sender.write_all(CLOSED).is_err() {
                // The end of the connection tells it the same.
                self.retire();
            }
        }
    }

    fn send(&mut self, discarded: &Discarded) -> Result<()> {
        let directory = File::open(&discarded.path)?;
        let root = discarded.root.as_ref().unwrap_or(&directory);
        let files = [directory.as_raw_fd(), root.as_raw_fd()];
        let sender = &self.worker()?.sender;
        // The helper reads its socket at once. But this server must not be
        // the one that waits for an earlier server's mount.
        sender.set_nonblocking(discarded.root.is_some())?;
        exec::send_fds_raw(sender, files)
    }

    fn worker(&mut self) -> Result<&mut Worker> {
        if self.worker.is_none() {
            self.worker = Some(Worker::start()?);
        }
        let worker = self.worker.as_mut().context("no helper")?;
        worker.last = Instant::now();
        Ok(worker)
    }

    /// Unmount the layers of a server that stops. Their files stay. They are
    /// as safe as any file that was written a moment ago, and the next server
    /// can mount them at once.
    pub(super) fn release(&mut self, mounts: Vec<File>) {
        if let Err(error) = self.hand_over(&mounts) {
            // What the helper did not get costs time here.
            eprintln!("bolt: unmounting container files in the server: {error:#}");
        }
        unmount(mounts);
    }

    fn hand_over(&mut self, mounts: &[File]) -> Result<()> {
        if mounts.is_empty() {
            return Ok(());
        }
        let keep = File::open(KEEP)?;
        let worker = self.worker()?;
        // There is nothing else left to do for this server.
        worker.sender.set_nonblocking(false)?;
        for mount in mounts {
            exec::send_fds_raw(&worker.sender, [keep.as_raw_fd(), mount.as_raw_fd()])?;
        }
        Ok(())
    }

    pub(super) fn tick(&mut self, now: Instant, timeout: &mut i32) {
        if let Some(worker) = &self.worker {
            let due = worker.last + IDLE;
            if due <= now {
                self.retire();
            } else {
                *timeout = (*timeout).min((due - now).as_millis() as i32 + 1);
            }
        }
        self.finishing
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if !self.finishing.is_empty() {
            *timeout = (*timeout).min(REAP.as_millis() as i32);
        }
    }

    fn retire(&mut self) {
        if let Some(Worker { child, sender, .. }) = self.worker.take() {
            drop(sender);
            self.finishing.push(child);
        }
    }
}

impl Worker {
    fn start() -> Result<Self> {
        let (sender, receiver) = UnixStream::pair()?;
        let child = Command::new("/proc/self/exe")
            .arg(COMMAND)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(receiver)))
            .stdout(Stdio::null())
            .spawn()
            .context("starting the helper")?;
        Ok(Self {
            sender,
            child,
            last: Instant::now(),
        })
    }
}

/// Closing the last reference to a writable layer waits until the disk has its
/// files. Layers that are closed together share that wait.
fn unmount(layers: Vec<File>) {
    close_group(layers, CLOSERS)
}

fn close_group(mut layers: Vec<File>, closers: usize) {
    let share = layers.len().div_ceil(closers).max(1);
    let mut threads = Vec::new();
    while layers.len() > share {
        let part = layers.split_off(layers.len() - share);
        // If no thread can start, the files are closed right here.
        if let Ok(thread) = thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || drop(part))
        {
            threads.push(thread);
        }
    }
    drop(layers);
    for thread in threads {
        let _ = thread.join();
    }
}

/// Delete the files first. Then there is nothing of them left to write back.
/// No process can reach them through our own mount any more. Without one, the
/// files come from an earlier server, whose mount has to go first.
fn remove(discarded: &Discarded) {
    if discarded.root.is_none() {
        if let Err(error) = occupied::released(&discarded.path) {
            // The next server tries again.
            eprintln!("bolt: keeping {:?}: {error:#}", discarded.path);
            return;
        }
    }
    if let Err(error) = scratch::remove(&discarded.path) {
        eprintln!("bolt: removing {:?}: {error}", discarded.path);
    }
}

// An overlay close already requests filesystem writeback. Only ask for a
// separate journal commit after a full deletion queue's worth of work with
// no such close. Only the helper process uses this counter.
#[derive(Default)]
struct Writeback {
    pending: usize,
}

impl Writeback {
    fn removed(&mut self) -> bool {
        self.pending += 1;
        if self.pending < BACKLOG {
            return false;
        }
        self.draining();
        true
    }

    fn draining(&mut self) {
        self.pending = 0;
    }
}

static WRITEBACK: Mutex<Writeback> = Mutex::new(Writeback { pending: 0 });

fn remove_and_flush(discarded: Discarded) -> Option<File> {
    remove(&discarded);
    let mount = discarded.root?;
    // Never queue behind another commit or a group of mount closes.
    if let Ok(mut writeback) = WRITEBACK.try_lock() {
        if writeback.removed() {
            if let Some(shelf) = discarded.path.parent().and_then(|dir| File::open(dir).ok()) {
                let _ = shelf.sync_all();
            }
        }
    }
    Some(mount)
}

// Reserve room for incoming SCM_RIGHTS descriptors and the deletion queues.
// Fall back to immediate close when any of the limits cannot be determined.
fn group_limit(files: usize, free_mib: usize, users: usize) -> usize {
    (files / 4)
        .min(free_mib.saturating_sub(128) / 2)
        .min(users / 8)
        .clamp(1, GROUP)
}

fn capacity() -> usize {
    use super::retirement::{available_mib, quota, soft_limit};
    let free = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|s| available_mib(&s));
    group_limit(
        soft_limit(libc::RLIMIT_NOFILE as _).unwrap_or(0),
        free.unwrap_or(0),
        quota("/proc/sys/user/max_user_namespaces"),
    )
}

/// Mount closers sleep in the kernel together and can all wake on the
/// same journal commit. Keep this burst of runnable threads on one CPU when
/// there are several others available for the API and the containers.
/// Only this dedicated thread and its children inherit the narrower mask.
fn localize_closes() {
    // SAFETY: pid zero selects the current thread. Both masks have the
    // advertised size. Only an in-bounds CPU in the allowed set is used.
    unsafe {
        let mut allowed: libc::cpu_set_t = std::mem::zeroed();
        let size = std::mem::size_of_val(&allowed);
        if libc::sched_getaffinity(0, size, &mut allowed) != 0 || libc::CPU_COUNT(&allowed) < 4 {
            return;
        }
        let cpu = libc::sched_getcpu() as usize;
        if cpu < size * 8 && libc::CPU_ISSET(cpu, &allowed) {
            let mut single: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut single);
            // An unavailable CPU or a denied hint leaves the old mask intact.
            libc::sched_setaffinity(0, size, &single);
        }
    }
}

/// Prefer a quiet interval for disk writeback. A continuous stream must
/// still drain at the resource cap or time limit, even with a full queue.
fn release(mounts: &mpsc::Receiver<File>) {
    let mut ceiling = GROUP;
    while let Ok(first) = mounts.recv() {
        let complete = Instant::now() + GATHER;
        let mut group = vec![first];
        let limit = capacity().min(ceiling);
        while group.len() < limit {
            let left = complete.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let Ok(mount) = mounts.recv_timeout(left.min(QUIET)) else {
                break;
            };
            group.push(mount);
        }
        let next = next_ceiling(group.len(), limit, Instant::now() >= complete);
        let mut draining = WRITEBACK.try_lock().ok();
        if let Some(state) = &mut draining {
            state.draining();
        }
        close_group(group, closing_threads(next));
        drop(draining);
        ceiling = next;
    }
}

// A quiet drain resets the budget even after sustained pressure.
fn closing_threads(next: usize) -> usize {
    if next == STEADY {
        BUSY_CLOSERS
    } else {
        CLOSERS
    }
}

// Reset after a quiet drain. A timeout under continuous traffic is also
// pressure, even if the system cannot produce a full batch in five seconds.
fn next_ceiling(count: usize, limit: usize, expired: bool) -> usize {
    if count >= limit || expired {
        STEADY
    } else {
        GROUP
    }
}

/// Every waiting mount is an open file.
fn raise_file_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls only use this live structure.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur = limit.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Private entry point. The server sends a directory and the mount that uses
/// it, and then says that it has closed its own copies.
/// It can stop before the helper has finished. The next server deletes
/// whatever a killed helper leaves.
pub(crate) fn run() -> Result<i32> {
    let mut receiver = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    receiver.peer_addr()?;
    raise_file_limit();
    let backlog = capacity().min(BACKLOG);
    let (sender, queue) = mpsc::sync_channel::<Discarded>(backlog);
    let queue = Arc::new(Mutex::new(queue));
    let (closing, gathered) = mpsc::sync_channel(backlog);
    let releaser = thread::spawn(move || {
        // Linux threads inherit the scheduling policy of their creator. Keep
        // bulk writeback and its closing threads from preempting API waiters.
        // SAFETY: zero is the priority for SCHED_BATCH, and pid zero selects
        // only this thread. A denied scheduling hint is harmless.
        unsafe {
            let params: libc::sched_param = std::mem::zeroed();
            libc::sched_setscheduler(0, libc::SCHED_BATCH, &params);
        }
        localize_closes();
        release(&gathered)
    });
    let mut threads = Vec::new();
    let mut mounts = Vec::new();
    while let Ok([directory, root]) = exec::receive_fds::<2>(&receiver) {
        let path = fs::read_link(format!("/proc/self/fd/{}", directory.as_raw_fd()))?;
        if path.as_os_str() == KEEP {
            // The server still has its own copies. It closes them before the
            // socket, or it would be the one that waits.
            mounts.push(root.into());
            continue;
        }
        drop(directory);
        ensure!(scratch::is_retained(&path), "unexpected directory {path:?}");
        // Without a mount the server sends the directory twice.
        let mount = fs::read_link(format!("/proc/self/fd/{}", root.as_raw_fd()))? != path;
        // At the end of the connection the server has closed everything, too.
        let closed = receiver.read(&mut [0])?;
        debug_assert!(closed <= CLOSED.len());
        sender.send(Discarded {
            path,
            root: mount.then(|| root.into()),
        })?;
        if threads.len() < THREADS {
            let queue = queue.clone();
            let closing = closing.clone();
            threads.push(thread::spawn(move || loop {
                let next = match queue.lock() {
                    Ok(queue) => queue.recv(),
                    Err(_) => return,
                };
                match next {
                    Ok(discarded) => {
                        if let Some(mount) = remove_and_flush(discarded) {
                            // Without a receiver it closes right here.
                            let _ = closing.send(mount);
                        }
                    }
                    Err(_) => return,
                }
            }));
        }
    }
    drop(sender);
    unmount(mounts);
    for thread in threads {
        // A failed deletion was already reported.
        let _ = thread.join();
    }
    drop(closing);
    let _ = releaser.join();
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writeback_respects_the_tightest_budget() {
        assert_eq!(group_limit(65536, 8192, 65536), GROUP);
        assert_eq!(group_limit(128, 8192, 65536), 32);
        assert_eq!(group_limit(65536, 256, 65536), 64);
        assert_eq!(group_limit(65536, 8192, 128), 16);
        assert_eq!(group_limit(0, 0, 0), 1);
    }

    #[test]
    fn sustained_drains_shrink_until_traffic_subsides() {
        assert_eq!(next_ceiling(GROUP, GROUP, false), STEADY);
        assert_eq!(next_ceiling(STEADY, STEADY, false), STEADY);
        assert_eq!(next_ceiling(3, STEADY, true), STEADY);
        assert_eq!(next_ceiling(3, STEADY, false), GROUP);
        assert_eq!(closing_threads(STEADY), BUSY_CLOSERS);
        assert_eq!(closing_threads(GROUP), CLOSERS);
    }

    #[test]
    fn directory_commits_coalesce_with_mount_writeback() {
        let mut state = Writeback::default();
        assert!((1..BACKLOG).all(|_| !state.removed()));
        state.draining();
        assert!((1..BACKLOG).all(|_| !state.removed()));
        assert!(state.removed());
        assert!(!state.removed());
    }

    #[test]
    fn closure_affinity_is_local_to_the_helper_and_never_widens() {
        fn mask() -> Option<Vec<usize>> {
            // SAFETY: the kernel fills a local cpu_set_t and we inspect only its bits.
            unsafe {
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                let bytes = std::mem::size_of_val(&set);
                (libc::sched_getaffinity(0, bytes, &mut set) == 0).then(|| {
                    (0..bytes * 8)
                        .filter(|&i| libc::CPU_ISSET(i, &set))
                        .collect()
                })
            }
        }

        let Some(parent) = mask() else { return };
        let initial = parent.clone();
        thread::spawn(move || {
            localize_closes();
            let active = mask().unwrap();
            // An unavailable hint leaves the original mask unchanged.
            if active != initial {
                assert!(initial.len() >= 4);
                assert_eq!(active.len(), 1);
                assert!(initial.contains(&active[0]));
            }
            assert_eq!(thread::spawn(mask).join().unwrap().unwrap(), active);
        })
        .join()
        .unwrap();
        assert_eq!(mask().unwrap(), parent);
    }

    #[test]
    fn disconnect_drains_every_descriptor() {
        let (tx, rx) = mpsc::channel();
        let (mut reader, writer) = UnixStream::pair().unwrap();
        for _ in 0..(CLOSERS + 1) {
            tx.send(File::from(OwnedFd::from(writer.try_clone().unwrap())))
                .unwrap();
        }
        drop(writer);
        drop(tx);
        release(&rx);
        // Another test can fork while we hold the writer. Its CLOEXEC copy
        // delays EOF until exec even after our last close. Bound the wait
        // so a leaked descriptor still fails this test.
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }
}
