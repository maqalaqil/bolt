//! Run a build plan on Bolt's own layers. Each step that changes files gets a
//! snapshot above the layers before it, and a commit is only a rename.
use super::{
    cache::{now, Cache, Hit, Key},
    dockerfile::{self, Dockerfile, Instruction},
    expand::Env,
    hashes::Hashes,
    ignore::Ignore,
    plan::{Plan, Source, Unsupported},
    state::{Action, Copy, Run, State},
    tree::{self, Tree},
    worker::{self, Worker},
    write::Writer,
};
use crate::{
    image::{
        self,
        layers::{self, ImageConfig, Layer, Snapshot},
    },
    network,
    registry::{self, Policy},
    runtime::{self, identity, Job},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

/// More stages than this wait for a free process.
const MAX_WORKERS: usize = 8;
/// Digests of smaller layers are not worth a process of their own.
const LARGE: u64 = 1 << 20;

pub struct Request<'a> {
    pub context: &'a Path,
    pub dockerfile: &'a Path,
    pub args: Env,
    pub target: Option<&'a str>,
    pub no_cache: bool,
    pub pull: bool,
    pub tags: Vec<&'a str>,
}

/// A finished stage, or one that is being built.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Stage {
    layers: Vec<Layer>,
    state: State,
    config: ImageConfig,
    created: String,
}

struct Engine<'a> {
    base: &'a Path,
    request: &'a Request<'a>,
    plan: &'a Plan,
    cache: Cache,
    context: Tree,
    hashes: Hashes,
    images: HashMap<String, Stage>,
    done: HashMap<usize, Stage>,
    network: Option<(network::Session, network::Mode)>,
    hashing: Vec<libc::pid_t>,
    /// Stop at the first step that the cache does not have.
    probing: bool,
    /// The layers of the current stage become part of the image.
    published: bool,
}

/// A stage between two of its steps.
struct Progress {
    index: usize,
    stage: Stage,
    steps: Vec<Instruction>,
    next: usize,
}

fn read_limited(path: &Path, limit: u64) -> Result<String> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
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
fn ignore_rules(request: &Request) -> Result<Ignore> {
    let mut own = request.dockerfile.as_os_str().to_owned();
    own.push(".dockerignore");
    for path in [PathBuf::from(own), request.context.join(".dockerignore")] {
        if path.try_exists()? {
            return Ignore::parse(&read_limited(&path, super::ignore::MAX_FILE)?)
                .with_context(|| format!("reading {}", path.display()));
        }
    }
    Ok(Ignore::default())
}

/// Build and tag an image. An `Unsupported` error means that nothing was
/// published and that another builder can take over.
pub fn build(base: &Path, request: &Request) -> Result<String> {
    let text = read_limited(request.dockerfile, dockerfile::MAX_FILE)?;
    let file = Dockerfile::parse(&text)?;
    if let Some(syntax) = &file.syntax {
        let name = syntax.trim_start_matches("docker.io/");
        if name != "docker/dockerfile" && !name.starts_with("docker/dockerfile:1") {
            return Err(Unsupported(format!("the Dockerfile frontend {syntax}")).into());
        }
    }
    let plan = Plan::new(file, &request.args, request.target)?;
    let context = Tree::context(request.context, ignore_rules(request)?)?;
    // Pulls run as the calling user, before this process changes identity.
    let names = plan.images()?;
    let policy = if request.pull {
        Policy::Always
    } else {
        Policy::Missing
    };
    let mut resolved = Vec::new();
    for name in names {
        let image = registry::obtain(base, &name, policy)
            .with_context(|| format!("loading base image {name}"))?;
        resolved.push((name, image));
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
        hashes: Hashes::load(&cache.hashes(request.context)),
        cache,
        context,
        images: HashMap::new(),
        done: HashMap::new(),
        network: None,
        hashing: Vec::new(),
        probing: false,
        published: false,
    };
    for (name, image) in resolved {
        let stage = engine.load(&image)?;
        engine.images.insert(name, stage);
    }
    engine.check()?;
    engine.stages()?;
    let id = engine.finish()?;
    if let Err(error) = engine.hashes.store() {
        eprintln!("bolt: cannot save file digests: {error:#}");
    }
    Ok(id)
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

fn chain(layers: &[Layer]) -> String {
    layers
        .iter()
        .fold(Key::new("chain"), |key, layer| key.part(layer.key()))
        .finish()
}

impl Engine<'_> {
    fn scratch(&self) -> Stage {
        Stage {
            layers: Vec::new(),
            state: State::new(None, self.plan.escape),
            config: ImageConfig::new(ARCH),
            created: now(),
        }
    }

    fn load(&self, image: &image::Resolved) -> Result<Stage> {
        let layers = layers::of_root(&image.root)?;
        for layer in &layers {
            image::claim_owners(self.base, layer.key(), true)?;
        }
        let mut config = match image.config_bytes()? {
            Some(bytes) => ImageConfig::from_parent(&bytes)?,
            None => {
                // A flattened import has settings but no history.
                let mut config = ImageConfig::new(ARCH);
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

    fn start(&self, source: &Source) -> Result<(Stage, Vec<Instruction>)> {
        match source {
            Source::Scratch => Ok((self.scratch(), Vec::new())),
            Source::Stage(index) => {
                let mut stage = self
                    .done
                    .get(index)
                    .context("stages are in the wrong order")?
                    .clone();
                let triggers = stage.state.triggers();
                stage.state = stage.state.inherit();
                Ok((stage, self.parse_triggers(&triggers)?))
            }
            Source::Image(name) => {
                let mut stage = self.images.get(name).context("missing base image")?.clone();
                let triggers = stage.config.value()["config"]["OnBuild"].clone();
                let triggers: Vec<String> = triggers
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|text| text.as_str().map(str::to_owned))
                    .collect();
                Ok((stage, self.parse_triggers(&triggers)?))
            }
        }
    }

    fn parse_triggers(&self, triggers: &[String]) -> Result<Vec<Instruction>> {
        triggers
            .iter()
            .map(|text| {
                let step = dockerfile::parse_instruction(text, 0, self.plan.escape)
                    .with_context(|| format!("ONBUILD {text}"))?;
                // The plan has already been made without this dependency.
                if step.flag("from")?.is_some() {
                    return Err(Unsupported("ONBUILD COPY --from in a base image".into()).into());
                }
                Ok(step)
            })
            .collect()
    }

    /// Go through every instruction once before any command runs, so that a
    /// mistake or a handover to BuildKit costs nothing.
    fn check(&mut self) -> Result<()> {
        let plan = self.plan;
        for &index in &plan.order {
            let (mut stage, triggers) = self.start(&plan.stages[index].from)?;
            for step in triggers.iter().chain(&plan.stages[index].steps) {
                stage.state.apply(step, &self.request.args, &plan.globals)?;
            }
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
                let (stage, mut steps) = self.start(&plan.stages[index].from)?;
                steps.extend(plan.stages[index].steps.iter().cloned());
                stopped.push(Progress {
                    index,
                    stage,
                    steps,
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
        if progress.steps[progress.next..].iter().any(runs) {
            self.start_network()?;
        }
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
        let count = progress.steps.len();
        self.published = plan.publishes(index);
        while let Some(step) = progress.steps.get(progress.next) {
            let stage = &mut progress.stage;
            let before = self.probing.then(|| stage.state.clone());
            let done = stage.state.apply(step, &self.request.args, &plan.globals)?;
            let title = format!("[{label} {}/{count}] {}", progress.next + 1, step.text);
            let hit = match &done.action {
                Action::None => None,
                Action::Run(run) => Some(self.run(stage, run, &title)?),
                Action::Workdir(path) => Some(self.workdir(stage, path, &title)?),
                Action::Copy(copy) => Some(self.copy(index, stage, copy, &title)?),
            };
            let mut history = json!({
                "created": stage.created,
                "created_by": done.history,
                "comment": "buildkit.dockerfile.v0",
            });
            match hit {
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

    fn lookup(&self, key: &str, title: &str) -> Option<Hit> {
        if self.request.no_cache {
            return None;
        }
        let hit = self.cache.get(key)?;
        eprintln!("CACHED {title}");
        Some(hit)
    }

    fn commit(&mut self, snapshot: Snapshot, keys: &[&str], size: u64) -> Result<Hit> {
        let hit = Hit {
            layer: snapshot.commit()?,
            created: now(),
        };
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
        let key = Key::new("workdir")
            .part(chain(&stage.layers))
            .part(path)
            .part(stage.state.user())
            .finish();
        if let Some(hit) = self.lookup(&key, title) {
            return Ok(Some(hit));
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
        let mut key = Key::new("copy")
            .part(chain(below))
            .part([u8::from(copy.add), u8::from(copy.link)])
            .part(&copy.target)
            .part(copy.chown.as_deref().unwrap_or("-"))
            .part(copy.chmod.as_deref().unwrap_or("-"));
        for (name, text) in &copy.inline {
            key = key.part(name).part(text);
        }
        let common = key.finish();
        // Unchanged layers mean unchanged files. Only otherwise is it worth
        // looking at the content of another stage.
        let source = match &copy.from {
            None => None,
            Some(from) => Some(match self.plan.source(index, from) {
                Source::Scratch => bail!("cannot copy from scratch"),
                Source::Stage(index) => self.done.get(&index).context("missing stage")?,
                Source::Image(name) => self.images.get(&name).context("missing image")?,
            }),
        };
        let quick = source.map(|source| {
            copy.sources
                .iter()
                .fold(Key::new("from").part(&common), |key, path| key.part(path))
                .part(chain(&source.layers))
                .finish()
        });
        if let Some(hit) = quick.as_ref().and_then(|key| self.lookup(key, title)) {
            return Ok(Some(hit));
        }
        let mount_point = self.mount_point();
        let opened;
        let (tree, items) = match source {
            Some(source) => {
                ensure!(!source.layers.is_empty(), "the source stage is empty");
                opened = Tree::stage(layers::open(self.base, &source.layers, &mount_point)?);
                let items = opened.select(&copy.sources, &mut Hashes::none())?;
                (&opened, items)
            }
            None => {
                let items = self.context.select(&copy.sources, &mut self.hashes)?;
                (&self.context, items)
            }
        };
        let key = Key::new("content")
            .part(&common)
            .part(tree::digest(&items))
            .finish();
        if let Some(hit) = self.lookup(&key, title) {
            if let Some(quick) = &quick {
                self.cache.put(quick, &hit)?;
            }
            return Ok(Some(hit));
        }
        if self.probing {
            return Ok(None);
        }
        eprintln!("{title}");
        let size = items
            .iter()
            .flat_map(|item| &item.entries)
            .map(|entry| entry.size)
            .sum();
        let snapshot = Snapshot::create(self.base, below)?;
        let root = snapshot.open(&mount_point)?;
        if copy.link && copy.chown.as_ref().is_some_and(|user| !numeric(user)) {
            return Err(Unsupported("--link with a named owner".into()).into());
        }
        Writer::new(&root, copy.chown.as_deref(), copy.chmod.as_deref())?
            .copy(tree, copy, &items)?;
        drop(root);
        let keys: Vec<&str> = [Some(&key), quick.as_ref()]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        self.commit(snapshot, &keys, size).map(Some)
    }

    fn run(&mut self, stage: &Stage, run: &Run, title: &str) -> Result<Option<Hit>> {
        let mut key = Key::new("run")
            .part(chain(&stage.layers))
            .part(&run.user)
            .part(&run.cwd)
            .part((run.args.len() as u64).to_le_bytes());
        for arg in &run.args {
            key = key.part(arg);
        }
        for (name, value) in &run.env.0 {
            key = key.part(name).part(value);
        }
        let key = key.finish();
        if let Some(hit) = self.lookup(&key, title) {
            return Ok(Some(hit));
        }
        ensure!(
            !stage.layers.is_empty(),
            "RUN needs a base image with a program"
        );
        if self.probing {
            return Ok(None);
        }
        eprintln!("{title}");
        let snapshot = Snapshot::create(self.base, &stage.layers)?;
        let root = layers::stack(self.base, &stage.layers)?;
        let mut job = Job {
            args: run.args.iter().map(Into::into).collect(),
            entrypoint: Some(Vec::new()),
            env: run
                .env
                .0
                .iter()
                .chain(&run.hidden)
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
            cwd: run.cwd.as_str().into(),
            hostname: "buildkitsandbox".into(),
            user: crate::config::User::parse(&run.user)?,
            disk: Some(snapshot.directory()),
            ..Job::default()
        };
        self.connect(&mut job)?;
        let mut process = runtime::spawn(&root, &job)?;
        let code = match &mut self.network {
            Some((session, _)) => session.wait(&mut process)?,
            None => process.wait()?,
        };
        drop(process);
        if let Some((_, mode)) = &mut self.network {
            *mode = std::mem::take(&mut job.network);
        }
        drop(job);
        ensure!(code == 0, "{title}: exit code {code}");
        remove_stubs(&snapshot.upper(), &root)?;
        let hit = self.commit(snapshot, &[&key], LARGE)?;
        Ok(Some(hit))
    }

    /// All steps share one private network with outbound access. It starts
    /// with the first command that really runs.
    fn start_network(&mut self) -> Result<()> {
        if self.network.is_none() {
            let mut first = Job::default();
            first.network.set("slirp")?;
            let session = network::Session::start([&mut first])?;
            self.network = Some((session, first.network));
        }
        Ok(())
    }

    fn connect(&mut self, job: &mut Job) -> Result<()> {
        self.start_network()?;
        if let Some((_, mode)) = &mut self.network {
            job.network = std::mem::take(mode);
        }
        Ok(())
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

/// Mount points that the launch had to create are not part of the result.
fn remove_stubs(upper: &Path, root: &Path) -> Result<()> {
    let lowers = layers::lowers(root)?;
    let existed = |name: &str| {
        lowers
            .iter()
            .find_map(|lower| fs::symlink_metadata(lower.join(name)).ok())
            .is_some()
    };
    for name in [
        "etc/resolv.conf",
        "etc/hosts",
        "etc/hostname",
        "etc",
        "dev",
        "proc",
        "sys",
    ] {
        let path = upper.join(name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if existed(name) {
            continue;
        }
        if meta.is_dir() {
            // Only an empty directory can be removed this way.
            match fs::remove_dir(&path) {
                Err(e) if e.raw_os_error() != Some(libc::ENOTEMPTY) => return Err(e.into()),
                _ => {}
            }
        } else if meta.is_file() && meta.len() == 0 {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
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
