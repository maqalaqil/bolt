//! RUN steps and what they can see besides the files of their stage.
use super::{beneath, layers, Engine, Key, LARGE};
use crate::{
    build::{
        cache::Hit,
        caches,
        expand::Env,
        hashes::Hashes,
        hosts,
        mount::{Kind, Mount},
        plan::Source,
        prepared::{Prepared, Target},
        ssh,
        state::{Copy, Run},
        tree::{self, Filter, Item, Tree},
        worker::Worker,
        write::{Part, Writer},
    },
    image::layers::{Layer, Snapshot},
    network,
    runtime::{self, scratch::Directory, Job},
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    cell::Cell,
    ffi::CString,
    fs::{self, DirBuilder, File},
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
};

/// Where the files of a mount come from.
enum Files {
    /// Nothing, or something that the cache key must not depend on.
    None,
    Context(Vec<Item>),
    Layers(Vec<Layer>),
}

/// Mounts at the launch point, the last one on top. They go away with this
/// value. Copies of them that were made before stay.
struct Place {
    path: PathBuf,
    count: Cell<usize>,
}

impl Place {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            count: Cell::new(0),
        }
    }

    fn mounted(&self) -> Result<File> {
        self.count.set(self.count.get() + 1);
        Ok(File::open(&self.path)?)
    }

    fn memory(&self, options: &str) -> Result<File> {
        let path = CString::new(self.path.as_os_str().as_encoded_bytes())?;
        let options = CString::new(options)?;
        // SAFETY: live, NUL-terminated strings.
        beneath::check(unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                path.as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NODEV | libc::MS_NOSUID,
                options.as_ptr().cast(),
            )
        })
        .context("mounting memory for a build step")?;
        self.mounted()
    }

    /// The merged files of a chain, or a single layer where it is stored.
    fn layers(&self, base: &Path, chain: &[Layer]) -> Result<File> {
        ensure!(!chain.is_empty(), "the source of a mount is empty");
        if layers::attach(base, chain, &self.path)? {
            return self.mounted();
        }
        Ok(File::open(chain[0].path(base))?)
    }

    /// A writable view of a directory. Its changes go into `scratch`.
    fn writable(&self, lower: &File, scratch: &Directory) -> Result<File> {
        let lower = PathBuf::from(beneath::proc_path(lower));
        fs::set_permissions(
            scratch.path().join("upper"),
            lower.metadata()?.permissions(),
        )?;
        let writable = Some((scratch.path(), "volatile"));
        layers::mount(
            &[lower],
            writable,
            &self.path,
            libc::MS_NODEV | libc::MS_NOSUID,
        )?;
        self.mounted()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let Ok(path) = CString::new(self.path.as_os_str().as_encoded_bytes()) else {
            return;
        };
        for _ in 0..self.count.get() {
            // SAFETY: a live path in this process's own mount namespace.
            unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) };
        }
    }
}

/// Everything that has to live as long as the command runs.
#[derive(Default)]
struct Held {
    mounts: Vec<Prepared>,
    variables: Vec<(String, String)>,
    /// By key, because one step can mount the same cache twice.
    caches: Vec<(String, caches::Cache)>,
    _scratch: Vec<Directory>,
    _agents: Vec<Worker>,
}

/// Empty mount points that were created in the stage, outermost first.
#[derive(Default)]
struct Stubs(Vec<PathBuf>);

impl Stubs {
    fn create(root: &File, mounts: &[Prepared]) -> Result<Self> {
        let mut stubs = Vec::new();
        let mut done: Vec<&Path> = Vec::new();
        for mount in mounts {
            let target = mount.target();
            // These appear only inside another mount, or in the private /dev.
            let inside = |outer: &&Path| target != *outer && target.starts_with(outer);
            if done.iter().any(inside)
                || ["/dev", "/proc", "/sys"]
                    .iter()
                    .any(|outer| target.starts_with(outer))
            {
                continue;
            }
            done.push(target);
            let place = Target::open(root, target, mount.directory())
                .with_context(|| format!("creating mount target {target:?}"))?;
            let mut path = beneath::location(root, &place.existing)?
                .context("a mount target is outside the image")?;
            for name in place.made {
                path.push(name);
                stubs.push(path.clone());
            }
        }
        Ok(Self(stubs))
    }

    /// Only what is still empty was made for the mount alone.
    fn remove(&self, upper: &File) -> Result<()> {
        let mut paths = self.0.iter().rev();
        paths.try_for_each(|path| beneath::remove_empty(upper, path))
    }
}

fn own(path: &Path, mount: &Mount, mode: u32) -> Result<()> {
    std::os::unix::fs::chown(path, Some(mount.uid), Some(mount.gid))
        .with_context(|| format!("setting owner {}:{}", mount.uid, mount.gid))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

impl Engine<'_> {
    fn files(&mut self, index: usize, mount: &Mount) -> Result<Files> {
        let from = match (&mount.kind, &mount.from) {
            (Kind::Bind, None) => {
                let items = self.context.select(
                    std::slice::from_ref(&mount.source),
                    &Filter::default(),
                    &mut self.hashes,
                )?;
                ensure!(items.len() == 1, "a mount needs exactly one source");
                return Ok(Files::Context(items));
            }
            (Kind::Bind | Kind::Cache { .. }, Some(from)) => from,
            _ => return Ok(Files::None),
        };
        Ok(Files::Layers(
            match self.plan.source(index, from) {
                Source::Scratch => bail!("cannot mount files from scratch"),
                Source::Stage(index) => self.done.get(&index).context("missing stage")?,
                Source::Image(image) => self.images.get(&image).context("missing image")?,
            }
            .layers
            .clone(),
        ))
    }

    fn offline(&self, run: &Run) -> bool {
        run.offline || self.request.offline
    }

    /// A key that looks only at layer names, and one that looks at content.
    /// The second one still matches after a stage produced the same files.
    fn run_keys(
        &self,
        below: &[Layer],
        run: &Run,
        files: &[Files],
        content: bool,
    ) -> Result<String> {
        let mut key = Key::new("run")
            .part(self.chain(below)?)
            .part(&run.user)
            .part(&run.cwd)
            .part((run.args.len() as u64).to_le_bytes());
        for arg in &run.args {
            key = key.part(arg);
        }
        for (name, value) in &run.env.0 {
            key = key.part(name).part(value);
        }
        if self.offline(run) {
            key = key.part("offline");
        }
        if !self.request.hosts.is_empty() {
            key = key.part("hosts").part(hosts::file(self.request.hosts));
        }
        if let Some((path, text)) = &run.script {
            key = key.part("script").part(path).part(text);
        }
        for (mount, files) in run.mounts.iter().zip(files) {
            key = key.part("mount").part(serde_json::to_vec(mount)?);
            key = match files {
                Files::None => key,
                Files::Context(items) => key.part(tree::digest(items)),
                // A cache keeps its content whatever its first files were.
                Files::Layers(_) if mount.kind != Kind::Bind => key,
                Files::Layers(layers) if content => {
                    let root = layers::open(self.base, layers, &self.mount_point())?;
                    let items = Tree::stage(root)
                        .select(
                            std::slice::from_ref(&mount.source),
                            &Filter::default(),
                            &mut Hashes::none(),
                        )
                        .context("reading the source of a mount")?;
                    key.part("content").part(tree::digest(&items))
                }
                Files::Layers(layers) => key.part(self.chain(layers)?),
            };
        }
        Ok(key.finish())
    }

    pub(super) fn run(
        &mut self,
        index: usize,
        below: &[Layer],
        run: &Run,
        title: &str,
    ) -> Result<Option<Hit>> {
        let files = run
            .mounts
            .iter()
            .map(|mount| self.files(index, mount))
            .collect::<Result<Vec<_>>>()?;
        let key = |engine: &Self, content| engine.run_keys(below, run, &files, content);
        let (quick, hit) = self.find(below, title, &|engine| key(engine, false))?;
        if hit.is_some() && !self.recording() {
            return Ok(hit);
        }
        let mut keys = vec![quick];
        if run
            .mounts
            .iter()
            .zip(&files)
            .any(|(mount, files)| mount.kind == Kind::Bind && matches!(files, Files::Layers(_)))
        {
            let (key, hit) = self.find(below, title, &|engine| key(engine, true))?;
            if let Some(hit) = hit {
                self.cache.put(&keys[0], &hit)?;
                return Ok(Some(hit));
            }
            keys.push(key);
        }
        if hit.is_some() {
            return Ok(hit);
        }
        ensure!(!below.is_empty(), "RUN needs a base image with a program");
        if self.probing {
            return Ok(None);
        }
        eprintln!("{title}");
        let snapshot = Snapshot::create(self.base, below)?;
        let mut held = self.hold(run, &files)?;
        let mut stubs = Stubs::default();
        if !held.mounts.is_empty() {
            held.mounts
                .sort_by_key(|mount| mount.target().components().count());
            snapshot.edit(&self.mount_point(), |root| {
                stubs = Stubs::create(root, &held.mounts)?;
                Ok(())
            })?;
        }
        let root = layers::chain(self.base, below)?;
        let code = self.execute(&root, &snapshot, run, &mut held)?;
        drop(held);
        ensure!(code == 0, "{title}: exit code {code}");
        let upper = File::open(snapshot.upper())?;
        stubs.remove(&upper)?;
        remove_stubs(&upper, &root)?;
        // The key describes the files as they were before the command.
        for (mount, files) in run.mounts.iter().zip(&files) {
            if let Files::Context(items) = files {
                let now = self.context.select(
                    std::slice::from_ref(&mount.source),
                    &Filter::default(),
                    &mut self.hashes,
                );
                ensure!(
                    now.is_ok_and(|now| tree::digest(&now) == tree::digest(items)),
                    "{:?} changed during the build",
                    mount.source
                );
            }
        }
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        self.commit(snapshot, &keys, LARGE).map(Some)
    }

    fn execute(
        &mut self,
        root: &Path,
        snapshot: &Snapshot,
        run: &Run,
        held: &mut Held,
    ) -> Result<i32> {
        let mut env = Env::default();
        for (name, value) in run.env.0.iter().chain(&run.hidden).chain(&held.variables) {
            env.set(name, value);
        }
        let mut job = Job {
            args: run.args.iter().map(Into::into).collect(),
            entrypoint: Some(Vec::new()),
            env: env
                .0
                .iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
            cwd: run.cwd.as_str().into(),
            hostname: "buildkitsandbox".into(),
            user: crate::config::User::parse(&run.user)?,
            disk: Some(snapshot.directory()),
            prepared: std::mem::take(&mut held.mounts),
            ..Job::default()
        };
        if self.offline(run) {
            job.network.set("none")?;
            return runtime::spawn(root, &job)?.wait();
        }
        self.start_network()?;
        if let Some((_, mode)) = &mut self.network {
            job.network = std::mem::take(mode);
        }
        let mut process = runtime::spawn(root, &job)?;
        let code = match &mut self.network {
            Some((session, _)) => session.wait(&mut process)?,
            None => process.wait()?,
        };
        drop(process);
        if let Some((_, mode)) = &mut self.network {
            *mode = std::mem::take(&mut job.network);
        }
        Ok(code)
    }

    /// All steps share one private network with outbound access. It starts
    /// with the first command that really runs.
    pub(super) fn start_network(&mut self) -> Result<()> {
        if self.network.is_none() {
            let mut first = Job::default();
            first.network.set("slirp")?;
            let session = network::Session::start([&mut first])?;
            self.network = Some((session, first.network));
        }
        Ok(())
    }

    /// Make the mounts of one step ready to be attached.
    fn hold(&mut self, run: &Run, files: &[Files]) -> Result<Held> {
        let mut held = Held::default();
        if !self.request.hosts.is_empty() {
            let place = Place::new(self.mount_point());
            let _root = place.memory("mode=755")?;
            let path = self.mount_point().join("hosts");
            fs::write(&path, hosts::file(self.request.hosts))?;
            let mount = Prepared::new(&File::open(path)?, "/etc/hosts", false)?;
            held.mounts.push(mount);
        }
        let mut order: Vec<_> = run.mounts.iter().zip(files).collect();
        // Locks are taken in one order everywhere, so that two steps never
        // wait for each other.
        order.sort_by_key(|(mount, _)| match &mount.kind {
            Kind::Cache { id, .. } => (0, id.as_str()),
            _ => (1, ""),
        });
        for (mount, files) in order {
            self.prepare(mount, files, &mut held)
                .with_context(|| format!("preparing the mount at {}", mount.target))?;
        }
        if let Some((path, text)) = &run.script {
            let place = Place::new(self.mount_point());
            let root = place.memory("mode=755")?;
            let path = Path::new(path);
            let name = path.file_name().context("invalid script name")?;
            let directory = path.parent().and_then(Path::to_str);
            let file = self.mount_point().join(name);
            fs::write(&file, text)?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
            let directory = directory.context("invalid script path")?;
            held.mounts.push(Prepared::new(&root, directory, true)?);
        }
        Ok(held)
    }

    fn prepare(&mut self, mount: &Mount, files: &Files, held: &mut Held) -> Result<()> {
        let place = Place::new(self.mount_point());
        let source = match &mount.kind {
            Kind::Bind => return self.bind(mount, files, &place, held),
            Kind::Cache { id, sharing } => {
                // Other first files or another owner mean another cache.
                let mut key = Key::new("cache")
                    .part(id)
                    .part(mount.mode.unwrap_or(0o755).to_le_bytes())
                    .part(mount.uid.to_le_bytes())
                    .part(mount.gid.to_le_bytes());
                if let Files::Layers(layers) = files {
                    key = key.part(self.chain(layers)?).part(&mount.source);
                }
                let key = key.finish();
                if let Some((_, cache)) = held.caches.iter().find(|(name, _)| *name == key) {
                    let source = File::open(&cache.data)?;
                    held.mounts
                        .push(Prepared::new(&source, &mount.target, mount.read_only)?);
                    return Ok(());
                }
                let wait = || eprintln!("waiting for another build that uses cache {id}");
                let cache = caches::Cache::open(self.base, &key, *sharing, wait, |path| {
                    DirBuilder::new().mode(0o700).create(path)?;
                    if let Files::Layers(chain) = files {
                        let tree = Tree::stage(place.layers(self.base, chain)?);
                        write(&tree, &mount.source, &File::open(path)?, "/")?;
                    }
                    own(path, mount, mount.mode.unwrap_or(0o755))
                })?;
                let source = File::open(&cache.data)?;
                held.caches.push((key, cache));
                source
            }
            Kind::Tmpfs { size } => place.memory(&match size {
                Some(size) => format!("mode=1777,size={size}"),
                None => "mode=1777".into(),
            })?,
            Kind::Secret {
                id,
                required,
                variable,
                file,
            } => {
                let Some((_, value)) = self.request.secrets.iter().find(|(name, _)| name == id)
                else {
                    ensure!(!required, "secret {id} is required, pass it with --secret");
                    return Ok(());
                };
                if let Some(variable) = variable {
                    let text = std::str::from_utf8(value)
                        .ok()
                        .filter(|text| !text.contains('\0'))
                        .with_context(|| format!("secret {id} is not text"))?;
                    held.variables.push((variable.clone(), text.to_owned()));
                }
                if !file {
                    return Ok(());
                }
                // Only in memory, and only while this step runs.
                let _root = place.memory("mode=700")?;
                let path = self.mount_point().join("secret");
                File::options()
                    .write(true)
                    .create_new(true)
                    .open(&path)?
                    .write_all(value)?;
                own(&path, mount, mount.mode.unwrap_or(0o400))?;
                File::open(&path)?
            }
            Kind::Ssh { id, required } => {
                let Some((_, agent)) = self.request.ssh.iter().find(|(name, _)| name == id) else {
                    ensure!(!required, "SSH agent {id} is required, pass it with --ssh");
                    return Ok(());
                };
                let root = place.memory("mode=700")?;
                // A socket's path has at most 107 bytes.
                let listener =
                    UnixListener::bind(Path::new(&beneath::proc_path(&root)).join("agent"))?;
                own(
                    &self.mount_point().join("agent"),
                    mount,
                    mount.mode.unwrap_or(0o600),
                )?;
                held._agents.push(ssh::lend(listener, agent)?);
                if !held
                    .variables
                    .iter()
                    .any(|(name, _)| name == "SSH_AUTH_SOCK")
                {
                    let target = mount.target.clone();
                    held.variables.push(("SSH_AUTH_SOCK".into(), target));
                }
                beneath::open(&root, "agent", libc::O_PATH)??
            }
        };
        held.mounts
            .push(Prepared::new(&source, &mount.target, mount.read_only)?);
        Ok(())
    }

    fn bind(&mut self, mount: &Mount, files: &Files, place: &Place, held: &mut Held) -> Result<()> {
        let source = match files {
            Files::None => bail!("a bind mount needs a source"),
            Files::Layers(chain) => {
                let root = place.layers(self.base, chain)?;
                beneath::open(&root, &mount.source, libc::O_PATH)?
                    .with_context(|| format!("opening {}", mount.source))?
            }
            // The step may read the context in place if nothing in it has to
            // stay hidden. Its files are checked again after the command.
            Files::Context(items) if items[0].complete => {
                beneath::open(&self.local()?, &items[0].entries[0].source, libc::O_PATH)??
            }
            Files::Context(items) => {
                let layer = self.filtered(mount, items)?;
                let root = File::open(layer.path(self.base))?;
                beneath::open(&root, "data", libc::O_PATH)??
            }
        };
        let source = if mount.read_only {
            source
        } else if source.metadata()?.is_dir() {
            let scratch = Directory::create(&self.base.join("snapshots"))?;
            let source = place.writable(&source, &scratch)?;
            held._scratch.push(scratch);
            source
        } else {
            let mut from = File::open(beneath::proc_path(&source))?;
            let _root = place.memory("mode=700")?;
            let path = self.mount_point().join("file");
            let mut copy = File::create_new(&path)?;
            std::io::copy(&mut from, &mut copy)?;
            copy.set_permissions(from.metadata()?.permissions())?;
            File::open(&path)?
        };
        held.mounts
            .push(Prepared::new(&source, &mount.target, mount.read_only)?);
        Ok(())
    }

    /// The context as this process has it mounted. Only such files can be
    /// mounted again, and the context was opened before the mounts were made
    /// private.
    fn local(&self) -> Result<File> {
        let root = File::open(self.request.context)?;
        let (now, before) = (root.metadata()?, self.context.root.metadata()?);
        ensure!(
            (now.dev(), now.ino()) == (before.dev(), before.ino()),
            "the build context was replaced during the build"
        );
        Ok(root)
    }

    /// A copy of context files without those that .dockerignore excludes. It
    /// is kept like any other layer.
    fn filtered(&mut self, mount: &Mount, items: &[Item]) -> Result<Layer> {
        let key = Key::new("filtered").part(tree::digest(items)).finish();
        if !self.request.no_cache {
            if let Some(hit) = self.cache.get(&key) {
                return Ok(hit.layer);
            }
        }
        let snapshot = Snapshot::create(self.base, &[])?;
        // Nothing has the upper directory mounted, so write into it directly.
        let root = File::open(snapshot.upper())?;
        write(&self.context, &mount.source, &root, "/data")?;
        drop(root);
        let hit = Hit {
            layer: snapshot.commit()?,
            created: super::now(),
        };
        self.changed.set(true);
        self.cache.put(&key, &hit)?;
        Ok(hit.layer)
    }
}

/// Copy one source of a tree below `root`, with its owners and modes.
fn write(tree: &Tree, source: &str, root: &File, target: &str) -> Result<()> {
    let sources = vec![source.to_owned()];
    let items = tree.select(&sources, &Filter::default(), &mut Hashes::none())?;
    let copy = Copy {
        sources,
        target: target.into(),
        ..Copy::default()
    };
    let part = Part {
        tree,
        items,
        unpack: false,
    };
    Writer::new(root, None, None)?.copy(&copy, &[part])
}

/// Mount points that the launch had to create are not part of the result.
fn remove_stubs(upper: &File, root: &Path) -> Result<()> {
    let lowers = layers::lowers(root)?;
    let existed = |name: &str| {
        lowers
            .iter()
            .any(|lower| fs::symlink_metadata(lower.join(name)).is_ok())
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
        if !existed(name) {
            beneath::remove_empty(upper, Path::new(name))?;
        }
    }
    Ok(())
}
