//! Run a build plan on Bolt's own layers. Each step that changes files gets a
//! snapshot above the layers before it, and a commit is only a rename.
use super::{
    beneath,
    cache::{now, Cache, Hit, Key},
    contexts::Named,
    dockerfile::{self, Dockerfile, Instruction},
    download::{self, Download},
    expand::Env,
    git,
    hashes::Hashes,
    hosts::Host,
    ignore::Ignore,
    plan::{self, Plan, Source, Unsupported},
    state::{self, Action, Copy, State},
    transfer::{self, Import, Step},
    tree::{self, Filter, Item, Tree},
    worker::{self, Worker},
    write::{Part, Writer},
};
use crate::{
    image::{
        self, diff,
        layers::{self, ImageConfig, Layer, Snapshot},
        store::Platform,
    },
    network,
    registry::Policy,
    runtime::identity,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

#[path = "run.rs"]
mod run;

/// More stages than this wait for a free process.
const MAX_WORKERS: usize = 8;
/// Digests of smaller layers are not worth a process of their own.
const LARGE: u64 = 1 << 20;

pub struct Request<'a> {
    pub context: &'a Path,
    /// More sources, by the names that a Dockerfile uses for them.
    pub contexts: &'a [(String, Named)],
    pub dockerfile: &'a Path,
    pub args: Env,
    pub target: Option<&'a str>,
    pub skip_cache: &'a dyn Fn(Option<&str>) -> bool,
    pub pull: bool,
    pub tags: Vec<&'a str>,
    /// Gets the files of the last stage as a tar archive. The store then gets
    /// no image.
    pub output: Option<&'a File>,
    /// Added to the image after the last step.
    pub labels: &'a [(String, String)],
    /// Values for secret mounts, by ID. They are never stored or shown.
    pub secrets: &'a [(String, Vec<u8>)],
    /// Sockets of SSH agents, by ID.
    pub ssh: &'a [(String, PathBuf)],
    /// More names for the commands, with their addresses.
    pub hosts: &'a [Host],
    /// Finds or pulls a base image.
    pub obtain: &'a dyn Fn(&Path, &str, &Platform, Policy) -> Result<image::Resolved>,
    pub platform: Platform,
    /// Commands get no network, whatever the Dockerfile says.
    pub offline: bool,
    pub cache_from: &'a [transfer::Place],
    pub cache_to: Option<&'a transfer::Place>,
    /// The same directory will be built again, so remember its file digests.
    pub lasting: bool,
    /// Only Bolt writes the context, never twice in one tick of the clock,
    /// so digests of files it has just written count at once.
    pub private: bool,
}

/// A finished stage, or one that is being built.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Stage {
    layers: Vec<Layer>,
    state: State,
    config: ImageConfig,
    created: String,
}

type Recorded = BTreeMap<String, (Step, Layer)>;

struct Engine<'a> {
    base: &'a Path,
    request: &'a Request<'a>,
    plan: &'a Plan,
    cache: Cache,
    context: Tree,
    hashes: Hashes,
    images: HashMap<plan::Image, Stage>,
    done: HashMap<usize, Stage>,
    network: Option<(network::Session, network::Mode)>,
    hashing: Vec<libc::pid_t>,
    /// Stop at the first step that the cache does not have.
    probing: bool,
    /// Addresses are asked once per build, whichever process needs them.
    id: String,
    changed: Cell<bool>,
    imports: Vec<Import>,
    /// Keys describe content instead of the names in this store.
    portable: Cell<bool>,
    /// Set while the steps are collected for an export.
    recorded: RefCell<Option<Recorded>>,
    /// The layers of the current stage become part of the image.
    published: bool,
    /// Skip layer lookups for this stage, including during parallel probing.
    skip_cache: bool,
}

/// A stage between two of its steps.
struct Progress {
    index: usize,
    stage: Stage,
    next: usize,
}

/// Read a small text file below `root`, or None if it does not exist.
pub fn read_inside(root: &File, path: &str, limit: u64) -> Result<Option<String>> {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK;
    match beneath::open(root, path.trim_start_matches('/'), flags)? {
        Ok(file) => read_file(file, Path::new(path), limit).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("opening {path}")),
    }
}

fn read_limited(path: &Path, limit: u64) -> Result<String> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    read_file(file, path, limit)
}

fn read_file(file: File, path: &Path, limit: u64) -> Result<String> {
    ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut text = String::new();
    let count = file
        .take(limit + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(count as u64 <= limit, "{} is too large", path.display());
    Ok(text)
}

// `FILE.dockerignore` next to the Dockerfile wins over the context's file.
fn ignore_rules(request: &Request, context: &File) -> Result<Ignore> {
    let mut own = request.dockerfile.as_os_str().to_owned();
    own.push(".dockerignore");
    let own = PathBuf::from(own);
    let text = if own.try_exists()? {
        read_limited(&own, super::ignore::MAX_FILE)?
    } else {
        // A link in an untrusted context must not reach a file outside it.
        match read_inside(context, ".dockerignore", super::ignore::MAX_FILE)? {
            Some(text) => text,
            None => return Ok(Ignore::default()),
        }
    };
    Ignore::parse(&text).context("reading the .dockerignore file")
}

/// An extra context, which has ignore rules of its own.
fn directory(path: &Path) -> Result<Tree> {
    let root = File::open(path).with_context(|| format!("opening {path:?}"))?;
    let rules = read_inside(&root, ".dockerignore", super::ignore::MAX_FILE)?;
    let rules = Ignore::parse(&rules.unwrap_or_default());
    Tree::context(path, rules.with_context(|| format!("in {path:?}"))?)
}

pub struct Built {
    /// Empty if the files went to an archive instead.
    pub id: String,
    /// Whether the build added layers, which still need a flush.
    pub changed: bool,
}

/// A target listing must use the same Dockerfile frontend as a build.
pub(super) fn parse(text: &str) -> Result<Dockerfile> {
    let file = Dockerfile::parse(text)?;
    if let Some(syntax) = &file.syntax {
        let name = syntax.trim_start_matches("docker.io/");
        if name != "docker/dockerfile" && !name.starts_with("docker/dockerfile:1") {
            return Err(Unsupported(format!("the Dockerfile frontend {syntax}")).into());
        }
    }
    Ok(file)
}

/// Build and tag an image. An `Unsupported` error means that nothing was
/// published and that another builder can take over.
pub fn build(base: &Path, request: &Request) -> Result<Built> {
    let text = read_limited(request.dockerfile, dockerfile::MAX_FILE)?;
    let file = parse(&text)?;
    let mut plan = Plan::new(
        file,
        &request.args,
        request.target,
        &request.platform,
        request.contexts,
    )?;
    plan.label(request.labels);
    let root = File::open(request.context).context("opening the build context")?;
    let context = Tree::context(request.context, ignore_rules(request, &root)?)?;
    // Pulls run as the calling user, before this process changes identity.
    let policy = if request.pull {
        Policy::Always
    } else {
        Policy::Missing
    };
    let mut resolved: Vec<(plan::Image, image::Resolved)> = Vec::new();
    // Instructions that a base image brings along can name more images.
    while let Some(wanted) = plan
        .images()?
        .into_iter()
        .find(|image| resolved.iter().all(|(known, _)| known != image))
    {
        let image = (request.obtain)(base, &wanted.name, &wanted.platform, policy)
            .with_context(|| format!("loading base image {}", wanted.name))?;
        if let Some(bytes) = image.config_bytes()? {
            let config: Value = serde_json::from_slice(&bytes)?;
            plan.trigger(&wanted, &config["config"]["OnBuild"])?;
        }
        resolved.push((wanted, image));
    }
    identity::enter(base)?;
    if !identity::mapped() {
        let reason = identity::limitation().unwrap_or_default();
        return Err(Unsupported(format!("no subordinate user IDs ({reason})")).into());
    }
    // The change of identity cleared this setting.
    worker::follow_parent()?;
    private_mounts()?;
    // New directories get the same mode for every user.
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(0o022) };
    let cache = Cache::open(base)?;
    let _lease = layers::lease(base)?;
    let mut engine = Engine {
        base,
        request,
        plan: &plan,
        hashes: if request.lasting {
            Hashes::load(&cache.hashes(request.context)).private(request.private)
        } else {
            Hashes::none()
        },
        cache,
        context,
        images: HashMap::new(),
        done: HashMap::new(),
        network: None,
        hashing: Vec::new(),
        probing: false,
        id: download::build_id(),
        changed: Cell::new(false),
        imports: request.cache_from.iter().filter_map(Import::open).collect(),
        portable: Cell::new(false),
        recorded: RefCell::new(None),
        published: false,
        skip_cache: false,
    };
    for (name, image) in resolved {
        let stage = engine.load(&image)?;
        engine.images.insert(name, stage);
    }
    engine.check()?;
    engine.stages()?;
    let id = engine.finish()?;
    if let Some(place) = request.cache_to {
        engine
            .export(place)
            .with_context(|| format!("writing the build cache to {:?}", place.path))?;
    }
    if !request.lasting {
        // The directory is about to disappear.
    } else if let Err(error) = engine.hashes.store() {
        eprintln!("bolt: cannot save file digests: {error:#}");
    }
    Ok(Built {
        id,
        changed: engine.changed.get(),
    })
}

fn private_mounts() -> Result<()> {
    // SAFETY: the launcher is single threaded. Later mounts stay private.
    unsafe {
        if libc::unshare(libc::CLONE_NEWNS) < 0
            || libc::mount(
                c"none".as_ptr(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            ) < 0
        {
            return Err(io::Error::last_os_error()).context("creating a private mount namespace");
        }
    }
    Ok(())
}

/// Whether the kernel hands programs of another platform to an emulator that
/// also works inside of containers.
fn emulated(platform: &Platform) -> bool {
    let names: &[&str] = match platform.architecture.as_str() {
        "amd64" => &["qemu-x86_64", "rosetta", "FEX-x86_64"],
        "arm64" => &["qemu-aarch64"],
        "arm" => &["qemu-arm"],
        "386" => &["qemu-i386", "FEX-x86"],
        other => return registered(&format!("qemu-{other}")),
    };
    names.iter().any(|name| registered(name))
}

fn registered(name: &str) -> bool {
    let path = Path::new("/proc/sys/fs/binfmt_misc").join(name);
    std::fs::read_to_string(path).is_ok_and(|text| {
        let fixed = |line: &str| line.strip_prefix("flags:").is_some_and(|f| f.contains('F'));
        text.starts_with("enabled") && text.lines().any(fixed)
    })
}

impl Engine<'_> {
    fn scratch(&self, platform: &Platform) -> Stage {
        let mut config = ImageConfig::new(&platform.architecture);
        if let Some(variant) = &platform.variant {
            config.value()["variant"] = json!(variant);
        }
        Stage {
            layers: Vec::new(),
            state: State::new(None, self.plan.escape),
            config,
            created: now(),
        }
    }

    fn chain(&self, layers: &[Layer]) -> Result<String> {
        if !self.portable.get() {
            let key = Key::new("chain");
            let key = layers.iter().fold(key, |key, layer| key.part(layer.key()));
            return Ok(key.finish());
        }
        let mut key = Key::new("content chain");
        for layer in layers {
            key = key.part(layer.diff_id(self.base)?);
        }
        Ok(key.finish())
    }

    fn recording(&self) -> bool {
        self.recorded.borrow().is_some()
    }

    /// The same step in every store. `make` must use `chain` for layers.
    fn portable_key(&self, make: &dyn Fn(&Self) -> Result<String>) -> Result<String> {
        self.portable.set(true);
        let key = make(self);
        self.portable.set(false);
        key
    }

    /// Look a step up in this store, then in the caches from elsewhere.
    fn find(
        &self,
        below: &[Layer],
        title: &str,
        make: &dyn Fn(&Self) -> Result<String>,
    ) -> Result<(String, Option<Hit>)> {
        let key = make(self)?;
        if self.recording() {
            let hit = self.cache.get(&key);
            if let Some(hit) = &hit {
                let name = self.portable_key(make)?;
                let step = Step {
                    layer: hit.layer.diff_id(self.base)?,
                    created: hit.created.clone(),
                };
                if let Some(recorded) = self.recorded.borrow_mut().as_mut() {
                    recorded.insert(name, (step, hit.layer.clone()));
                }
            }
            return Ok((key, hit));
        }
        if self.skip_cache {
            return Ok((key, None));
        }
        let mut hit = self.cache.get(&key);
        if hit.is_none() && !self.imports.is_empty() {
            hit = self.restore(below, &self.portable_key(make)?);
            if let Some(hit) = &hit {
                self.cache.put(&key, hit)?;
            }
        }
        if hit.is_some() {
            eprintln!("CACHED {title}");
        }
        Ok((key, hit))
    }

    /// A layer from another cache. Whatever is wrong with it, the step can
    /// still run.
    fn restore(&self, below: &[Layer], key: &str) -> Option<Hit> {
        let mode = match below.last() {
            Some(top) => top.path(self.base).metadata().ok()?.mode(),
            None => 0o755,
        };
        self.imports.iter().find_map(|import| {
            let step = import.step(key)?;
            let layer = match import.layer(self.base, step, mode) {
                Ok(layer) => layer?,
                Err(error) => {
                    eprintln!("bolt: cannot use a cached layer: {error:#}");
                    return None;
                }
            };
            image::claim_owners(self.base, layer.key(), true).ok()?;
            self.changed.set(true);
            Some(Hit {
                layer,
                created: step.created.clone(),
            })
        })
    }

    /// Go through the finished build once more, now that every step is in the
    /// cache and every layer has a digest.
    fn export(&mut self, place: &transfer::Place) -> Result<()> {
        eprintln!("exporting the build cache");
        let plan = self.plan;
        self.done.clear();
        *self.recorded.get_mut() = Some(Recorded::new());
        self.probing = true;
        for &index in &plan.order {
            let keep = place.all || plan.publishes(index);
            let before = self.recorded.borrow().clone();
            let mut progress = Progress {
                index,
                stage: self.start(index)?,
                next: 0,
            };
            ensure!(
                self.advance(&mut progress)?,
                "a step is no longer in the local cache"
            );
            self.done.insert(index, progress.stage);
            if !keep {
                *self.recorded.get_mut() = before;
            }
        }
        self.probing = false;
        let steps = self.recorded.take().unwrap_or_default();
        transfer::export(self.base, place, steps)
    }

    fn load(&self, image: &image::Resolved) -> Result<Stage> {
        let layers = image.layers()?;
        for layer in &layers {
            image::claim_owners(self.base, layer.key(), true)?;
        }
        let mut config = match image.config_bytes()? {
            Some(bytes) => ImageConfig::from_parent(&bytes)?,
            None => {
                // A flattened import has settings but no history.
                let mut config = ImageConfig::new(&Platform::native().architecture);
                config.value()["config"] = serde_json::to_value(image.defaults())?;
                let created = "1970-01-01T00:00:00Z";
                config.value()["created"] = json!(created);
                for layer in &layers {
                    let step = json!({"created": created, "created_by": "bolt import"});
                    config.layer(&layer.diff_id(self.base)?, step);
                }
                config
            }
        };
        let value = config.value();
        let created = value["created"].as_str().map_or_else(now, str::to_owned);
        let mut state = State::new(Some(&value["config"]), self.plan.escape);
        state.author = value["author"].as_str().map(str::to_owned);
        Ok(Stage {
            layers,
            state,
            config,
            created,
        })
    }

    fn start(&self, index: usize) -> Result<Stage> {
        let stage = &self.plan.stages[index];
        match &stage.from {
            Source::Scratch => Ok(self.scratch(&stage.platform)),
            Source::Stage(index) => {
                let mut stage = self
                    .done
                    .get(index)
                    .context("stages are in the wrong order")?
                    .clone();
                stage.state = stage.state.inherit();
                Ok(stage)
            }
            Source::Image(image) => Ok(self
                .images
                .get(image)
                .context("missing base image")?
                .clone()),
        }
    }

    /// Go through every instruction once before any command runs, so that a
    /// mistake or a handover to BuildKit costs nothing.
    fn check(&mut self) -> Result<()> {
        let plan = self.plan;
        for &index in &plan.order {
            let mut stage = self.start(index)?;
            for step in &plan.stages[index].steps {
                stage.state.apply(step, &self.request.args, &plan.globals)?;
            }
            let platform = &plan.stages[index].platform;
            let runs = |step: &Instruction| matches!(step.kind, dockerfile::Kind::Run(_));
            ensure!(
                *platform == Platform::native()
                    || !plan.stages[index].steps.iter().any(runs)
                    || emulated(platform),
                "RUN for {platform} needs an emulator, such as the qemu-user-static package"
            );
            self.done.insert(index, stage);
        }
        self.done.clear();
        Ok(())
    }

    /// Build all needed stages, and those at the same time that do not need
    /// each other.
    fn stages(&mut self) -> Result<()> {
        let plan = self.plan;
        let mut waiting = plan
            .order
            .iter()
            .map(|&index| Ok((index, plan.needs(index)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut stopped: Vec<Progress> = Vec::new();
        let mut workers: Vec<Worker> = Vec::new();
        loop {
            let (ready, rest): (Vec<_>, Vec<_>) = waiting
                .into_iter()
                .partition(|(_, needs)| needs.iter().all(|stage| self.done.contains_key(stage)));
            waiting = rest;
            for (index, _) in ready {
                let stage = self.start(index)?;
                stopped.push(Progress {
                    index,
                    stage,
                    next: 0,
                });
            }
            if stopped.is_empty() && workers.is_empty() {
                return Ok(());
            }
            if let ([_], true) = (stopped.as_slice(), workers.is_empty()) {
                for mut progress in stopped.drain(..) {
                    self.advance(&mut progress)?;
                    self.done.insert(progress.index, progress.stage);
                }
                continue;
            }
            // Cached steps need no process of their own.
            let mut missed = Vec::new();
            let before = self.done.len();
            for mut progress in stopped.drain(..) {
                self.probing = true;
                let finished = self.advance(&mut progress);
                self.probing = false;
                if finished? {
                    self.done.insert(progress.index, progress.stage);
                } else {
                    missed.push(progress);
                }
            }
            stopped = missed;
            if self.done.len() > before || (stopped.len() == 1 && workers.is_empty()) {
                continue;
            }
            for progress in stopped.drain(..) {
                if workers.len() >= MAX_WORKERS {
                    let (index, stage) = worker::wait_any(&mut workers)?;
                    self.done.insert(index, stage);
                }
                workers.push(self.fork(progress)?);
            }
            let (index, stage) = worker::wait_any(&mut workers)?;
            self.done.insert(index, stage);
        }
    }

    fn fork(&mut self, mut progress: Progress) -> Result<Worker> {
        // One shared network, unless only copies are left to do.
        let runs = |step: &Instruction| matches!(step.kind, dockerfile::Kind::Run(_));
        if self.plan.stages[progress.index].steps[progress.next..]
            .iter()
            .any(runs)
        {
            self.start_network()?;
        }
        self.changed.set(true);
        Worker::start(progress.index, || {
            // Both mount at the same place, and the parent watches the network.
            private_mounts()?;
            self.hashing.clear();
            if let Some((session, _)) = &mut self.network {
                std::mem::forget(std::mem::take(session));
            }
            self.advance(&mut progress)?;
            self.wait_for_hashes();
            Ok(progress.stage)
        })
    }

    /// Run the remaining steps. False means that a step was not in the cache
    /// while probing.
    fn advance(&mut self, progress: &mut Progress) -> Result<bool> {
        let plan = self.plan;
        let index = progress.index;
        let label = plan.stages[index]
            .name
            .clone()
            .unwrap_or_else(|| format!("stage-{index}"));
        let steps = &plan.stages[index].steps;
        let count = steps.len();
        self.published = plan.publishes(index);
        self.skip_cache = (self.request.skip_cache)(plan.stages[index].name.as_deref());
        while let Some(step) = steps.get(progress.next) {
            let stage = &mut progress.stage;
            let before = self.probing.then(|| stage.state.clone());
            let done = stage.state.apply(step, &self.request.args, &plan.globals)?;
            let title = format!("[{label} {}/{count}] {}", progress.next + 1, step.text);
            let hit = match &done.action {
                Action::None => None,
                Action::Run(run) => Some(self.run(index, &stage.layers, run, &title)?),
                Action::Workdir(path) => Some(self.workdir(stage, path, &title)?),
                Action::Copy(copy) => Some(self.copy(index, stage, copy, &title)?),
            };
            let mut history = json!({
                "created": stage.created,
                "created_by": done.history,
                "comment": "buildkit.dockerfile.v0",
            });
            match hit {
                None if done.history.is_empty() => {}
                None => stage.config.empty_layer(history),
                Some(Some(hit)) => {
                    stage.created = hit.created;
                    history["created"] = json!(stage.created);
                    stage.layers.push(hit.layer);
                    // The real digest replaces this after the last step.
                    stage.config.layer("", history);
                }
                Some(None) => {
                    if let Some(state) = before {
                        stage.state = state;
                    }
                    return Ok(false);
                }
            }
            progress.next += 1;
        }
        Ok(true)
    }

    fn commit(&mut self, snapshot: Snapshot, keys: &[&str], size: u64) -> Result<Hit> {
        let hit = Hit {
            layer: snapshot.commit()?,
            created: now(),
        };
        self.changed.set(true);
        for key in keys {
            self.cache.put(key, &hit)?;
        }
        // The next step does not need the digest, so compute it beside it.
        if self.published && size >= LARGE {
            self.hash_in_background(&hit.layer)?;
        }
        Ok(hit)
    }

    fn mount_point(&self) -> PathBuf {
        self.base.join("launch")
    }

    fn workdir(&mut self, stage: &Stage, path: &str, title: &str) -> Result<Option<Hit>> {
        let (key, hit) = self.find(&stage.layers, title, &|engine| {
            Ok(Key::new("workdir")
                .part(engine.chain(&stage.layers)?)
                .part(path)
                .part(stage.state.user())
                .finish())
        })?;
        if hit.is_some() {
            return Ok(hit);
        }
        if self.probing {
            return Ok(None);
        }
        eprintln!("{title}");
        let snapshot = Snapshot::create(self.base, &stage.layers)?;
        let root = snapshot.open(&self.mount_point())?;
        Writer::workdir(&root, path, stage.state.user())?;
        drop(root);
        self.commit(snapshot, &[&key], 0).map(Some)
    }

    fn copy(
        &mut self,
        index: usize,
        stage: &Stage,
        copy: &Copy,
        title: &str,
    ) -> Result<Option<Hit>> {
        let below: &[Layer] = if copy.link { &[] } else { &stage.layers };
        let common = |engine: &Self| -> Result<String> {
            let mut key = Key::new("copy")
                .part(engine.chain(below)?)
                .part([u8::from(copy.add), u8::from(copy.link)])
                .part(&copy.target)
                .part(copy.chown.as_deref().unwrap_or("-"))
                .part(copy.chmod.as_deref().unwrap_or("-"));
            for (name, text) in &copy.inline {
                key = key.part(name).part(text);
            }
            if copy.parents || copy.keep_git || !copy.exclude.is_empty() || copy.unpack.is_some() {
                key = key
                    .part([u8::from(copy.parents), u8::from(copy.keep_git)])
                    .part(format!("{:?}", copy.unpack))
                    .part(format!("{:?}", copy.exclude));
            }
            Ok(key.finish())
        };
        // Unchanged layers mean unchanged files. Only otherwise is it worth
        // looking at the content of another stage.
        let source = match &copy.from {
            None => None,
            Some(from) => Some(match self.plan.source(index, from) {
                Source::Scratch => bail!("cannot copy from scratch"),
                Source::Stage(index) => self.done.get(&index).context("missing stage")?,
                Source::Image(image) => self.images.get(&image).context("missing image")?,
            }),
        };
        let mut quick = None;
        if let Some(source) = source {
            let (key, hit) = self.find(below, title, &|engine| {
                let key = Key::new("from").part(common(engine)?);
                let key = copy.sources.iter().fold(key, |key, path| key.part(path));
                Ok(key.part(engine.chain(&source.layers)?).finish())
            })?;
            if hit.is_some() && !self.recording() {
                return Ok(hit);
            }
            quick = Some(key);
        }
        let mount_point = self.mount_point();
        let filter = Filter {
            parents: copy.parents,
            exclude: Ignore::patterns(&copy.exclude)?,
        };
        let (opened, extra);
        let downloads = self.download(copy, &filter)?;
        let parts = match source {
            Some(source) => {
                ensure!(!source.layers.is_empty(), "the source stage is empty");
                opened = Tree::stage(layers::open(self.base, &source.layers, &mount_point)?);
                vec![Part {
                    tree: &opened,
                    items: opened.select(&copy.sources, &filter, &mut Hashes::none())?,
                    unpack: false,
                }]
            }
            None => {
                let tree = match &self.plan.stages[index].context {
                    Some(path) => {
                        extra = directory(path)?;
                        &extra
                    }
                    None => &self.context,
                };
                let mut parts = Vec::new();
                let remote = |source: &String| copy.add && state::is_remote(source);
                // The order of the sources decides which file wins.
                for group in copy.sources.chunk_by(|a, b| !remote(a) && !remote(b)) {
                    parts.push(match downloads.get(&group[0]) {
                        Some((_, tree, items)) => Part {
                            tree,
                            items: items.clone(),
                            unpack: copy.unpack == Some(true),
                        },
                        None => Part {
                            tree,
                            items: tree.select(group, &filter, &mut self.hashes)?,
                            unpack: copy.add && copy.unpack != Some(false),
                        },
                    });
                }
                parts
            }
        };
        let digest = parts
            .iter()
            .fold(Key::new("sources"), |key, part| {
                key.part(tree::digest(&part.items))
            })
            .finish();
        let (key, hit) = self.find(below, title, &|engine| {
            Ok(Key::new("content")
                .part(common(engine)?)
                .part(&digest)
                .finish())
        })?;
        if let Some(hit) = hit {
            if let Some(quick) = &quick {
                self.cache.put(quick, &hit)?;
            }
            return Ok(Some(hit));
        }
        if self.probing {
            return Ok(None);
        }
        eprintln!("{title}");
        let size = parts
            .iter()
            .flat_map(|part| &part.items)
            .flat_map(|item| &item.entries)
            .map(|entry| entry.size)
            .sum();
        let snapshot = Snapshot::create(self.base, below)?;
        let root = snapshot.open(&mount_point)?;
        if copy.link && copy.chown.as_ref().is_some_and(|user| !numeric(user)) {
            bail!("--link cannot look up names, use numbers in --chown");
        }
        Writer::new(&root, copy.chown.as_deref(), copy.chmod.as_deref())?.copy(copy, &parts)?;
        drop(root);
        let keys: Vec<&str> = [Some(&key), quick.as_ref()]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        self.commit(snapshot, &keys, size).map(Some)
    }

    /// Get the current version of every address that this step names.
    #[allow(clippy::type_complexity)]
    fn download(
        &self,
        copy: &Copy,
        filter: &Filter,
    ) -> Result<HashMap<String, (File, Tree, Vec<Item>)>> {
        if !copy.add {
            return Ok(HashMap::new());
        }
        let mut found = HashMap::new();
        let agent = git::lent(self.request.ssh);
        for source in copy.sources.iter().filter(|s| state::is_remote(s)) {
            let download = Download::new(self.base, source, copy.keep_git, agent)?;
            download.refresh(copy.checksum.as_deref(), &self.id)?;
            found.insert(source.clone(), download);
        }
        // Lock only after all downloads. Two steps that need the same files
        // in another order would otherwise wait for each other.
        found
            .into_iter()
            .map(|(source, download)| Ok((source, download.select(filter)?)))
            .collect()
    }

    fn hash_in_background(&mut self, layer: &Layer) -> Result<()> {
        // SAFETY: the launcher is single threaded. The child never returns.
        match unsafe { libc::fork() } {
            -1 => Err(io::Error::last_os_error()).context("starting a hash worker"),
            0 => {
                let code = i32::from(layer.diff_id(self.base).is_err());
                // SAFETY: leave without running the parent's destructors.
                unsafe { libc::_exit(code) }
            }
            pid => {
                self.hashing.push(pid);
                Ok(())
            }
        }
    }

    fn wait_for_hashes(&mut self) {
        for pid in self.hashing.drain(..) {
            // A failed worker only means that the digest is computed here.
            // SAFETY: an unreaped child of this process.
            while unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) } < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }

    fn finish(&mut self) -> Result<String> {
        self.wait_for_hashes();
        let mut stage = self
            .done
            .remove(&self.plan.target)
            .context("missing target stage")?;
        if let Some(output) = self.request.output {
            self.archive(&stage.layers, output)
                .context("writing the files of the build")?;
            return Ok(String::new());
        }
        if stage.layers.is_empty() {
            return Err(Unsupported("an image without files".into()).into());
        }
        // The configuration lists every layer. Those of this build still need
        // their digests, and sit on top of the ones from the base image.
        let mut digests = match stage.config.value()["rootfs"]["diff_ids"].take() {
            Value::Array(digests) => digests,
            _ => bail!("the image config has no layer list"),
        };
        for (digest, layer) in digests.iter_mut().rev().zip(stage.layers.iter().rev()) {
            if digest == "sha256:" {
                *digest = json!(format!("sha256:{}", layer.diff_id(self.base)?));
            }
        }
        let value = stage.config.value();
        value["rootfs"]["diff_ids"] = json!(digests);
        value["config"] = Value::Object(stage.state.config.clone());
        value["created"] = json!(stage.created);
        if let Some(author) = &stage.state.author {
            value["author"] = json!(author);
        }
        layers::publish(
            self.base,
            &stage.config.to_bytes(),
            &stage.layers,
            &self.request.tags,
        )
    }

    fn archive(&self, files: &[Layer], output: &File) -> Result<()> {
        let mut output = BufWriter::with_capacity(1 << 18, output);
        if files.is_empty() {
            tar::Builder::new(&mut output).finish()?;
        } else {
            let root = layers::open(self.base, files, &self.mount_point())?;
            diff::write(Path::new(&beneath::proc_path(&root)), &mut output)?;
        }
        Ok(output.flush()?)
    }
}

impl Drop for Engine<'_> {
    fn drop(&mut self) {
        for pid in self.hashing.drain(..) {
            // SAFETY: unreaped children of this process.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
        }
    }
}

fn numeric(user: &str) -> bool {
    user.split(':')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Flush the new layers after the caller has its answer.
pub fn sync_later(base: &Path) {
    // SAFETY: the launcher is single threaded. The child never returns.
    if unsafe { libc::fork() } != 0 {
        return;
    }
    let run = || -> Result<()> {
        // A pipe that the caller reads to its end must not wait for this.
        let null = File::options().read(true).write(true).open("/dev/null")?;
        // SAFETY: plain descriptor and session calls in a disposable child.
        unsafe {
            libc::setsid();
            for fd in 0..3 {
                libc::dup2(null.as_raw_fd(), fd);
            }
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
        }
        std::mem::forget(null);
        Cache::open(base)?.sync()
    };
    let code = i32::from(run().is_err());
    // SAFETY: leave without running the parent's destructors.
    unsafe { libc::_exit(code) }
}
