//! Containers and networks stay in the store until they are removed. One
//! server at a time owns them. It writes a record shortly after a change, so
//! a short job that is removed at once never touches the disk.
use super::{create::Origin, Container, Exit, State};
use crate::{
    handover::Identity,
    runtime::{
        layer::{Discarded, Layer},
        scratch,
    },
};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File},
    io,
    os::{fd::AsRawFd, unix::fs::DirBuilderExt, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const VERSION: u32 = 1;
const DELAY: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(5);
/// Docker reports this status if it did not see how a container ended.
const LOST: i32 = 255;
const CONTAINERS: &str = "containers";
const NETWORKS: &str = "networks";

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    name: Option<Box<str>>,
    sequence: u64,
    created: SystemTime,
    started: Option<SystemTime>,
    finished: Option<SystemTime>,
    exit: Option<i32>,
    #[serde(default)]
    stopped: bool,
    #[serde(default)]
    restarts: u32,
    layer: Option<String>,
    image: String,
    request: String,
    /// Host files that a native command showed, by the path in the container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shown: Vec<(PathBuf, Identity)>,
}

#[derive(Serialize, Deserialize)]
struct NetworkRecord {
    version: u32,
    request: String,
}

/// The part of a retained container that only its record needs.
pub(super) struct Entry {
    request: String,
    image: String,
    // Known from the store. Never forget it, even if it cannot be opened.
    layer: Option<String>,
    due: Option<Instant>,
    stored: bool,
    /// Why this server cannot start a container that an earlier one created.
    pub(super) blocked: Option<String>,
}

impl Entry {
    pub(super) fn new(request: String, image: String) -> Self {
        Self {
            request,
            image,
            layer: None,
            due: Some(Instant::now() + DELAY),
            stored: false,
            blocked: None,
        }
    }
}

impl Container {
    pub(super) fn changed(&mut self) {
        if let Some(entry) = &mut self.record {
            entry.due.get_or_insert_with(|| Instant::now() + DELAY);
        }
    }

    fn layer_name(&self) -> Option<String> {
        self.job.restart_layer.as_ref().and_then(Layer::name)
    }
}

/// Exclusive use of the records in a store. Without it nothing is written.
#[derive(Default)]
pub(super) struct Records(Option<Owner>);

struct Owner {
    store: PathBuf,
    _lock: File,
}

impl Records {
    pub(super) fn open(store: &Path) -> Result<Self> {
        let containers = store.join(CONTAINERS);
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&containers)
            .context("opening the container records")?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(containers.join("lock"))
            .context("opening the container records")?;
        ensure!(
            exclusive(&lock)?,
            "another server already uses {store:?}, connect to its socket or set BOLT_HOME"
        );
        Ok(Self(Some(Owner {
            store: store.to_owned(),
            _lock: lock,
        })))
    }

    fn file(&self, kind: &str, id: &str) -> Option<PathBuf> {
        let owner = self.0.as_ref()?;
        Some(owner.store.join(kind).join(format!("{id}.json")))
    }

    fn write(&self, kind: &str, id: &str, record: &impl Serialize) -> Result<bool> {
        let Some(path) = self.file(kind, id) else {
            return Ok(false);
        };
        // Readers see the old or the new record, never a part of one.
        let staged = path.with_extension("new");
        fs::write(&staged, serde_json::to_vec(record)?)?;
        fs::rename(&staged, &path)?;
        Ok(true)
    }

    fn delete(&self, kind: &str, id: &str) {
        let Some(path) = self.file(kind, id) else {
            return;
        };
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("bolt: removing {path:?}: {error}");
            }
        }
    }

    pub(super) fn add_network(&self, id: &str, request: &[u8]) -> Result<()> {
        let Some(owner) = &self.0 else {
            return Ok(());
        };
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(owner.store.join(NETWORKS))?;
        let record = NetworkRecord {
            version: VERSION,
            request: std::str::from_utf8(request)?.to_owned(),
        };
        self.write(NETWORKS, id, &record).map(drop)
    }

    pub(super) fn remove_network(&self, id: &str) {
        self.delete(NETWORKS, id);
    }
}

fn exclusive(lock: &File) -> Result<bool> {
    // SAFETY: a live descriptor and integer flags.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Ok(false);
    }
    Err(error).context("locking the container records")
}

/// Whether some server owns the store at this moment.
pub(crate) fn owned(store: &Path) -> Result<bool> {
    match File::open(store.join(CONTAINERS).join("lock")) {
        Ok(lock) => Ok(!exclusive(&lock)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        // The server explains a broken store better when it starts.
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Ok(false),
        Err(e) => Err(e).context("opening the container records"),
    }
}

pub(super) fn log_path(base: &Path, id: &str) -> PathBuf {
    base.join(CONTAINERS).join(format!("{id}.log"))
}

/// Read every record of one kind. Report a damaged one, and leave it alone.
fn read_all<T: DeserializeOwned>(directory: &Path, intact: &mut bool) -> Result<Vec<(String, T)>> {
    let entries = match fs::read_dir(directory) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry?.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("new") => fs::remove_file(&path)?,
            Some("json") => match read(&path) {
                Ok(record) => found.push(record),
                Err(error) => {
                    *intact = false;
                    eprintln!("bolt: skipping {path:?}: {error:#}");
                }
            },
            _ => {}
        }
    }
    Ok(found)
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<(String, T)> {
    let id = path
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|id| id.len() == 64 && super::is_id_prefix(id))
        .context("unexpected file name")?;
    Ok((id.to_owned(), serde_json::from_slice(&fs::read(path)?)?))
}

impl State {
    /// Take over what earlier servers left in the store.
    pub(super) fn restore(&mut self, base: &Path) -> Result<()> {
        let Some(owner) = &self.records.0 else {
            return Ok(());
        };
        let mut intact = true;
        let networks: Vec<(_, NetworkRecord)> = read_all(&owner.store.join(NETWORKS), &mut intact)?;
        let mut containers: Vec<(_, Record)> =
            read_all(&owner.store.join(CONTAINERS), &mut intact)?;
        for (id, record) in networks {
            let supported = if record.version == VERSION {
                self.restore_network(&id, record.request.as_bytes())
            } else {
                Err(anyhow::anyhow!("unsupported record version"))
            };
            if let Err(error) = supported {
                eprintln!("bolt: restoring network {id}: {error:#}");
            }
        }
        containers.sort_unstable_by_key(|(_, record)| record.sequence);
        let mut layers = HashSet::new();
        for (id, record) in containers {
            layers.extend(record.layer.clone());
            self.next = self.next.max(record.sequence);
            match self.restore_container(base, &id, record) {
                Ok(container) => {
                    self.jobs.insert(id, container);
                }
                Err(error) => {
                    intact = false;
                    eprintln!("bolt: skipping container {id}: {error:#}");
                }
            }
        }
        // A server can be killed between creating a container's files and its
        // record. Never guess while any record is unreadable.
        if intact {
            let abandoned = abandoned(&base.join(scratch::RETAINED), &layers)?;
            for path in abandoned {
                self.reclaimer.submit(Discarded { path, root: None });
            }
            self.sweep_logs(base)?;
        }
        Ok(())
    }

    /// A killed server leaves the logs of containers without a record.
    fn sweep_logs(&self, base: &Path) -> Result<()> {
        for entry in fs::read_dir(base.join(CONTAINERS))? {
            let name = entry?.file_name();
            let Some((id, number)) = name.to_str().and_then(|n| n.split_once(".log")) else {
                continue;
            };
            if number.is_empty() && !self.jobs.contains_key(id) {
                crate::logfile::remove(&log_path(base, id));
            }
        }
        Ok(())
    }

    fn restore_container(&mut self, base: &Path, id: &str, record: Record) -> Result<Container> {
        ensure!(record.version == VERSION, "unsupported record version");
        let image = crate::image::from_reference(base, &record.image)?;
        let (tag, mut job, options) = super::parse_create(record.request.as_bytes())?;
        image.apply(&mut job, false)?;
        for (target, identity) in record.shown {
            let mount = job.mounts.iter_mut().find(|m| m.target() == target);
            mount.context("unexpected mount")?.expect(identity);
        }
        // The container stays visible and removable even if this server may
        // not, or cannot, run it.
        let mut blocked = self
            .shares
            .authorize(base, &mut job.mounts)
            .and_then(|()| self.configure_network(&mut job.network, record.name.as_deref()))
            .err();
        let origin = Origin {
            id,
            sequence: record.sequence,
            created: record.created,
            name: record.name,
            restored: true,
        };
        let (mut container, unavailable) = self.assemble(base, origin, &image, tag, job, options);
        blocked = blocked.or(unavailable);
        if let Some(name) = &record.layer {
            match Layer::reopen(base, name) {
                Ok(layer) => container.job.restart_layer = Some(layer),
                Err(error) => blocked = blocked.or(Some(error)),
            }
        }
        container.started = record.started;
        container.finished = record.finished;
        container.exit.set(record.exit);
        container.record = Some(Entry {
            request: record.request,
            image: record.image,
            layer: record.layer,
            due: None,
            stored: true,
            blocked: blocked.map(|error| format!("{error:#}")),
        });
        if record.started.is_some() && record.exit.is_none() {
            container.exit = Exit::default();
            container.exit.set(Some(LOST));
            container.finished = Some(SystemTime::now());
            container.changed();
        }
        container.retry.manual = record.stopped;
        container.retry.count = record.restarts;
        container.resume();
        Ok(container)
    }

    /// Write the records that changed a moment ago. Return the containers
    /// that have to start again now.
    pub(super) fn save_records(&mut self, now: Instant, timeout: &mut i32) -> Vec<String> {
        let mut retries = Vec::new();
        for (id, container) in &mut self.jobs {
            container.logs.save(now, timeout);
            if container.retry_due(now, timeout) {
                retries.push(id.clone());
            }
            let Some(due) = container.record.as_ref().and_then(|entry| entry.due) else {
                continue;
            };
            if due > now {
                let wait = (due - now).as_nanos().div_ceil(1_000_000) as i32;
                *timeout = (*timeout).min(wait);
            } else {
                save(&self.records, id, container, now);
            }
        }
        retries
    }

    /// Delete what the store still has of a container that was removed.
    pub(super) fn discard(&mut self, id: &str, mut container: Container) {
        container.logs.remove();
        if container.record.as_ref().is_some_and(|entry| entry.stored) {
            self.records.delete(CONTAINERS, id);
        }
        let layer = container.job.restart_layer.as_ref();
        let discarded = layer.and_then(Layer::discard);
        // Nothing else may hold the mount when the helper closes it.
        drop(container);
        if let Some(discarded) = discarded {
            self.reclaimer.submit(discarded);
        }
    }

    /// Stop every container and leave the store ready for another server.
    pub(super) fn close(&mut self) {
        self.execs.clear();
        let running = |c: &Container| c.child.is_some() && c.exit.get().is_none();
        for container in self.jobs.values().filter(|c| running(c)) {
            if let Some(child) = &container.child {
                // Reaping below reports any container that does not stop.
                let _ = child.signal(libc::SIGKILL);
            }
        }
        let now = Instant::now();
        for (id, container) in &mut self.jobs {
            if running(container) {
                if let Err(error) = container.reap(true) {
                    eprintln!("bolt: stopping container {id}: {error:#}");
                }
            }
            if container.record.is_some() {
                container.logs.close();
            } else {
                container.logs.remove();
            }
            if container.record.as_ref().is_some_and(|e| e.due.is_some()) {
                save(&self.records, id, container, now);
            }
            if container.record.as_ref().is_some_and(|e| e.stored) {
                if let Some(layer) = &container.job.restart_layer {
                    layer.keep();
                }
            }
        }
        let layers = self
            .jobs
            .values()
            .filter_map(|c| c.job.restart_layer.as_ref());
        let mounts = layers.filter_map(|layer| layer.detach()).collect();
        // Unused workers would also wait for the disk when they end.
        self.standby.clear();
        for files in self.standby.discarded.drain(..) {
            self.reclaimer.submit(files);
        }
        self.reclaimer.release(mounts);
    }
}

fn save(records: &Records, id: &str, container: &mut Container, now: Instant) {
    let layer = container.layer_name();
    let Some(mut entry) = container.record.take() else {
        return;
    };
    let mounts = container.job.mounts.iter();
    let shown = mounts
        .filter_map(|mount| Some((mount.target().to_owned(), mount.expected()?)))
        .collect();
    let record = Record {
        version: VERSION,
        name: container.custom_name.clone(),
        sequence: container.sequence,
        created: container.created,
        started: container.started,
        finished: container.finished,
        exit: container.exit.get().filter(|_| container.started.is_some()),
        stopped: container.retry.manual,
        restarts: container.retry.count,
        layer: layer.or_else(|| entry.layer.clone()),
        image: std::mem::take(&mut entry.image),
        request: std::mem::take(&mut entry.request),
        shown,
    };
    match records.write(CONTAINERS, id, &record) {
        Ok(written) => {
            entry.stored |= written;
            entry.due = None;
        }
        Err(error) => {
            eprintln!("bolt: saving container {id}: {error:#}");
            entry.due = Some(now + RETRY);
        }
    }
    entry.image = record.image;
    entry.request = record.request;
    container.record = Some(entry);
}

/// Files without a record. The helper of an earlier server can still be
/// deleting some of them, too.
fn abandoned(directory: &Path, used: &HashSet<String>) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_str().is_none_or(|n| !used.contains(n)) {
            found.push(entry.path());
        }
    }
    Ok(found)
}
