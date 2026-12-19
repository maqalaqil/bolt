//! Containers and networks stay in the store until they are removed. One
//! server at a time owns them. It writes a record shortly after a change, so
//! a short job that is removed at once never touches the disk. Each version of
//! a record is a file of its own. The older one is deleted once the disk has the
//! newer one. All of this can wait for a busy disk, so another process does it.
use super::{
    create::Origin,
    writer::{Change, Writer},
    Container, Exit, State,
};
use crate::{
    mounts::Mount,
    runtime::{
        layer::{Discarded, Layer},
        reaper, scratch,
    },
};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, DirBuilder, File},
    io,
    os::{fd::AsRawFd, unix::fs::DirBuilderExt, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const VERSION: u32 = 1;
const DELAY: Duration = Duration::from_millis(100);
/// Several changes share one wait for the disk.
const SETTLE: Duration = Duration::from_secs(1);
const LAUNCH: Duration = Duration::from_millis(10);
const RETRY: Duration = Duration::from_secs(5);
/// For killed processes to end before the server does.
const LAST_WAIT: Duration = Duration::from_secs(5);
/// Docker reports this status if it did not see how a container ended.
const LOST: i32 = 255;
pub(super) const CONTAINERS: &str = "containers";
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
    /// As resolved at creation, when anonymous volumes got their names and
    /// the container took over mounts of others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mounts: Vec<Mount>,
    image: String,
    request: String,
}

#[derive(Serialize, Deserialize)]
struct NetworkRecord {
    version: u32,
    request: String,
}

/// The numbers of the files that can exist for one record. Zero means none.
#[derive(Clone, Copy, Default)]
struct Files {
    oldest: u32,
    newest: u32,
    /// The newest one when older files were last deleted.
    settled: u32,
}

/// Networks never change.
const ONLY: Files = Files {
    oldest: 1,
    newest: 1,
    settled: 0,
};

/// The part of a retained container that only its record needs.
pub(super) struct Entry {
    request: String,
    image: String,
    // Known from the store. Never forget it, even if it cannot be opened.
    layer: Option<String>,
    due: Option<Instant>,
    files: Files,
    /// When to get rid of the older files.
    settle: Option<Instant>,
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
            files: Files::default(),
            settle: None,
            blocked: None,
        }
    }

    fn stored(&self) -> bool {
        self.files.newest > 0
    }
}

impl Container {
    pub(super) fn changed(&mut self) {
        if let Some(entry) = &mut self.record {
            entry.due.get_or_insert_with(|| Instant::now() + DELAY);
        }
    }

    fn launching(&self) -> bool {
        let layer = self.job.restart_layer.as_ref();
        self.child.is_some() && self.exit.get().is_none() && layer.is_some_and(Layer::expected)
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
    writer: Writer,
}

fn create_private(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)
}

pub(super) fn lock_file(path: &Path) -> Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
        .context("opening the container records")
}

const LEFT_OVER_LIMIT: Duration = Duration::from_secs(60);
const LEFT_OVER_NOTICE: Duration = Duration::from_secs(2);
const LEFT_OVER_PAUSE: Duration = Duration::from_millis(10);

/// The process that took the lock of a file, as the kernel lists it. Its
/// children share the lock.
fn lock_owner(file: &File) -> Option<i32> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    let locks = fs::read_to_string("/proc/locks").ok()?;
    let device = (libc::major(meta.dev()), libc::minor(meta.dev()));
    owner_in(&locks, device, meta.ino())
}

/// Lines such as `1: FLOCK  ADVISORY  WRITE 1234 08:01:5678 0 EOF`, with the
/// device in hexadecimal. Waiting requests start with `->`.
fn owner_in(locks: &str, (major, minor): (u32, u32), inode: u64) -> Option<i32> {
    locks.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, "FLOCK", _, _, pid, id, ..] = fields.as_slice() else {
            return None;
        };
        let mut parts = id.split(':');
        let found = (
            u32::from_str_radix(parts.next()?, 16).ok()?,
            u32::from_str_radix(parts.next()?, 16).ok()?,
            parts.next()?.parse::<u64>().ok()?,
        );
        // An owner outside this PID namespace has no number here.
        let pid = pid.parse().ok().filter(|pid| *pid > 0)?;
        (found == (major, minor, inode)).then_some(pid)
    })
}

/// Whether a process runs and has not just ended.
fn alive(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The state follows the name, which can contain anything.
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    !matches!(state, Some("Z" | "X"))
}

/// A helper can release the lock between flock and reading /proc/locks.
/// A missing owner therefore calls for another exclusive lock attempt.
/// Only a successful flock allows the server to open the store.
fn wait_for_owner(owner: Option<i32>, elapsed: Duration) -> bool {
    elapsed < LEFT_OVER_LIMIT && !owner.is_some_and(alive)
}

/// Return false if another process has the lock.
pub(super) fn try_lock(file: &File) -> Result<bool> {
    // SAFETY: a live descriptor and integer flags.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Ok(false);
    }
    Err(error).context("locking the container records")
}

impl Records {
    pub(super) fn open(store: &Path) -> Result<Self> {
        let containers = store.join(CONTAINERS);
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&containers)
            .and_then(|()| scratch::prepare_shelves(store))
            .and_then(|()| create_private(&store.join(NETWORKS)))
            .context("opening the container records")?;
        let lock = lock_file(&containers.join("lock"))?;
        let started = Instant::now();
        let mut reported = false;
        while !try_lock(&lock)? {
            // Helpers of a killed server hold its lock until they end, which
            // a busy disk can delay.
            ensure!(
                wait_for_owner(lock_owner(&lock), started.elapsed()),
                "another server already uses {store:?}, connect to its socket or set BOLT_HOME"
            );
            if !reported && started.elapsed() > LEFT_OVER_NOTICE {
                eprintln!("bolt: waiting for the container store lock to be released");
                reported = true;
            }
            std::thread::sleep(LEFT_OVER_PAUSE);
        }
        Ok(Self(Some(Owner {
            store: store.to_owned(),
            _lock: lock,
            writer: Writer::open(store)?,
        })))
    }

    /// Return a ticket if the caller wants to hear of the result.
    fn submit(&mut self, change: Change, confirm: bool) -> Option<u64> {
        let owner = self.0.as_mut()?;
        let submitted = owner.writer.submit(change, confirm);
        submitted
            .inspect_err(|error| eprintln!("bolt: saving a record: {error:#}"))
            .ok()?
    }

    pub(super) fn watch(&self) -> Option<libc::pollfd> {
        self.0.as_ref()?.writer.watch()
    }

    fn write(
        &mut self,
        kind: &str,
        id: &str,
        number: u32,
        record: &impl Serialize,
        confirm: bool,
    ) -> Result<Option<u64>> {
        let change = Change::Write {
            record: format!("{kind}/{id}"),
            number,
            body: serde_json::to_string(record)?,
        };
        Ok(self.submit(change, confirm))
    }

    fn delete(&mut self, kind: &str, id: &str, files: Files, confirm: bool) -> Option<u64> {
        let change = Change::Delete {
            record: format!("{kind}/{id}"),
            oldest: files.oldest,
            newest: files.newest,
        };
        self.submit(change, confirm)
    }

    /// Have all but the newest file of a container deleted. The ones of the
    /// previous time are gone by the next time.
    fn settle(&mut self, id: &str, files: &mut Files) {
        let change = Change::Settle {
            record: format!("{CONTAINERS}/{id}"),
            oldest: files.oldest,
            newest: files.newest,
        };
        self.submit(change, false);
        files.oldest = files.oldest.max(files.settled);
        files.settled = files.newest;
    }

    pub(super) fn add_network(&mut self, id: &str, request: &[u8]) -> Result<Option<u64>> {
        let record = NetworkRecord {
            version: VERSION,
            request: std::str::from_utf8(request)?.to_owned(),
        };
        self.write(NETWORKS, id, 1, &record, true)
    }

    pub(super) fn remove_network(&mut self, id: &str) -> Option<u64> {
        self.delete(NETWORKS, id, ONLY, true)
    }

    pub(super) fn forget_network(&mut self, id: &str) {
        self.delete(NETWORKS, id, ONLY, false);
    }
}

pub(super) fn log_path(base: &Path, id: &str) -> PathBuf {
    base.join(CONTAINERS).join(format!("{id}.log"))
}

struct Found<T> {
    id: String,
    files: Files,
    /// The newest file is damaged, and this is an older record.
    outdated: bool,
    record: T,
}

/// Read every record of one kind. Report a damaged one, and leave it alone.
fn read_all<T: DeserializeOwned>(directory: &Path, intact: &mut bool) -> Result<Vec<Found<T>>> {
    let entries = match fs::read_dir(directory) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut numbers: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for entry in entries {
        let path = entry?.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("new") => fs::remove_file(&path)?,
            Some("json") => match parse_name(&path) {
                Some((id, number)) => numbers.entry(id).or_default().push(number),
                None => {
                    *intact = false;
                    eprintln!("bolt: skipping {path:?}: unexpected file name");
                }
            },
            _ => {}
        }
    }
    let mut found = Vec::new();
    for (id, mut numbers) in numbers {
        numbers.sort_unstable();
        let files = Files {
            oldest: numbers[0],
            newest: numbers[numbers.len() - 1],
            settled: 0,
        };
        // The disk may not have received the newest one before a power loss.
        let record = numbers.iter().rev().find_map(|number| {
            let path = directory.join(format!("{id}.{number}.json"));
            let read = || -> Result<T> { Ok(serde_json::from_slice(&fs::read(&path)?)?) };
            read()
                .inspect_err(|error| eprintln!("bolt: skipping {path:?}: {error:#}"))
                .ok()
                .map(|record| (*number, record))
        });
        match record {
            Some((number, record)) => found.push(Found {
                id,
                files,
                outdated: number < files.newest,
                record,
            }),
            None => *intact = false,
        }
    }
    Ok(found)
}

fn parse_name(path: &Path) -> Option<(String, u32)> {
    let (id, number) = path.file_stem()?.to_str()?.split_once('.')?;
    let number = number.parse().ok().filter(|number| *number > 0)?;
    (id.len() == 64 && super::is_id_prefix(id)).then(|| (id.to_owned(), number))
}

impl State {
    /// Take over what earlier servers left in the store.
    pub(super) fn restore(&mut self, base: &Path) -> Result<()> {
        let Some(owner) = &self.records.0 else {
            return Ok(());
        };
        let mut intact = true;
        let networks = read_all::<NetworkRecord>(&owner.store.join(NETWORKS), &mut intact)?;
        let mut containers = read_all::<Record>(&owner.store.join(CONTAINERS), &mut intact)?;
        for Found { id, record, .. } in networks {
            let supported = if record.version == VERSION {
                self.restore_network(&id, record.request.as_bytes())
            } else {
                Err(anyhow::anyhow!("unsupported record version"))
            };
            if let Err(error) = supported {
                eprintln!("bolt: restoring network {id}: {error:#}");
            }
        }
        containers.sort_unstable_by_key(|found| found.record.sequence);
        let mut layers = HashSet::new();
        for found in containers {
            let (id, record) = (found.id.clone(), &found.record);
            layers.extend(record.layer.clone());
            // An older record may not know the files of its container yet.
            intact &= !found.outdated;
            self.next = self.next.max(record.sequence);
            match self.restore_container(base, found) {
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
            let abandoned = abandoned(base, &layers)?;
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

    fn restore_container(&mut self, base: &Path, found: Found<Record>) -> Result<Container> {
        let Found {
            ref id,
            files,
            outdated,
            record,
        } = found;
        ensure!(record.version == VERSION, "unsupported record version");
        let image = crate::image::from_reference(base, &record.image)?;
        let (tag, mut job, mut options) = super::parse_create(record.request.as_bytes())?;
        image.apply(&mut job, false)?;
        // Signal, labels, health check and ports of the image, as at create.
        // The mounts are the ones resolved then.
        if let Some(metadata) = image.metadata() {
            options.inherit(metadata, &mut job.mounts)?;
        }
        job.mounts = record.mounts;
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
        } else if !container.job.read_only {
            container.job.restart_layer = Some(Layer::default());
        }
        container.started = record.started;
        container.finished = record.finished;
        container.exit.set(record.exit);
        container.record = Some(Entry {
            request: record.request,
            image: record.image,
            layer: record.layer,
            due: None,
            files,
            // Never before the disk has a newer record than the one in use.
            settle: (files.oldest < files.newest && !outdated).then(Instant::now),
            blocked: blocked.map(|error| format!("{error:#}")),
        });
        if outdated {
            container.changed();
        }
        if record.started.is_some() && record.exit.is_none() {
            container.exit = Exit::default();
            container.exit.set(Some(LOST));
            container.finished = Some(SystemTime::now());
            container.changed();
        }
        container.retry.manual = record.stopped;
        container.retry.count = record.restarts;
        container.resume_policy();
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
            } else if container.launching() {
                // The record has to name the files that the launcher creates.
                if let Some(entry) = &mut container.record {
                    entry.due = Some(now + LAUNCH);
                }
                *timeout = (*timeout).min(LAUNCH.as_millis() as i32);
            } else {
                save(&mut self.records, id, container, now, false);
            }
        }
        retries
    }

    /// A record saved while a copy created the files of its container does
    /// not name them yet.
    pub(super) fn note_created_files(&mut self) {
        for id in self.files.created() {
            if let Some(container) = self.jobs.get_mut(&id) {
                container.changed();
            }
        }
    }

    /// Get rid of records that a newer one replaced a while ago, and hand all
    /// changes over.
    pub(super) fn settle_records(&mut self, now: Instant, timeout: &mut i32) {
        for (id, container) in &mut self.jobs {
            let Some(entry) = &mut container.record else {
                continue;
            };
            let Some(due) = entry.settle else {
                continue;
            };
            if due > now {
                let wait = (due - now).as_nanos().div_ceil(1_000_000) as i32;
                *timeout = (*timeout).min(wait);
                continue;
            }
            entry.settle = None;
            self.records.settle(id, &mut entry.files);
        }
        let Some(owner) = &mut self.records.0 else {
            return;
        };
        let progress = owner.writer.tick(timeout);
        if progress.lost {
            self.jobs.values_mut().for_each(Container::changed);
        }
        self.saved(progress.results);
    }

    /// Delete what the store still has of a container that was removed.
    pub(super) fn discard(&mut self, id: &str, mut container: Container) {
        if container.started.is_some() && !container.job.network.enabled() {
            self.retirement.removed_offline();
        }
        container.logs.remove();
        self.files.cancel(id);
        if let Some(entry) = container.record.as_ref().filter(|entry| entry.stored()) {
            self.records.delete(CONTAINERS, id, entry.files, false);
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
        self.files.settle();
        self.note_created_files();
        self.execs.clear();
        // Health probes too: the init of a container waits for them.
        for container in self.jobs.values_mut() {
            if let Some(health) = &mut container.health {
                health.cancel();
            }
        }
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
                // All of them share this time.
                let left = LAST_WAIT.saturating_sub(now.elapsed());
                let child = container.child.as_mut();
                let ended = child.map_or(Ok(None), |c| c.wait_within(left));
                match ended.and_then(|_| container.reap(false)) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        eprintln!("bolt: container {id} was killed but the kernel still holds it")
                    }
                    Err(error) => eprintln!("bolt: stopping container {id}: {error:#}"),
                }
            }
            if container.record.is_some() {
                container.logs.close();
            } else {
                container.logs.remove();
            }
            if container.record.as_ref().is_some_and(|e| e.due.is_some()) {
                save(&mut self.records, id, container, now, false);
            }
            if container.record.as_ref().is_some_and(Entry::stored) {
                if let Some(layer) = &container.job.restart_layer {
                    layer.keep();
                }
            }
        }
        reaper::finish(LAST_WAIT.saturating_sub(now.elapsed()));
        if let Some(owner) = &mut self.records.0 {
            if let Err(error) = owner.writer.finish() {
                eprintln!("bolt: {error:#}");
            }
        }
        let layers = self
            .jobs
            .values()
            .filter_map(|c| c.job.restart_layer.as_ref());
        let mounts = layers.filter_map(|layer| layer.detach()).collect();
        // Unused workers would also wait for the disk when they end.
        self.standby.finish();
        for files in self.standby.discarded.drain(..) {
            self.reclaimer.submit(files);
        }
        self.reclaimer.release(mounts);
    }
}

/// Give a container another name. Return a ticket if it has a record.
pub(super) fn rename(
    records: &mut Records,
    id: &str,
    container: &mut Container,
    name: Box<str>,
) -> (Option<u64>, Option<Box<str>>) {
    let old = container.custom_name.replace(name);
    let ticket = save(records, id, container, Instant::now(), true);
    if container.launching() {
        // This record does not know the files yet.
        container.changed();
    }
    (ticket, old)
}

fn save(
    records: &mut Records,
    id: &str,
    container: &mut Container,
    now: Instant,
    confirm: bool,
) -> Option<u64> {
    let owned = records.0.is_some();
    let layer = container.layer_name();
    let mut entry = container.record.take()?;
    let mut ticket = None;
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
        mounts: container.job.mounts.clone(),
        image: std::mem::take(&mut entry.image),
        request: std::mem::take(&mut entry.request),
    };
    let number = entry.files.newest + 1;
    match records.write(CONTAINERS, id, number, &record, confirm) {
        Ok(submitted) => {
            ticket = submitted;
            entry.due = None;
            if owned && entry.stored() {
                entry.settle.get_or_insert(now + SETTLE);
                entry.files.newest = number;
            } else if owned {
                entry.files = Files {
                    oldest: number,
                    newest: number,
                    settled: 0,
                };
            }
        }
        Err(error) => {
            eprintln!("bolt: saving container {id}: {error:#}");
            entry.due = Some(now + RETRY);
        }
    }
    entry.image = record.image;
    entry.request = record.request;
    container.record = Some(entry);
    ticket
}

/// Files without a record. The helper of an earlier server can still be
/// deleting some of them, too.
fn abandoned(store: &Path, used: &HashSet<String>) -> io::Result<Vec<PathBuf>> {
    let mut found = scratch::retained(store)?;
    found.retain(|path| {
        let name = path.file_name().and_then(|name| name.to_str());
        name.is_none_or(|name| !used.contains(name))
    });
    Ok(found)
}

#[cfg(test)]
mod lock_tests {
    #[test]
    fn a_disappearing_lock_owner_allows_a_bounded_retry() {
        use super::{wait_for_owner, Duration, LEFT_OVER_LIMIT};
        assert!(wait_for_owner(None, Duration::ZERO));
        assert!(wait_for_owner(Some(i32::MAX), Duration::ZERO));
        assert!(!wait_for_owner(
            Some(std::process::id() as i32),
            Duration::ZERO
        ));
        assert!(!wait_for_owner(None, LEFT_OVER_LIMIT));
        assert!(!wait_for_owner(Some(i32::MAX), LEFT_OVER_LIMIT));
    }

    #[test]
    fn the_owner_of_a_lock_comes_from_the_kernel_list() {
        let list = "1: POSIX  ADVISORY  WRITE 77 08:01:5678 0 EOF\n\
            2: FLOCK  ADVISORY  WRITE 1234 fd:1a:5678 0 EOF\n\
            2: -> FLOCK  ADVISORY  WRITE 99 fd:1a:5678 0 EOF\n\
            3: FLOCK  ADVISORY  WRITE 0 08:01:42 0 EOF\n";
        assert_eq!(super::owner_in(list, (0xfd, 0x1a), 5678), Some(1234));
        assert_eq!(super::owner_in(list, (8, 1), 5678), None);
        assert_eq!(super::owner_in(list, (8, 1), 42), None);
        assert!(super::alive(std::process::id() as i32));
        assert!(!super::alive(i32::MAX));
    }
}
