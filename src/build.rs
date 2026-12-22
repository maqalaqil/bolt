//! Build a single native image with an existing BuildKit daemon. Only a
//! completed, validated Docker archive can replace the selected local tag.
pub(crate) mod beneath;
mod cache;
mod caches;
pub(crate) mod classic;
mod contexts;
mod dockerfile;
mod download;
mod engine;
mod expand;
mod git;
mod hashes;
mod hosts;
mod ignore;
mod mode;
mod mount;
mod options;
mod output;
mod plan;
mod prepared;
pub(crate) mod remote;
mod ssh;
mod stages;
mod state;
mod transfer;
mod tree;
mod worker;
mod write;
pub(crate) use contexts::{remote as context, Named};
pub(crate) use expand::is_name as valid_arg_name;
pub(crate) use hosts::{list as hosts, parse as host};
pub(crate) use options::switch;
pub(crate) use plan::platform;
pub(crate) const MAX_DOCKERFILE: u64 = dockerfile::MAX_FILE;
pub(crate) use prepared::Prepared;
pub(crate) use stages::StageFilter;
pub(crate) use worker::{wait_any, Worker};

use crate::{builder, image, registry};
use anyhow::{ensure, Context, Result};
use options::{Builder, Options};
use remote::{Files, Remote, Source};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{self, Read, Seek},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::fs::DirBuilderExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Build {
    options: Options,
    dockerfile: PathBuf,
    /// How many of the secrets come from options. The others follow.
    own: usize,
}

impl Build {
    fn native(&self, store: &Path, log: Option<&File>, output: Option<&File>) -> Result<String> {
        // The engine changes this process for good. BuildKit may still need it.
        let worker = worker::Worker::start(0, || {
            if let Some(log) = log {
                replace(log.as_fd(), 2)?;
            }
            let built = self.run_engine(store, output)?;
            if built.changed {
                engine::sync_later(store);
            }
            Ok(built.id)
        })?;
        Ok(worker::wait_any(&mut vec![worker])?.1)
    }

    fn run_engine(&self, store: &Path, output: Option<&File>) -> Result<engine::Built> {
        // Commands must not read the terminal or mix into Bolt's own output.
        let _streams = Streams::redirect()?;
        let options = &self.options;
        engine::build(
            store,
            &engine::Request {
                context: &options.context,
                contexts: &options.contexts,
                dockerfile: &self.dockerfile,
                args: options.args.clone(),
                target: options.target.as_deref(),
                platform: options.platform.clone(),
                skip_cache: &|stage| options.no_cache || options.no_cache_filter.matches(stage),
                pull: options.pull,
                offline: options.offline,
                tags: options.tags.iter().map(String::as_str).collect(),
                output,
                labels: &options.labels,
                secrets: &options.secrets,
                ssh: &options.ssh,
                hosts: &options.hosts,
                cache_from: &options.cache_from,
                cache_to: options.cache_to.as_ref(),
                obtain: &registry::obtain_for,
                lasting: options.remote.is_none(),
                private: false,
            },
        )
    }

    fn export(
        &self,
        store: &Path,
        scratch: &Path,
        kind: &str,
        archive: File,
        log: Option<&File>,
    ) -> Result<()> {
        // Expose only the selected Dockerfile and its optional ignore file,
        // even when -f points to a directory outside the build context.
        let files = scratch.join("frontend");
        fs::create_dir(&files)?;
        fs::copy(&self.dockerfile, files.join("Dockerfile"))?;
        let mut ignore = self.dockerfile.as_os_str().to_owned();
        ignore.push(".dockerignore");
        match fs::symlink_metadata(&ignore) {
            Ok(meta) => {
                ensure!(meta.is_file(), "expected a regular Dockerfile ignore file");
                fs::copy(ignore, files.join("Dockerfile.dockerignore"))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        let options = &self.options;
        let context = options.context.to_str();
        let context = context.context("expected UTF-8 context path")?;
        let files = files.to_str().context("expected UTF-8 store path")?;
        let lease = match builder::external() {
            true => None,
            false => Some(builder::Lease::new(store, options.offline)?),
        };
        let mut build = lease
            .as_ref()
            .map_or_else(|| Command::new("buildctl"), builder::Lease::client);
        build
            .args(["build", "--frontend", "dockerfile.v0", "--local"])
            .arg(format!("context={context}"))
            .arg("--local")
            .arg(format!("dockerfile={files}"))
            .arg("--opt")
            .arg(format!("platform={}", options.platform));
        for (name, value) in &options.args.0 {
            build.arg("--opt").arg(format!("build-arg:{name}={value}"));
        }
        for (name, value) in &options.labels {
            build.arg("--opt").arg(format!("label:{name}={value}"));
        }
        if options.offline {
            build.args(["--opt", "force-network-mode=none"]);
        }
        if !options.hosts.is_empty() {
            let hosts = options.hosts.iter();
            let hosts: Vec<_> = hosts.map(|(name, ip)| format!("{name}={ip}")).collect();
            build
                .arg("--opt")
                .arg(format!("add-hosts={}", hosts.join(",")));
        }
        build.args(&options.passed);
        // The scratch directory is private and goes away after the build.
        for (index, (id, value)) in options.secrets.iter().enumerate().skip(self.own) {
            let path = scratch.join(format!("secret-{index}"));
            fs::write(&path, value)?;
            let path = path.to_str().context("expected UTF-8 store path")?;
            build.arg("--secret").arg(format!("id={id},src={path}"));
        }
        if let Some(stage) = &options.target {
            build.arg("--opt").arg(format!("target={stage}"));
        }
        if options.pull {
            build.args(["--opt", "image-resolve-mode=pull"]);
        }
        if options.no_cache {
            build.arg("--no-cache");
        } else if let Some(stages) = options.no_cache_filter.names() {
            build.arg("--opt").arg(format!("no-cache={stages}"));
        }
        // A constant exporter keeps local tags and paths out of BuildKit's CSV
        // options. Build progress is inherited on stderr. Only stdout is tar.
        let status = build
            .args(["--output", kind])
            .stdin(Stdio::null())
            .stdout(archive)
            .stderr(match log {
                Some(log) => Stdio::from(log.try_clone()?),
                None => Stdio::inherit(),
            })
            .status()
            .context("running buildctl")?;
        ensure!(status.success(), "BuildKit build failed ({status})");
        Ok(())
    }
}

/// While this lives, stdin is empty and stdout goes to stderr.
struct Streams([OwnedFd; 2]);

impl Streams {
    fn redirect() -> Result<Self> {
        let keep = |fd: BorrowedFd| fd.try_clone_to_owned();
        let saved = [keep(io::stdin().as_fd())?, keep(io::stdout().as_fd())?];
        let null = File::open("/dev/null")?;
        replace(null.as_fd(), 0)?;
        replace(io::stderr().as_fd(), 1)?;
        Ok(Self(saved))
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        for (fd, saved) in self.0.iter().enumerate() {
            let _ = replace(saved.as_fd(), fd as i32);
        }
    }
}

fn replace(from: BorrowedFd, to: i32) -> io::Result<()> {
    // SAFETY: a live source and one of the three standard descriptors.
    if unsafe { libc::dup2(from.as_raw_fd(), to) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What other commands give to a build, but not as arguments.
#[derive(Default)]
pub(crate) struct Lent {
    /// Takes the place of standard input.
    pub dockerfile: Option<String>,
    /// Values by ID.
    pub secrets: Vec<(String, Vec<u8>)>,
}

/// The builder that `bolt build` uses without `--builder`. Kept in
/// BOLT_HOME, apart from BuildKit's directory, which may be deleted.
fn choice(store: &Path) -> PathBuf {
    store.join("build").join("builder")
}

fn chosen(store: &Path) -> Result<Builder> {
    match fs::read_to_string(choice(store)) {
        Ok(name) => Builder::named(name.trim()).context("in the saved builder choice"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Builder::Auto),
        Err(error) => Err(error).context("reading the saved builder choice"),
    }
}

/// The saved choice, by name.
pub(crate) fn chosen_name(base: &Path) -> Result<&'static str> {
    chosen(base).map(Builder::name)
}

/// Save the builder for later builds without `--builder`.
pub(crate) fn choose(base: &Path, name: &str) -> Result<&'static str> {
    let builder = Builder::named(name)?;
    let path = choice(base);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().context("no parent")?)?;
    // A new file, then a rename: a reader sees the old or the new choice.
    let staged = path.with_extension(std::process::id().to_string());
    fs::write(&staged, format!("{}\n", builder.name()))?;
    fs::rename(&staged, &path)?;
    Ok(builder.name())
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    execute_with(base, args, Lent::default())
}

pub(crate) fn execute_with(base: &Path, args: Vec<OsString>, lent: Lent) -> Result<i32> {
    let mut options = Options::parse(args)?;
    let own = options.secrets.len();
    options.secrets.extend(lent.secrets);
    DirBuilder::new().recursive(true).mode(0o700).create(base)?;
    let store = fs::canonicalize(base)?;
    let apart = |path: &Path| !store.starts_with(path) && !path.starts_with(&store);
    ensure!(
        options.remote.is_some() || apart(&options.context),
        "keep the build context and BOLT_HOME in separate directories"
    );
    for (name, context) in &options.contexts {
        if let Named::Directory(path) = context {
            ensure!(
                path.as_os_str().is_empty() || apart(path),
                "keep the build context {name} and BOLT_HOME in separate directories"
            );
        }
    }
    let _received = receive(&store, &mut options)?;
    let scratch = registry::Temp::new(&store)?;
    let dockerfile = match &options.dockerfile {
        Some(path) => path.clone(),
        None => {
            let path = scratch.0.join("stdin");
            match lent.dockerfile {
                Some(text) => fs::write(&path, text)?,
                None => {
                    let mut input = io::stdin().lock().take(dockerfile::MAX_FILE + 1);
                    io::copy(&mut input, &mut File::create_new(&path)?)?;
                }
            }
            path
        }
    };
    let build = Build {
        options,
        dockerfile,
        own,
    };
    // A quiet build shows its output only if it fails.
    let mut log = match build.options.quiet {
        true => Some(hidden_file(&scratch.0)?),
        false => None,
    };
    let run = |output: Option<&File>| build.run(&store, &scratch.0, log.as_ref(), output);
    let result = match &build.options.output {
        Some(output) => output
            .receive(|output| run(Some(output)).map(drop))
            .map(|()| String::new()),
        None => run(None),
    };
    if let (Err(_), Some(log)) = (&result, &mut log) {
        log.rewind()?;
        io::copy(log, &mut io::stderr())?;
    }
    let id = result?;
    let options = &build.options;
    if options.output.is_some() {
        if !options.tags.is_empty() {
            eprintln!("bolt: --output stores files and no image, so there is nothing to tag");
        }
        return Ok(0);
    }
    if let Some(path) = &options.id_file {
        fs::write(path, format!("sha256:{id}")).with_context(|| format!("writing {path:?}"))?;
    }
    if options.quiet {
        println!("sha256:{id}");
    } else {
        for tag in &options.tags {
            println!("{tag} sha256:{id}");
        }
    }
    Ok(0)
}

/// Fetch what is not here yet. The files go away with the returned values.
fn receive(store: &Path, options: &mut Options) -> Result<Vec<Remote>> {
    let keep = options.args.get("BUILDKIT_CONTEXT_KEEP_GIT_DIR");
    let keep = matches!(keep, Some("1" | "true"));
    // For the user's own addresses, Docker lends the agent without being asked.
    let mut sources = options.wanted.iter().map(|(_, source)| source);
    let main = options.remote.as_ref().map(|(source, _)| source);
    let own = match git::lent(&options.ssh) {
        None if sources.any(Source::over_ssh) || main.is_some_and(Source::over_ssh) => {
            Some(options::agent(git::AGENT)?.1)
        }
        agent => agent.map(Path::to_owned),
    };
    let agent = own.as_deref();
    let mut received = Vec::new();
    for (index, source) in &options.wanted {
        let (name, context) = &mut options.contexts[*index];
        let remote = Remote::receive(store, source, &Files::Any, keep, agent)
            .with_context(|| format!("build context {name}"))?;
        *context = Named::Directory(remote.context());
        received.push(remote);
    }
    if let Some((source, files)) = &options.remote {
        let remote = Remote::receive(store, source, files, keep, agent)?;
        options.context = remote.context();
        if *files != Files::Any {
            options.dockerfile = Some(remote.dockerfile());
        }
        received.push(remote);
    }
    Ok(received)
}

fn hidden_file(directory: &Path) -> Result<File> {
    let path = directory.join("log");
    let file = File::options()
        .read(true)
        .append(true)
        .create_new(true)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

impl Build {
    /// Returns the ID of the image, or nothing if the files go to `output`.
    fn run(
        &self,
        store: &Path,
        scratch: &Path,
        log: Option<&File>,
        output: Option<&File>,
    ) -> Result<String> {
        let options = &self.options;
        let builder = match options.builder {
            Some(builder) => builder,
            None => chosen(store)?,
        };
        let reason = match (&options.unsupported, builder) {
            (Some(reason), Builder::Auto) => reason.clone(),
            (Some(reason), Builder::Native) => {
                anyhow::bail!("the native builder does not support {reason}")
            }
            (_, Builder::BuildKit) => String::new(),
            (None, _) => match self.native(store, log, output) {
                Err(error) if builder == Builder::Auto && error.is::<plan::Unsupported>() => {
                    error.to_string()
                }
                result => return result,
            },
        };
        if !reason.is_empty() {
            eprintln!("bolt: building with BuildKit, because the native builder does not support this yet: {reason}");
        }
        ensure!(
            options.platform == image::store::Platform::native(),
            "only the native builder can build for {}",
            options.platform
        );
        if let Some(output) = output {
            self.export(store, scratch, "type=tar", output.try_clone()?, log)?;
            return Ok(String::new());
        }
        let archive = scratch.join("image.tar");
        let kind = "type=docker,name=bolt-build:local";
        self.export(store, scratch, kind, File::create_new(&archive)?, log)?;
        let mut id = String::new();
        for tag in &options.tags {
            id = registry::load_archive(store, &archive, tag)?;
        }
        image::stream::settle()?;
        Ok(id)
    }
}
