//! Containers on disk: one private directory each, with a description and,
//! until the program starts, the pipe on which its process waits.
use super::sys::{self, c, check};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const STATE: &str = "state.json";
const PIPE: &str = "start";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Creating,
    Created,
    Running,
    Stopped,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Created => "created",
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Record {
    pub pid: libc::pid_t,
    /// The start time of the process, because PIDs are used again.
    pub started: u64,
    pub bundle: PathBuf,
    pub rootfs: PathBuf,
    pub created: String,
    pub annotations: BTreeMap<String, String>,
    /// The configuration has a program to start.
    pub program: bool,
    pub private_pids: bool,
}

pub(super) struct Container {
    pub id: String,
    dir: PathBuf,
    pub record: Option<Record>,
    // Held from opening to the end of one command.
    _lock: File,
}

#[derive(Debug)]
struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "container {:?} does not exist", self.0)
    }
}

impl std::error::Error for Missing {}

pub(super) fn missing(error: &anyhow::Error) -> bool {
    error.is::<Missing>()
}

pub(super) fn default_root() -> Result<PathBuf> {
    // SAFETY: geteuid has no arguments or failure mode.
    let uid = unsafe { libc::geteuid() };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty());
    match runtime {
        Some(dir) => Ok(PathBuf::from(dir).join(super::PROGRAM)),
        None if uid == 0 => Ok(Path::new("/run").join(super::PROGRAM)),
        None => bail!("set XDG_RUNTIME_DIR or pass --root"),
    }
}

/// The same names that runc accepts. They are also names of directories.
fn validate(id: &str) -> Result<()> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"_+-.".contains(&b);
    ensure!(
        (1..=255).contains(&id.len()) && id.bytes().all(allowed) && id != "." && id != "..",
        "invalid container ID {id:?}"
    );
    Ok(())
}

fn lock(dir: &Path) -> io::Result<File> {
    let file = File::open(dir)?;
    // SAFETY: a live descriptor. The lock ends with the last copy of it.
    while let Err(e) = check(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }) {
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(file)
}

impl Container {
    /// Reserve the ID. The directory disappears again with `discard`.
    pub fn reserve(root: &Path, id: &str) -> Result<Self> {
        validate(id)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .with_context(|| format!("creating the state directory {root:?}"))?;
        let dir = std::path::absolute(root)?.join(id);
        match DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                bail!("a container with the ID {id:?} already exists")
            }
            result => result.with_context(|| format!("creating {dir:?}"))?,
        }
        Ok(Self {
            id: id.into(),
            _lock: lock(&dir)?,
            dir,
            record: None,
        })
    }

    pub fn open(root: &Path, id: &str) -> Result<Self> {
        validate(id)?;
        let dir = root.join(id);
        let lock = match lock(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => bail!(Missing(id.into())),
            result => result.with_context(|| format!("opening {dir:?}"))?,
        };
        // The container was deleted while this command waited for the lock.
        let same = |now: fs::Metadata| lock.metadata().is_ok_and(|old| old.ino() == now.ino());
        if !fs::metadata(&dir).is_ok_and(same) {
            bail!(Missing(id.into()));
        }
        let record = match fs::read(dir.join(STATE)) {
            Ok(json) => Some(serde_json::from_slice(&json).context("reading the state")?),
            // Its creator was killed, or else it would hold the lock.
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context("reading the state"),
        };
        Ok(Self {
            id: id.into(),
            dir,
            record,
            _lock: lock,
        })
    }

    /// Close the lock in a new process, which has a copy of it. The kernel
    /// holds the lock until every copy is closed, and this process can wait
    /// for a long time.
    ///
    /// # Safety
    /// The calling process must never drop this container.
    pub unsafe fn close_inherited_lock(&self) {
        libc::close(self._lock.as_raw_fd());
    }

    pub fn save(&mut self, record: Record) -> Result<()> {
        replace(&self.dir.join(STATE), &serde_json::to_vec(&record)?)
            .context("saving the state")?;
        self.record = Some(record);
        Ok(())
    }

    /// The pipe on which the container's process waits. It opens both ends,
    /// so it can wait without another process and without /proc.
    pub fn pipe(&self) -> Result<File> {
        let path = self.dir.join(PIPE);
        let name = c(&path)?;
        // SAFETY: a live, terminated path.
        check(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }).context("creating the start pipe")?;
        Ok(File::options().read(true).write(true).open(path)?)
    }

    fn alive(&self) -> Option<&Record> {
        let record = self.record.as_ref()?;
        (sys::started(record.pid) == Some(record.started)).then_some(record)
    }

    pub fn status(&self) -> Result<Status> {
        Ok(match (&self.record, self.alive()) {
            (None, _) => Status::Creating,
            (_, None) => Status::Stopped,
            _ if self.dir.join(PIPE).try_exists()? => Status::Created,
            _ => Status::Running,
        })
    }

    /// The state as the specification defines it.
    pub fn describe(&self) -> Result<String> {
        let status = self.status()?;
        let unknown = Record::default();
        let record = self.record.as_ref().unwrap_or(&unknown);
        let pid = if status == Status::Stopped {
            0
        } else {
            record.pid
        };
        Ok(serde_json::to_string_pretty(&json!({
            "ociVersion": super::SPEC,
            "id": self.id,
            "status": status.name(),
            "pid": pid,
            "bundle": record.bundle,
            "rootfs": record.rootfs,
            "created": record.created,
            "annotations": record.annotations,
        }))?)
    }

    /// Let the waiting process run the program, and return once it does.
    pub fn start(&mut self) -> Result<()> {
        let status = self.status()?;
        ensure!(
            status == Status::Created,
            "cannot start the container {:?}, it is {}",
            self.id,
            status.name()
        );
        let program = self.record.as_ref().is_some_and(|record| record.program);
        ensure!(program, "the configuration has no process to start");
        let path = self.dir.join(PIPE);
        let mut pipe = File::options()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .context("the container's process has ended")?;
        pipe.write_all(&[1])?;
        // The process holds the other end until it becomes the program.
        sys::wait_for(&mut [sys::interest(&pipe, 0)], -1)?;
        fs::remove_file(path).context("removing the start pipe")
    }

    pub fn kill(&self, signal: i32, all: bool) -> Result<()> {
        let status = self.status()?;
        let process = self
            .alive()
            .with_context(|| format!("container not running, it is {}", status.name()))?;
        if !all || (signal == libc::SIGKILL && process.private_pids) {
            return deliver(process.pid, process.started, signal);
        }
        ensure!(
            process.private_pids,
            "--all needs a container with its own PID namespace"
        );
        let namespace = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/pid")).ok();
        let own = namespace(&process.pid.to_string()).context("reading the PID namespace")?;
        for entry in fs::read_dir("/proc")? {
            let name = entry?.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse().ok()) else {
                continue;
            };
            if let Some(started) = sys::started(pid) {
                if namespace(&pid.to_string()).as_ref() == Some(&own) {
                    deliver(pid, started, signal)?;
                }
            }
        }
        Ok(())
    }

    /// End the process if there still is one, and forget the container.
    pub fn delete(self) -> Result<()> {
        if let Some(process) = self.alive() {
            let handle = sys::pidfd(process.pid);
            deliver(process.pid, process.started, libc::SIGKILL)?;
            if let Ok(handle) = handle {
                let ended = sys::wait_for(&mut [sys::interest(&handle, libc::POLLIN)], 10_000)?;
                ensure!(ended, "the container's process does not end");
            }
        }
        fs::remove_dir_all(&self.dir).with_context(|| format!("removing {:?}", self.dir))
    }

    /// Undo an incomplete creation. The original error matters more.
    pub fn discard(&self) {
        if let Some(process) = self.alive() {
            let _ = deliver(process.pid, process.started, libc::SIGKILL);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Signal exactly this process, never a later one with the same PID.
fn deliver(pid: libc::pid_t, started: u64, signal: i32) -> Result<()> {
    let gone = |e: &io::Error| e.raw_os_error() == Some(libc::ESRCH);
    let handle = match sys::pidfd(pid) {
        Err(e) if gone(&e) => return Ok(()),
        result => result?,
    };
    if sys::started(pid) != Some(started) {
        return Ok(());
    }
    // SAFETY: a live descriptor and no additional information.
    let result = check(unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            handle.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    } as i32);
    match result {
        Err(e) if !gone(&e) => Err(e).context("signalling the container"),
        _ => Ok(()),
    }
}

/// Readers see the old file or the complete new one.
pub(super) fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let staged = path.with_file_name(format!(".{name}.{}", std::process::id()));
    fs::write(&staged, data)
        .and_then(|()| fs::rename(&staged, path))
        .inspect_err(|_| drop(fs::remove_file(&staged)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_a_single_name() {
        for id in ["a", "web_1", "a+b-c.d", &"x".repeat(255)] {
            assert!(validate(id).is_ok(), "{id}");
        }
        for id in ["", ".", "..", "a/b", "a b", "é", &"x".repeat(256)] {
            assert!(validate(id).is_err(), "{id}");
        }
    }

    #[test]
    fn a_container_is_found_until_it_is_deleted() {
        let root = std::env::temp_dir().join(format!("bolt-oci-state-{}", std::process::id()));
        let error = Container::open(&root, "a").err().unwrap();
        assert!(missing(&error), "{error}");
        let mut container = Container::reserve(&root, "a").unwrap();
        assert!(Container::reserve(&root, "a").is_err());
        assert_eq!(container.status().unwrap(), Status::Creating);
        let pid = std::process::id() as libc::pid_t;
        let record = Record {
            pid,
            started: sys::started(pid).unwrap() + 1,
            ..Record::default()
        };
        container.save(record).unwrap();
        drop(container);
        let container = Container::open(&root, "a").unwrap();
        // Another process has this PID now.
        assert_eq!(container.status().unwrap(), Status::Stopped);
        assert!(container.kill(libc::SIGKILL, false).is_err());
        assert!(container.describe().unwrap().contains("\"pid\": 0"));
        container.delete().unwrap();
        assert!(Container::open(&root, "a").is_err());
        fs::remove_dir(root).unwrap();
    }
}
