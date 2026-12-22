//! A build whose context arrives as a tar stream, for Docker's classic
//! `POST /build`. The engine is the same one that `bolt build` uses.
pub(crate) use super::git::AGENT as GIT_AGENT;
use super::{
    beneath,
    cache::Key,
    contexts::Named,
    dockerfile::{self, Dockerfile, Kind},
    engine,
    expand::Env,
    git,
    hosts::Host,
    ignore::{clean, Ignore},
    mount::{self, Loan},
    plan::{Plan, Unsupported},
    remote::{Files, Remote as Address, Source},
    worker::{self, Worker},
    write::Writer,
};
use crate::{
    image::{self, name::Remote, store::Platform},
    registry::{self, Credentials, Policy},
    runtime::identity,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File},
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Default)]
pub(crate) struct Options {
    pub tags: Vec<String>,
    pub dockerfile: String,
    /// The address of the context, instead of files from the client.
    pub remote: Option<String>,
    pub args: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    pub target: Option<String>,
    pub no_cache: bool,
    pub no_cache_filter: super::StageFilter,
    pub pull: bool,
    /// Commands get no network.
    pub offline: bool,
    /// The machine's own one if not set.
    pub platform: Option<Platform>,
    /// By registry, from the client. Nothing else is sent to a registry.
    pub credentials: HashMap<String, Credentials>,
    /// Values for secret mounts, by ID.
    pub secrets: Vec<(String, Vec<u8>)>,
    /// Sockets of SSH agents, by ID.
    pub ssh: Vec<(String, PathBuf)>,
    /// More names for the commands, with their addresses.
    pub hosts: Vec<Host>,
    /// More sources by name. A directory is the client's name for it, until
    /// `Build::add` has received its files.
    pub contexts: Vec<(String, Named)>,
    /// The Dockerfile and its ignore rules, if they are not in the context.
    pub files: Option<(String, Option<String>)>,
    /// Extra contexts from addresses, by their place in `contexts`.
    pub wanted: Vec<(usize, String)>,
    /// Where the files go as a tar archive, instead of an image.
    pub output: Option<File>,
}

mod outline;
pub(crate) use outline::outline;

/// Only a contiguous block immediately above a FROM or ARG can document it.
fn descriptions<'a>(text: &'a str, file: &Dockerfile) -> HashMap<(usize, &'a str), &'a str> {
    let mut lines = text.lines().enumerate().peekable();
    let mut docs = HashMap::new();
    let mut comments = HashMap::new();
    for step in &file.instructions {
        comments.clear();
        while let Some((_, line)) = lines.next_if(|(index, _)| *index + 1 < step.line) {
            if let Some(comment) = line.trim().strip_prefix('#') {
                if let Some((name, doc)) = comment.trim().split_once(' ') {
                    if !doc.trim().is_empty() && !doc.contains(char::is_control) {
                        comments.entry(name).or_insert(doc.trim());
                    }
                }
            } else {
                comments.clear();
            }
        }
        if matches!(step.kind, Kind::From { .. } | Kind::Arg(_)) {
            docs.extend(comments.drain().map(|(name, doc)| ((step.line, name), doc)));
        }
    }
    docs
}

/// Buildx asks for all stages in source order, even unreachable ones.
/// Parse the file, but never resolve a base, expand arguments or plan a RUN.
pub(crate) fn targets(text: &str) -> Result<(String, String)> {
    let file = engine::parse(text)?;
    let comments = descriptions(text, &file);
    let mut stages = file
        .instructions
        .iter()
        .filter_map(|step| match &step.kind {
            Kind::From { image, name } => Some((step, image, name.as_deref().unwrap_or_default())),
            _ => None,
        })
        .peekable();
    let mut targets = Vec::new();
    let mut table = String::from("TARGET\tDESCRIPTION\n");
    while let Some((step, base, name)) = stages.next() {
        step.allow(&["platform"])?;
        let platform = step.flag("platform")?.unwrap_or_default();
        let default = stages.peek().is_none();
        let description = comments
            .get(&(step.line, name))
            .copied()
            .unwrap_or_default();
        targets.push(serde_json::json!({
            "name": name, "default": default, "description": description,
            "base": base, "platform": platform,
        }));
        table.push_str(name);
        if default {
            table.push_str(if name.is_empty() {
                "(default)"
            } else {
                " (default)"
            });
        }
        table.push('\t');
        table.push_str(description);
        table.push('\n');
    }
    ensure!(
        !targets.is_empty(),
        "the Dockerfile has no FROM instruction"
    );
    // Omit the optional source bytes. They can contain private build details.
    let metadata = serde_json::json!({"targets": targets, "sources": []});
    Ok((metadata.to_string(), table))
}

/// What a Dockerfile needs from the client before its build starts.
pub(crate) struct Wants {
    pub secrets: Vec<String>,
    /// SSH agents.
    pub agents: Vec<String>,
    pub registries: Vec<String>,
}

pub(crate) fn wants(text: &str, options: &Options) -> Result<Wants> {
    let file = Dockerfile::parse(text)?;
    let (mut secrets, mut agents) = (Vec::new(), Vec::new());
    for instruction in &file.instructions {
        // The address can be a variable, so this may ask for an agent in vain.
        if let Kind::Copy {
            add: true, sources, ..
        } = &instruction.kind
        {
            let mut sources = sources.iter();
            let ssh = sources.any(|source| git::over_ssh(source) || source.starts_with('$'));
            if ssh && !agents.iter().any(|id| id == git::AGENT) {
                agents.push(git::AGENT.to_owned());
            }
        }
        for (_, text) in instruction.flags.iter().filter(|(flag, _)| flag == "mount") {
            let (list, id) = match mount::loan(text.as_deref().unwrap_or_default()) {
                Some(Loan::Secret(id)) => (&mut secrets, id),
                Some(Loan::Agent(id)) => (&mut agents, id),
                None => continue,
            };
            if id.contains('$') {
                return Err(Unsupported(format!(
                    "line {}: the ID of a secret or SSH agent cannot be a variable here",
                    instruction.line
                ))
                .into());
            }
            if !list.contains(&id) {
                list.push(id);
            }
        }
    }
    let mut args = Env::default();
    for (name, value) in &options.args {
        args.set(name, value);
    }
    let native = Platform::native();
    let platform = options.platform.as_ref().unwrap_or(&native);
    let target = options.target.as_deref();
    let plan = Plan::new(file, &args, target, platform, &options.contexts)?;
    let mut registries = Vec::new();
    for image in plan.images()? {
        // A name that only exists here needs no registry.
        if let Ok(remote) = Remote::parse(&image.name) {
            if !registries.contains(&remote.registry) {
                registries.push(remote.registry);
            }
        }
    }
    Ok(Wants {
        secrets,
        agents,
        registries,
    })
}

/// The rules of an ignore file as a client applies them.
pub(crate) fn patterns(text: &str) -> Result<Vec<String>> {
    Ignore::parse(text)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok(text
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let line = line.trim();
            let (sign, rule) = match line.strip_prefix('!') {
                Some(rule) => ("!", rule.trim()),
                None => ("", line),
            };
            let rule = clean(rule);
            (!rule.is_empty()).then(|| format!("{sign}{rule}"))
        })
        .collect())
}

/// One entry of a context, as its client describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub path: String,
    pub mode: u64,
    pub size: u64,
    pub mtime: i64,
    /// A file with content of its own, not a link or a directory.
    pub plain: bool,
}

/// What a kept context has, and since which start of the machine.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    boot: String,
    files: Vec<Record>,
}

/// A context that stays for the next build of the same project.
pub(crate) struct Shared {
    path: PathBuf,
    lock: File,
}

impl Shared {
    /// None while another build uses it.
    pub fn open(base: &Path, project: &str) -> Result<Option<Self>> {
        let key = Key::new("project").part(project).finish();
        let parent = base.join("build").join("contexts");
        let path = parent.join(format!("{KEPT}{}", &key[..32]));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .context("creating the build context")?;
        // A cleanup may have removed the directory in between.
        let Some(lock) = present(File::open(&path))? else {
            return Ok(None);
        };
        let found = self::lock(&lock, libc::LOCK_EX | libc::LOCK_NB).is_ok()
            && fs::metadata(&path).is_ok_and(|now| {
                lock.metadata()
                    .is_ok_and(|own| (own.dev(), own.ino()) == (now.dev(), now.ino()))
            });
        Ok(found.then_some(Self { path, lock }))
    }

    fn files(&self) -> Vec<Record> {
        let kept = fs::read(self.path.join("files"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Kept>(&bytes).ok())
            .unwrap_or_default();
        // After a crash, files can be empty that were complete before.
        if boot().is_ok_and(|boot| boot == kept.boot) {
            kept.files
        } else {
            Vec::new()
        }
    }
}

fn boot() -> io::Result<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
}

/// How a kept context becomes the one of this build.
pub(crate) struct Update {
    /// Entries that need not be sent.
    pub same: Vec<bool>,
    /// Paths to remove, entries before their directories.
    gone: Vec<String>,
    /// Nothing that is there can be used.
    fresh: bool,
    files: Vec<Record>,
}

impl Update {
    pub fn new(shared: Option<&Shared>, files: Vec<Record>) -> Self {
        Self::between(shared.map(Shared::files).unwrap_or_default(), files)
    }

    fn between(before: Vec<Record>, files: Vec<Record>) -> Self {
        // The types in Go's file modes.
        let kind = |record: &Record| (record.mode & !0o777 & !(0b1101 << 20), record.plain);
        let known: HashMap<&str, &Record> = before
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        let now: HashMap<&str, &Record> = files
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        let mut gone: Vec<String> = before
            .iter()
            .filter(|old| {
                let new = now.get(old.path.as_str());
                new.is_none_or(|new| kind(new) != kind(old))
            })
            .map(|old| old.path.clone())
            .collect();
        gone.sort_unstable_by(|a, b| b.cmp(a));
        Self {
            // Directories get their times again, because changes inside
            // replace them. Links are too small to matter.
            same: files
                .iter()
                .map(|file| {
                    // Archives give whole seconds, and often the same ones to
                    // every version of a file. Such a time proves nothing.
                    let telling = file.mtime % 1_000_000_000 != 0;
                    file.plain && telling && known.get(file.path.as_str()) == Some(&file)
                })
                .collect(),
            gone,
            fresh: before.is_empty(),
            files,
        }
    }

    fn prepare(&self, shared: &Shared) -> Result<()> {
        let context = shared.path.join("context");
        // Until the new list is written, nothing may trust the content.
        remove_if_present(&shared.path.join("files"))?;
        if self.fresh && context.try_exists()? {
            fs::remove_dir_all(&context)?;
        }
        if !context.try_exists()? {
            DirBuilder::new().mode(0o755).create(&context)?;
        }
        let root = File::open(&context)?;
        for path in &self.gone {
            let (parent, name) = match path.rsplit_once('/') {
                Some((parent, name)) => (parent, name),
                None => ("", path.as_str()),
            };
            let parent = beneath::open(&root, parent, libc::O_PATH | libc::O_DIRECTORY)?;
            let parent = parent.with_context(|| format!("removing {path:?}"))?;
            let name = beneath::c_path(name)?;
            let unlink = |flags| {
                // SAFETY: a live descriptor and name.
                beneath::check(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
            };
            match unlink(0) {
                Err(error) if error.raw_os_error() == Some(libc::EISDIR) => {
                    unlink(libc::AT_REMOVEDIR).map(drop)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result.map(drop),
            }
            .with_context(|| format!("removing {path:?} of the last context"))?;
        }
        Ok(())
    }

    fn finish(&self, shared: &Shared) -> Result<()> {
        let kept = Kept {
            boot: boot()?,
            files: self.files.clone(),
        };
        fs::write(shared.path.join("files"), serde_json::to_vec(&kept)?)?;
        Ok(())
    }
}

/// None if there is no such file.
fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    present(fs::remove_file(path)).map(drop)
}

impl Options {
    pub fn skip_cache(&self, stage: Option<&str>) -> bool {
        self.no_cache || self.no_cache_filter.matches(stage)
    }

    /// Get a context from an address that the client sent. It is complete
    /// once the worker has ended.
    pub fn fetch(&self, base: &Path, address: &str, files: &Files) -> Result<(Address, Worker)> {
        let source = Source::address(address)?;
        // This API has no way to lend an SSH agent.
        Address::start(base, &source, files, self.keeps_git(), None)
    }

    pub fn keeps_git(&self) -> bool {
        self.args.iter().any(|(name, value)| {
            name == "BUILDKIT_CONTEXT_KEEP_GIT_DIR" && matches!(value.as_str(), "1" | "true")
        })
    }
}

/// Kept contexts have this in front of their name.
const KEPT: &str = "kept-";
/// Without a build, they go after a week.
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// A private directory for one uploaded context. The lock tells later builds
/// whether its owner is still alive.
pub(super) struct Upload {
    pub base: PathBuf,
    pub(super) path: PathBuf,
    _lock: File,
    keep: bool,
}

fn lock(file: &File, flags: i32) -> io::Result<()> {
    // SAFETY: a live descriptor.
    beneath::check(unsafe { libc::flock(file.as_raw_fd(), flags) }).map(drop)
}

/// What killed builds left behind and what nobody has used for long, each
/// with its lock.
fn unused(parent: &Path) -> Result<(Vec<PathBuf>, Vec<File>)> {
    let (mut stale, mut locks) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(parent)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(KEPT) {
            let used = fs::metadata(path.join("files")).and_then(|file| file.modified());
            let age = used.ok().and_then(|used| used.elapsed().ok());
            if age.is_some_and(|age| age < KEEP) {
                continue;
            }
        }
        // Builds that end remove their own at any time.
        let Some(directory) = present(File::open(&path))? else {
            continue;
        };
        if lock(&directory, libc::LOCK_EX | libc::LOCK_NB).is_ok() {
            stale.push(path);
            locks.push(directory);
        }
    }
    Ok((stale, locks))
}

impl Upload {
    pub(super) fn create(base: &Path) -> Result<Self> {
        let parent = base.join("build").join("contexts");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)?;
        let all = File::open(&parent)?;
        lock(&all, libc::LOCK_EX)?;
        // The locks keep them unused until they are gone.
        let (stale, _locks) = unused(&parent)?;
        if !stale.is_empty() {
            remove(base, &stale)?;
        }
        let path = (0u32..)
            .map(|n| parent.join(format!("{}-{n}", std::process::id())))
            .find(|path| !path.exists())
            .context("no free name for the build context")?;
        DirBuilder::new().mode(0o700).create(&path)?;
        let own = File::open(&path)?;
        lock(&own, libc::LOCK_EX)?;
        Ok(Self {
            base: base.to_owned(),
            path,
            _lock: own,
            keep: false,
        })
    }

    pub(super) fn context(&self) -> PathBuf {
        self.path.join("context")
    }

    /// Run something as the owner of all files in the context.
    pub(super) fn inside<T: Serialize + serde::de::DeserializeOwned>(
        &self,
        work: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        run(|| {
            identity::enter(&self.base)?;
            worker::follow_parent()?;
            // SAFETY: umask has no failure mode.
            unsafe { libc::umask(0o022) };
            work()
        })
    }

    fn write(&self, (text, ignore): &(String, Option<String>)) -> Result<()> {
        fs::write(self.path.join("Dockerfile"), text)?;
        let place = self.path.join("Dockerfile.dockerignore");
        match ignore {
            Some(ignore) => fs::write(place, ignore)?,
            None => remove_if_present(&place)?,
        }
        Ok(())
    }

    /// Use it without removing it. The original has to live longer.
    fn borrowed(&self) -> Result<Self> {
        Ok(Self {
            base: self.base.clone(),
            path: self.path.clone(),
            _lock: self._lock.try_clone()?,
            keep: true,
        })
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        if let Err(error) = remove(&self.base, std::slice::from_ref(&self.path)) {
            eprintln!("bolt: cannot remove a build context: {error:#}");
        }
    }
}

// Uploaded directories can have modes that keep their own user out. Root of
// the user namespace can still remove them.
fn remove(base: &Path, paths: &[PathBuf]) -> Result<()> {
    run(|| {
        identity::enter(base)?;
        worker::follow_parent()?;
        for path in paths {
            present(fs::remove_dir_all(path))?;
        }
        Ok(())
    })
}

/// Run something that changes the identity of its process.
pub(super) fn run<T: Serialize + serde::de::DeserializeOwned>(
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    Ok(worker::wait_any(&mut vec![Worker::start(0, work)?])?.1)
}

/// The client has closed its end.
fn gone(client: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: one writable byte, which stays in the socket's queue.
    unsafe {
        libc::recv(
            client.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        ) == 0
    }
}

/// An uploaded build that is ready to start.
pub(crate) struct Build<'a> {
    base: &'a Path,
    options: &'a Options,
    upload: Upload,
    /// The directories among the extra contexts, in their order.
    extra: Vec<Upload>,
}

/// Bring a kept context up to date. `body` has only the changes.
fn kept(base: &Path, shared: Shared, update: &Update, body: impl Read) -> Result<Upload> {
    run(|| {
        identity::enter(base)?;
        worker::follow_parent()?;
        // SAFETY: umask has no failure mode.
        unsafe { libc::umask(0o022) };
        update.prepare(&shared)?;
        let root = File::open(shared.path.join("context"))?;
        Writer::upload(&root, body).context("reading the build context")?;
        update.finish(&shared)
    })?;
    Ok(Upload {
        base: base.to_owned(),
        path: shared.path,
        _lock: shared.lock,
        keep: true,
    })
}

/// Unpack a context that only this build uses. `then` sees its files.
pub(super) fn unpacked(
    upload: &Upload,
    mut body: impl Read,
    drain: bool,
    then: impl FnOnce(&File) -> Result<()>,
) -> Result<()> {
    prepared(upload, |root| {
        Writer::upload(root, &mut body).context("reading the build context")?;
        if drain {
            io::copy(&mut body, &mut io::sink()).context("reading the build context")?;
        }
        then(root)
    })
}

/// Let `fill` write a context that only this build uses, as its owner.
pub(super) fn prepared(upload: &Upload, fill: impl FnOnce(&File) -> Result<()>) -> Result<()> {
    upload.inside(|| {
        let path = upload.context();
        DirBuilder::new().mode(0o755).create(&path)?;
        fill(&File::open(&path)?)
    })
}

impl<'a> Build<'a> {
    /// Read the whole context. Errors until here are the client's mistakes.
    /// `drain` also reads what follows the archive. The caller cannot do it,
    /// because another process has read from `body`.
    pub fn receive(
        base: &'a Path,
        options: &'a Options,
        body: impl Read,
        drain: bool,
    ) -> Result<Self> {
        let upload = Upload::create(base)?;
        unpacked(&upload, body, drain, |root| {
            if let Some(files) = &options.files {
                return upload.write(files);
            }
            let name = &options.dockerfile;
            let text = engine::read_inside(root, name, dockerfile::MAX_FILE)?
                .with_context(|| format!("cannot locate the Dockerfile {name:?}"))?;
            // Outside of the context, so that no link in it decides what is read.
            fs::write(upload.path.join("Dockerfile"), text)?;
            Ok(())
        })?;
        Ok(Self {
            base,
            options,
            upload,
            extra: Vec::new(),
        })
    }

    /// The same for a context that is here already. It stays with its owner.
    pub fn fetched(base: &'a Path, options: &'a Options, context: &Address) -> Result<Self> {
        let upload = &context.0;
        if let Some(files) = &options.files {
            upload.write(files)?;
        }
        Ok(Self {
            base,
            options,
            upload: upload.borrowed()?,
            extra: Vec::new(),
        })
    }

    /// Use a fetched directory as the next of the extra contexts.
    pub fn add_fetched(&mut self, context: &Address) -> Result<()> {
        self.extra.push(context.0.borrowed()?);
        Ok(())
    }

    /// The same for a context that is kept. `body` has only the changes.
    pub fn update(
        base: &'a Path,
        options: &'a Options,
        shared: Shared,
        update: &Update,
        body: impl Read,
    ) -> Result<Self> {
        let upload = kept(base, shared, update, body)?;
        if let Some(files) = &options.files {
            upload.write(files)?;
        }
        Ok(Self {
            base,
            options,
            upload,
            extra: Vec::new(),
        })
    }

    /// Receive the next directory of the extra contexts.
    pub fn add(&mut self, shared: Option<Shared>, update: &Update, body: impl Read) -> Result<()> {
        self.extra.push(match shared {
            Some(shared) => kept(self.base, shared, update, body)?,
            None => {
                let upload = Upload::create(self.base)?;
                unpacked(&upload, body, false, |_| Ok(()))?;
                upload
            }
        });
        Ok(())
    }

    /// Build the image. `progress` gets the output and returns false when
    /// nobody reads it any more.
    pub fn run(
        &self,
        client: &UnixStream,
        mut progress: impl FnMut(&[u8]) -> bool,
    ) -> Result<String> {
        let (mut reader, writer) = worker::pipe()?;
        let worker = Worker::start(0, || {
            super::replace(writer.as_fd(), 2)?;
            let _streams = super::Streams::redirect()?;
            let built = self.engine()?;
            if built.changed {
                engine::sync_later(self.base);
            }
            Ok(built.id)
        })?;
        drop(writer);
        let mut buffer = [0; 16384];
        let mut watch = true;
        loop {
            let mut fds = [reader.as_raw_fd(), client.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let count = if watch { 2 } else { 1 };
            // SAFETY: the list and its descriptors stay live during the call.
            if unsafe { libc::poll(fds.as_mut_ptr(), count, -1) } < 0 {
                let error = io::Error::last_os_error();
                ensure!(error.kind() == io::ErrorKind::Interrupted, error);
                continue;
            }
            if watch && fds[1].revents != 0 {
                // Dropping the worker stops the build.
                ensure!(!gone(client), "the client has cancelled the build");
                watch = false;
            }
            if fds[0].revents != 0 {
                match reader.read(&mut buffer)? {
                    0 => break,
                    n => ensure!(progress(&buffer[..n]), "the client has gone away"),
                }
            }
        }
        Ok(worker::wait_any(&mut vec![worker])?.1)
    }

    fn engine(&self) -> Result<engine::Built> {
        let options = self.options;
        let mut args = Env::default();
        for (name, value) in &options.args {
            args.set(name, value);
        }
        let mut extra = self.extra.iter();
        let mut contexts = options.contexts.clone();
        for (name, source) in &mut contexts {
            if let Named::Directory(path) = source {
                let upload = extra.next();
                *path = upload
                    .with_context(|| format!("the build context {name} is missing"))?
                    .context();
            }
        }
        let obtain = |base: &Path, name: &str, platform: &Platform, policy: Policy| {
            registry::obtain_with(base, name, platform, policy, &|local| {
                let remote = Remote::parse(name)?;
                let credentials = options.credentials.get(&remote.registry).cloned();
                registry::pull_as(
                    base,
                    &remote,
                    local,
                    platform.clone(),
                    credentials,
                    &registry::Terminal,
                )?;
                image::stream::settle()
            })
        };
        engine::build(
            self.base,
            &engine::Request {
                context: &self.upload.context(),
                contexts: &contexts,
                dockerfile: &self.upload.path.join("Dockerfile"),
                args,
                target: options.target.as_deref(),
                skip_cache: &|stage| options.skip_cache(stage),
                pull: options.pull,
                tags: options.tags.iter().map(String::as_str).collect(),
                output: options.output.as_ref(),
                labels: &options.labels,
                secrets: &options.secrets,
                ssh: &options.ssh,
                hosts: &options.hosts,
                cache_from: &[],
                cache_to: None,
                platform: options.platform.clone().unwrap_or_else(Platform::native),
                offline: options.offline,
                obtain: &obtain,
                lasting: self.upload.keep,
                // Kept and fetched contexts are Bolt's own directories.
                private: self.upload.keep,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_context_only_gets_what_changed() {
        const DIRECTORY: u64 = 1 << 31;
        let record = |path: &str, mode: u64, mtime: i64| Record {
            path: path.into(),
            mode,
            size: 1,
            mtime,
            plain: mode & DIRECTORY == 0,
        };
        let before = vec![
            record("a", 0o644, 1),
            record("b", 0o644, 1),
            record("c", 0o644, 1),
            record("d", DIRECTORY | 0o755, 1),
            record("d/e", 0o644, 1),
            record("f", 0o644, 1),
        ];
        let now = vec![
            record("a", 0o644, 1),
            record("b", 0o644, 2),
            record("c", 0o755, 1),
            record("d", 0o644, 1),
            record("f", 0o644, 1),
            record("f2", 0o644, 1),
        ];
        let update = Update::between(before, now.clone());
        assert_eq!(update.same, [true, false, false, false, true, false]);
        assert_eq!(update.gone, ["d/e", "d"]);
        assert!(!update.fresh);
        let unpacked = vec![record("a", 0o644, 5_000_000_000)];
        assert_eq!(Update::between(unpacked.clone(), unpacked).same, [false]);
        let first = Update::between(Vec::new(), now);
        assert!(first.fresh && first.gone.is_empty() && !first.same.contains(&true));
    }

    #[test]
    fn builds_that_start_and_end_together_do_not_disturb_each_other() {
        let base = std::env::temp_dir().join(format!("bolt-uploads-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let base = &base;
                scope.spawn(move || {
                    for round in 0..200 {
                        let name = format!("{thread}-{round}");
                        let directory = base.join("build/contexts").join(name);
                        fs::create_dir_all(&directory).unwrap();
                        if thread % 2 == 0 {
                            unused(&base.join("build/contexts")).unwrap();
                        }
                        present(fs::remove_dir_all(&directory)).unwrap();
                    }
                });
            }
        });
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn clients_are_asked_for_what_a_dockerfile_uses() {
        let text = "FROM reg.lan:5000/a AS one\nFROM scratch\nCOPY --from=one /a /\n\
            COPY --from=busybox /b /\nRUN --mount=type=secret,id=key --mount=type=cache,target=/c x\n\
            RUN --mount=type=secret,target=/root/.token x\nRUN --mount=type=ssh x\n\
            RUN --mount=type=ssh,id=deploy --mount=type=ssh x\n";
        let found = wants(text, &Options::default()).unwrap();
        assert_eq!(found.registries, ["reg.lan:5000", "docker.io"]);
        assert_eq!(found.secrets, ["key", ".token"]);
        assert_eq!(found.agents, ["default", "deploy"]);
        for (source, asks) in [
            ("git@h:r.git", true),
            ("$FROM", true),
            ("https://h/r.git", false),
        ] {
            let text = format!("FROM a\nADD {source} /\nADD {source} /b/\n");
            let found = wants(&text, &Options::default()).unwrap();
            assert_eq!(found.agents == ["default"], asks, "{source}");
        }
        let variable = "FROM a\nRUN --mount=type=secret,id=$X x\n";
        assert!(wants(variable, &Options::default()).is_err());
    }

    #[test]
    fn ignore_rules_are_sent_in_docker_s_form() {
        let text = "\u{feff}# note\n /a/./b/ \n\n! c/../d\n.\n**/*.log\n";
        assert_eq!(patterns(text).unwrap(), ["a/b", "!d", "**/*.log"]);
        assert!(patterns("!\n").is_err());
    }
}
