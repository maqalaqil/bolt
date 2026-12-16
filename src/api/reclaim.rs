//! Delete the files of removed containers outside the API loop. Unmounting an
//! overlay on a disk makes the kernel write back the entire filesystem, which
//! takes milliseconds. Several of these wait for the same write in parallel.
use crate::{
    exec,
    runtime::{layer::Discarded, scratch},
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io,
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
const IDLE: Duration = Duration::from_millis(40);
const REAP: Duration = Duration::from_millis(5);
const THREADS: usize = 16;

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
        if self.worker.is_none() {
            self.worker = Some(Worker::start()?);
        }
        let worker = self.worker.as_mut().context("no helper")?;
        worker.last = Instant::now();
        let root = discarded.root.as_ref().unwrap_or(&directory);
        exec::send_fds_raw(&worker.sender, [directory.as_raw_fd(), root.as_raw_fd()])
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

/// Another server may open this store next. Leave no work unfinished.
impl Drop for Reclaimer {
    fn drop(&mut self) {
        self.retire();
        for child in &mut self.finishing {
            let _ = child.wait();
        }
    }
}

impl Worker {
    fn start() -> Result<Self> {
        let (sender, receiver) = UnixStream::pair()?;
        sender.set_nonblocking(true)?;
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

/// Delete the files first. Then there is nothing of them left to write back.
fn remove(discarded: Discarded) {
    if let Err(error) = scratch::remove(&discarded.path) {
        eprintln!("bolt: removing {:?}: {error}", discarded.path);
    }
    drop(discarded.root);
}

/// Private entry point. The server sends a directory and the mount that uses
/// it, and has closed its own copy of both by the time the files are deleted.
pub(crate) fn run() -> Result<i32> {
    let receiver = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    receiver.peer_addr()?;
    let (sender, queue) = mpsc::channel::<Discarded>();
    let queue = Arc::new(Mutex::new(queue));
    let mut threads = Vec::new();
    while let Ok([directory, root]) = exec::receive_fds::<2>(&receiver) {
        let path = fs::read_link(format!("/proc/self/fd/{}", directory.as_raw_fd()))?;
        ensure!(
            path.parent().and_then(|p| p.file_name()) == Some(scratch::RETAINED.as_ref()),
            "unexpected directory {path:?}"
        );
        drop(directory);
        sender.send(Discarded {
            path,
            root: Some(root.into()),
        })?;
        if threads.len() < THREADS {
            let queue = queue.clone();
            threads.push(thread::spawn(move || loop {
                let next = match queue.lock() {
                    Ok(queue) => queue.recv(),
                    Err(_) => return,
                };
                match next {
                    Ok(discarded) => remove(discarded),
                    Err(_) => return,
                }
            }));
        }
    }
    drop(sender);
    for thread in threads {
        // A failed deletion was already reported.
        let _ = thread.join();
    }
    Ok(0)
}
