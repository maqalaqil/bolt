//! Write records in a process of their own. Creating a file can wait for a
//! busy disk, and the server's only thread serves all clients. Another thread
//! would not do, because the server clones itself to launch containers.
//!
//! Changes arrive in order and outlive a killed server. The next one waits
//! for them, because both processes share the lock.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, Read, Write as _},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(crate) const COMMAND: &str = "__records";
const LOCK: &str = "containers/writing";
/// How long a new server waits for the last changes of a killed one.
const LIMIT: Duration = Duration::from_secs(60);
const NOTICEABLE: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(5);
/// When to offer the rest of the changes again if the disk cannot keep up.
const FULL: Duration = Duration::from_millis(10);
const PROBLEM: Duration = Duration::from_millis(500);
/// For example after the disk was full.
const RETRY: Duration = Duration::from_secs(5);

/// The files of one record are numbered. All paths are within the store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Change {
    Write {
        record: String,
        number: u32,
        body: String,
    },
    /// Delete all but the newest file once the disk has that one.
    Settle {
        record: String,
        oldest: u32,
        newest: u32,
    },
    Delete {
        record: String,
        oldest: u32,
        newest: u32,
    },
}

#[derive(Serialize, Deserialize)]
struct Request {
    /// Report the result under this number, and leave a retry to the client.
    ticket: Option<u64>,
    change: Change,
}

struct Frame {
    ticket: Option<u64>,
    data: Vec<u8>,
}

/// A ticket and whether its change succeeded.
const RESULT: usize = 9;

fn file(record: &str, number: u32) -> PathBuf {
    PathBuf::from(format!("{record}.{number}.json"))
}

/// The server's side.
pub(super) struct Writer {
    store: PathBuf,
    lock: File,
    worker: Option<(UnixStream, Child)>,
    queue: VecDeque<Frame>,
    /// What the worker already has of the first one.
    sent: usize,
    tickets: u64,
    /// The worker has these changes and has not reported a result yet.
    open: Vec<u64>,
    received: Vec<u8>,
}

pub(super) struct Progress {
    /// The worker ended, and nobody knows which changes got lost.
    pub(super) lost: bool,
    pub(super) results: Vec<(u64, bool)>,
}

impl Writer {
    pub(super) fn open(store: &Path) -> Result<Self> {
        let path = store.join(LOCK);
        let lock = crate::api::records::lock_file(&path)?;
        let started = Instant::now();
        let mut reported = false;
        while !crate::api::records::try_lock(&lock)? {
            let waited = started.elapsed();
            ensure!(
                waited < LIMIT,
                "the disk has not taken the changes of an earlier server yet"
            );
            if waited > NOTICEABLE && !reported {
                eprintln!("bolt: waiting for the disk to take the changes of an earlier server");
                reported = true;
            }
            thread::sleep(PAUSE);
        }
        Ok(Self {
            store: store.to_owned(),
            lock,
            worker: None,
            queue: VecDeque::new(),
            sent: 0,
            tickets: 0,
            open: Vec::new(),
            received: Vec::new(),
        })
    }

    /// Return a ticket if the caller wants to hear of the result.
    pub(super) fn submit(&mut self, change: Change, confirm: bool) -> Result<Option<u64>> {
        self.tickets += u64::from(confirm);
        let ticket = confirm.then_some(self.tickets);
        let body = serde_json::to_vec(&Request { ticket, change })?;
        let length = u32::try_from(body.len())?.to_be_bytes();
        let data = [&length, body.as_slice()].concat();
        self.queue.push_back(Frame { ticket, data });
        Ok(ticket)
    }

    /// Wake the caller for a result.
    pub(super) fn watch(&self) -> Option<libc::pollfd> {
        let (worker, _) = self.worker.as_ref().filter(|_| !self.open.is_empty())?;
        Some(super::pollfd(worker.as_raw_fd(), libc::POLLIN))
    }

    /// Hand over what the worker can take now and collect its results.
    pub(super) fn tick(&mut self, timeout: &mut i32) -> Progress {
        let mut progress = Progress {
            lost: false,
            results: Vec::new(),
        };
        let exchanged = match self.flush() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                *timeout = (*timeout).min(FULL.as_millis() as i32);
                self.collect()
            }
            result => result.and_then(|()| self.collect()),
        };
        if let Err(error) = exchanged {
            eprintln!("bolt: writing the container records: {error}");
            *timeout = (*timeout).min(PROBLEM.as_millis() as i32);
            self.sent = 0;
            self.received.clear();
            // Without a worker, everything is still in the queue.
            if let Some((sender, mut child)) = self.worker.take() {
                drop(sender);
                let _ = child.kill();
                let _ = child.try_wait();
                progress.lost = true;
                progress.results = self.open.drain(..).map(|ticket| (ticket, false)).collect();
            }
            return progress;
        }
        while self.received.len() >= RESULT {
            let rest = self.received.split_off(RESULT);
            let result = std::mem::replace(&mut self.received, rest);
            let ticket = result[..8]
                .iter()
                .fold(0, |n, byte| n << 8 | u64::from(*byte));
            self.open.retain(|open| *open != ticket);
            progress.results.push((ticket, result[8] == 1));
        }
        progress
    }

    fn collect(&mut self) -> io::Result<()> {
        let Some((worker, _)) = self.worker.as_mut().filter(|_| !self.open.is_empty()) else {
            return Ok(());
        };
        let mut data = [0; 16 * RESULT];
        match worker.read(&mut data) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                self.received.extend_from_slice(&data[..n]);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        while let Some(frame) = self.queue.front() {
            if self.worker.is_none() {
                self.worker = Some(start(&self.store, &self.lock)?);
            }
            let Some((sender, _)) = &mut self.worker else {
                break;
            };
            // A connected socket never raises SIGPIPE here, because the
            // server ignores it like every Rust program.
            self.sent += sender.write(&frame.data[self.sent..])?;
            if self.sent == frame.data.len() {
                self.sent = 0;
                self.open.extend(frame.ticket);
                self.queue.pop_front();
            }
        }
        Ok(())
    }

    /// Wait until all changes are in the store.
    pub(super) fn finish(&mut self) -> Result<()> {
        if let Some((sender, _)) = &self.worker {
            sender.set_nonblocking(false)?;
        }
        while let Err(error) = self.flush() {
            // A new worker does not wait either.
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error).context("writing the container records");
            }
            let (sender, _) = self.worker.as_ref().context("no worker")?;
            sender.set_nonblocking(false)?;
        }
        let Some((mut sender, _child)) = self.worker.take() else {
            return Ok(());
        };
        sender.shutdown(Shutdown::Write)?;
        // It closes its side then. Its process can still wait for the disk.
        sender.set_nonblocking(false)?;
        // Nobody waits for the last results any more.
        io::copy(&mut sender, &mut io::sink())?;
        Ok(())
    }
}

fn start(store: &Path, lock: &File) -> io::Result<(UnixStream, Child)> {
    let (sender, receiver) = UnixStream::pair()?;
    sender.set_nonblocking(true)?;
    let child = Command::new("/proc/self/exe")
        .arg(COMMAND)
        .env_clear()
        .current_dir(store)
        .stdin(Stdio::from(OwnedFd::from(receiver)))
        // Its copy of the lock.
        .stdout(Stdio::from(lock.try_clone()?))
        .spawn()?;
    Ok((sender, child))
}

/// The worker's side.
#[derive(Default)]
struct Store {
    /// Records that could not be written. Only the last change of each counts,
    /// unless its client was told to try again.
    failed: HashMap<String, Option<Change>>,
    /// Older files that were kept because of that.
    kept: HashMap<String, u32>,
}

impl Store {
    /// Return what has to wait for the disk, for another thread, and whether
    /// the rest succeeded.
    fn apply(&mut self, change: Change, confirm: bool) -> (Option<Change>, bool) {
        let mut done = true;
        let rest = match change {
            Change::Write {
                ref record,
                number,
                ref body,
            } => {
                let path = file(record, number);
                if let Err(error) = write(&path, body) {
                    eprintln!("bolt: writing {path:?}: {error}");
                    done = false;
                    let again = (!confirm).then(|| change.clone());
                    self.failed.insert(record.clone(), again);
                } else {
                    self.failed.remove(record);
                }
                None
            }
            Change::Settle {
                record,
                oldest,
                newest,
            } => {
                let oldest = self.kept.remove(&record).map_or(oldest, |o| o.min(oldest));
                if self.failed.contains_key(&record) {
                    self.kept.insert(record, oldest);
                    return (None, true);
                }
                Some(Change::Settle {
                    record,
                    oldest,
                    newest,
                })
            }
            Change::Delete {
                record,
                oldest,
                newest,
            } => {
                self.failed.remove(&record);
                let oldest = self.kept.remove(&record).map_or(oldest, |o| o.min(oldest));
                done = delete(&record, oldest..=newest);
                None
            }
        };
        (rest, done)
    }

    fn retry(&mut self) {
        for (record, change) in std::mem::take(&mut self.failed) {
            match change {
                Some(change) => drop(self.apply(change, false)),
                None => drop(self.failed.insert(record, None)),
            }
        }
    }
}

fn write(path: &Path, body: &str) -> io::Result<()> {
    // A killed process never leaves a part of a record under this name.
    let staged = path.with_extension("new");
    fs::write(&staged, body)?;
    fs::rename(&staged, path)
}

fn delete(record: &str, numbers: impl Iterator<Item = u32>) -> bool {
    let mut done = true;
    for path in numbers.map(|number| file(record, number)) {
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("bolt: removing {path:?}: {error}");
                done = false;
            }
        }
    }
    done
}

fn settle(change: Change) {
    let Change::Settle {
        record,
        oldest,
        newest,
    } = change
    else {
        return;
    };
    let path = file(&record, newest);
    match File::open(&path).and_then(|newest| newest.sync_data()) {
        // Without the newest one, the container was removed meanwhile.
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            eprintln!("bolt: waiting for {path:?}: {error}");
        }
        _ => drop(delete(&record, oldest..newest)),
    }
}

fn receive(server: &mut UnixStream) -> io::Result<Option<Request>> {
    let mut length = [0; 4];
    match server.read_exact(&mut length) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let mut body = vec![0; u32::from_be_bytes(length) as usize];
    match server.read_exact(&mut body) {
        // The server was killed on the way.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Private entry point. It ends with the server, after the last change. A
/// signal to the whole group must not end it earlier.
pub(crate) fn run() -> Result<i32> {
    let mut server = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    server.peer_addr()?;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: ignoring a signal needs no handler.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
    let (sender, waiting) = mpsc::channel();
    thread::spawn(move || waiting.into_iter().for_each(settle));
    let mut store = Store::default();
    loop {
        let mut event = libc::pollfd {
            fd: server.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let retry = match store.failed.values().any(Option::is_some) {
            true => RETRY.as_millis() as i32,
            false => -1,
        };
        // SAFETY: one valid entry. An interrupted call only retries earlier.
        if unsafe { libc::poll(&mut event, 1, retry) } <= 0 {
            store.retry();
            continue;
        }
        let Some(Request { ticket, change }) = receive(&mut server)? else {
            break;
        };
        let (rest, done) = store.apply(change, ticket.is_some());
        if let Some(rest) = rest {
            sender.send(rest)?;
        }
        if let Some(ticket) = ticket {
            let result = [&ticket.to_be_bytes(), [u8::from(done)].as_slice()].concat();
            // The changes of a killed server still count.
            let _ = server.write_all(&result);
        }
    }
    store.retry();
    // The other thread can still wait for the disk, and this process with it.
    // Neither this server nor the next one has to. The latter starts over.
    // SAFETY: a live descriptor and an integer flag.
    unsafe { libc::flock(io::stdout().as_raw_fd(), libc::LOCK_UN) };
    server.shutdown(Shutdown::Both)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(record: &Path, number: u32) -> Change {
        Change::Write {
            record: record.to_str().unwrap().to_owned(),
            number,
            body: format!("\"{number}\""),
        }
    }

    #[test]
    fn a_full_disk_never_costs_an_older_record() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-writer-{}", std::process::id()));
        fs::create_dir(&base)?;
        let record = base.join("a");
        let name = record.to_str().unwrap().to_owned();
        let mut store = Store::default();
        assert_eq!(store.apply(change(&record, 1), false), (None, true));
        // A directory in the way fails like a full disk.
        let obstacle = base.join("a.2.new");
        fs::create_dir(&obstacle)?;
        assert_eq!(store.apply(change(&record, 2), false), (None, false));
        let step = |oldest, newest| Change::Settle {
            record: name.clone(),
            oldest,
            newest,
        };
        assert_eq!(store.apply(step(1, 2), false), (None, true));
        assert!(file(&name, 1).exists() && !file(&name, 2).exists());

        fs::remove_dir(&obstacle)?;
        store.retry();
        assert!(store.failed.is_empty() && file(&name, 2).exists());
        // The next round includes what was kept.
        assert!(store.apply(change(&record, 3), false).1);
        let due = store.apply(step(2, 3), false).0.unwrap();
        assert_eq!(due, step(1, 3));
        settle(due);
        assert!(!file(&name, 1).exists() && !file(&name, 2).exists());
        assert!(file(&name, 3).exists());

        // Nobody repeats a change whose client was told of the failure. The
        // record before it stays, also when its turn to go has come.
        fs::create_dir(base.join("a.4.new"))?;
        assert_eq!(store.apply(change(&record, 4), true), (None, false));
        fs::remove_dir(base.join("a.4.new"))?;
        store.retry();
        assert_eq!(store.apply(step(3, 4), false), (None, true));
        assert!(file(&name, 3).exists() && !file(&name, 4).exists());

        // Nothing returns after a removal, in whatever order the disk answers.
        assert!(store.apply(change(&record, 5), false).1);
        let late = store.apply(step(3, 5), false).0.unwrap();
        let removal = Change::Delete {
            record: name.clone(),
            oldest: 5,
            newest: 5,
        };
        assert_eq!(store.apply(removal, true), (None, true));
        settle(late);
        assert_eq!(fs::read_dir(&base)?.count(), 0);
        Ok(fs::remove_dir(&base)?)
    }

    #[test]
    fn changes_wait_in_the_server_while_the_worker_is_busy() -> Result<()> {
        let (sender, mut receiver) = UnixStream::pair()?;
        sender.set_nonblocking(true)?;
        let mut writer = Writer {
            store: PathBuf::new(),
            lock: File::open("/dev/null")?,
            worker: Some((sender, Command::new("true").spawn()?)),
            queue: VecDeque::new(),
            sent: 0,
            tickets: 0,
            open: Vec::new(),
            received: Vec::new(),
        };
        let record = Path::new("containers/a");
        let body = "x".repeat(100_000);
        for number in 1..=20 {
            let change = Change::Write {
                record: record.to_str().unwrap().to_owned(),
                number,
                body: body.clone(),
            };
            writer.submit(change, false)?;
        }
        let mut timeout = 500;
        assert!(!writer.tick(&mut timeout).lost);
        assert_eq!(timeout, FULL.as_millis() as i32);
        let reader = thread::spawn(move || -> io::Result<Vec<u32>> {
            let mut numbers = Vec::new();
            while let Some(request) = receive(&mut receiver)? {
                let Change::Write { number, .. } = request.change else {
                    panic!("unexpected change");
                };
                numbers.push(number);
            }
            receiver.shutdown(Shutdown::Both)?;
            Ok(numbers)
        });
        writer.finish()?;
        assert_eq!(reader.join().unwrap()?, (1..=20).collect::<Vec<_>>());
        Ok(())
    }
}
