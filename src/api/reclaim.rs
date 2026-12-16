//! Delete the files of removed containers outside the API loop. Unmounting an
//! overlay on a disk makes the kernel write back the entire filesystem, which
//! takes milliseconds, and seconds while the disk is busy. Several of these
//! wait for the same write in parallel. The helper also unmounts what is left
//! when the server stops, so that nobody has to wait for the disk then. And it
//! deletes replaced records, after the disk has received the newer ones.
use super::records;
use crate::{
    exec,
    runtime::{layer::Discarded, occupied, scratch},
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub(crate) const COMMAND: &str = "__reclaim";
const IDLE: Duration = Duration::from_millis(40);
const REAP: Duration = Duration::from_millis(5);
const THREADS: usize = 16;
/// Sent in place of a directory if only the mount has to go.
const KEEP: &str = "/dev/null";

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
        if let Err(error) = self.send(&discarded) {
            // A full queue or a failed launch only costs time here.
            eprintln!("bolt: deleting container files in the server: {error:#}");
            self.worker = None;
            remove(discarded);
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

    /// Delete a record as soon as the disk has the newer one.
    pub(super) fn replace(&mut self, old: &File, new: &File) -> Result<()> {
        let sender = &self.worker()?.sender;
        sender.set_nonblocking(true)?;
        let sent = exec::send_fds_raw(sender, [old.as_raw_fd(), new.as_raw_fd()]);
        if sent.is_err() {
            self.worker = None;
        }
        sent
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
fn unmount(mut layers: Vec<File>) {
    let share = layers.len().div_ceil(THREADS).max(1);
    let mut threads = Vec::new();
    while layers.len() > share {
        let part = layers.split_off(layers.len() - share);
        // If no thread can start, the files are closed right here.
        if let Ok(thread) = thread::Builder::new().spawn(move || drop(part)) {
            threads.push(thread);
        }
    }
    drop(layers);
    for thread in threads {
        let _ = thread.join();
    }
}

enum Work {
    Discard(Discarded),
    Replace { old: PathBuf, new: File },
}

impl Work {
    fn run(self) {
        match self {
            Work::Discard(discarded) => remove(discarded),
            Work::Replace { old, new } => {
                let replaced = new.sync_data().and_then(|()| fs::remove_file(&old));
                if let Err(error) = replaced {
                    // The container can be gone by now, with all its records.
                    if error.kind() != io::ErrorKind::NotFound {
                        eprintln!("bolt: replacing {old:?}: {error}");
                    }
                }
            }
        }
    }
}

/// Delete the files first. Then there is nothing of them left to write back.
/// No process can reach them through our own mount any more. Without one, the
/// files come from an earlier server, whose mount has to go first.
fn remove(discarded: Discarded) {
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
    drop(discarded.root);
}

/// Private entry point. The server sends a directory and the mount that uses
/// it, and has closed its own copy of both by the time the files are deleted.
/// It can stop before the helper has finished. The next server deletes
/// whatever a killed helper leaves.
pub(crate) fn run() -> Result<i32> {
    let receiver = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    receiver.peer_addr()?;
    let (sender, queue) = mpsc::channel::<Work>();
    let queue = Arc::new(Mutex::new(queue));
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
        let parent = path.parent().and_then(|p| p.file_name());
        drop(directory);
        sender.send(if parent == Some(records::CONTAINERS.as_ref()) {
            Work::Replace {
                old: path,
                new: root.into(),
            }
        } else {
            ensure!(
                parent == Some(scratch::RETAINED.as_ref()),
                "unexpected directory {path:?}"
            );
            // Without a mount the server sends the directory twice.
            let mount = fs::read_link(format!("/proc/self/fd/{}", root.as_raw_fd()))? != path;
            Work::Discard(Discarded {
                path,
                root: mount.then(|| root.into()),
            })
        })?;
        if threads.len() < THREADS {
            let queue = queue.clone();
            threads.push(thread::spawn(move || loop {
                let next = match queue.lock() {
                    Ok(queue) => queue.recv(),
                    Err(_) => return,
                };
                match next {
                    Ok(work) => work.run(),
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
    Ok(0)
}
