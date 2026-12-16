//! Build a single native image with an existing BuildKit daemon. Only a
//! completed, validated Docker archive can replace the selected local tag.
mod beneath;
mod cache;
mod dockerfile;
mod engine;
mod expand;
mod hashes;
mod ignore;
mod plan;
mod state;
mod tree;
mod worker;
mod write;
use crate::{image, registry};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::fs::DirBuilderExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const USAGE: &str = "usage: bolt build -t TAG [-f FILE] [--build-arg NAME=VALUE] [--target STAGE] [--pull] [--no-cache] [--builder auto|native|buildkit] CONTEXT";
const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "platform=linux/arm64"
} else {
    "platform=linux/amd64"
};

struct Build {
    tag: String,
    context: PathBuf,
    dockerfile: PathBuf,
    args: expand::Env,
    target: Option<String>,
    pull: bool,
    no_cache: bool,
    builder: Builder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Builder {
    /// Bolt's own engine, or BuildKit for what it cannot build yet.
    Auto,
    Native,
    BuildKit,
}

// Match the Docker CLI's Go boolean flags. A bare flag must leave the
// following positional argument (the build context) untouched.
fn switch(flag: &str, inline: Option<&str>) -> Result<bool> {
    match inline {
        None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => Ok(true),
        Some("0" | "f" | "F" | "false" | "FALSE" | "False") => Ok(false),
        _ => bail!("expected true or false for {flag}"),
    }
}

impl Build {
    fn parse(args: Vec<OsString>) -> Result<Self> {
        let mut tag = None;
        let mut file = None;
        let mut target = None;
        let mut context = None;
        let mut pull = false;
        let mut no_cache = false;
        let mut builder = Builder::Auto;
        let mut env = expand::Env::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let raw = arg.to_str().context("expected UTF-8 build arguments")?;
            let (flag, inline) = raw
                .split_once('=')
                .map_or((raw, None), |(f, v)| (f, Some(v)));
            let mut value = || -> Result<&str> {
                let v = match inline {
                    Some(v) => v,
                    None => args
                        .next()
                        .context(USAGE)?
                        .to_str()
                        .context("expected UTF-8 build arguments")?,
                };
                ensure!(!v.is_empty(), "empty value for {flag}");
                Ok(v)
            };
            match flag {
                "-t" | "--tag" => {
                    let name = value()?;
                    image::validate_tag(name)?;
                    ensure!(
                        tag.replace(name.to_owned()).is_none(),
                        "specify one local tag"
                    );
                }
                "-f" | "--file" => {
                    ensure!(
                        file.replace(PathBuf::from(value()?)).is_none(),
                        "specify one Dockerfile"
                    );
                }
                "--build-arg" => {
                    let pair = value()?;
                    let (key, value) = pair
                        .split_once('=')
                        .context("expected --build-arg NAME=VALUE")?;
                    ensure!(expand::is_name(key), "invalid build argument name");
                    env.set(key, value);
                }
                "--builder" => {
                    builder = match value()? {
                        "auto" => Builder::Auto,
                        "native" => Builder::Native,
                        "buildkit" => Builder::BuildKit,
                        name => bail!("expected --builder auto, native or buildkit, not {name:?}"),
                    }
                }
                "--target" => {
                    ensure!(
                        target.replace(value()?.to_owned()).is_none(),
                        "specify one target stage"
                    );
                }
                "--pull" => pull = switch(flag, inline)?,
                "--no-cache" => no_cache = switch(flag, inline)?,
                _ if raw.starts_with('-') => bail!("unsupported build option {flag}"),
                _ => ensure!(!raw.is_empty() && context.replace(raw).is_none(), "{USAGE}"),
            }
        }
        let tag = tag.context(USAGE)?;
        let context =
            fs::canonicalize(context.context(USAGE)?).context("locating build context")?;
        ensure!(context.is_dir(), "build context must be a local directory");
        let dockerfile = file.unwrap_or_else(|| context.join("Dockerfile"));
        ensure!(
            dockerfile
                .symlink_metadata()
                .with_context(|| format!("locating {}", dockerfile.display()))?
                .is_file(),
            "expected a regular Dockerfile"
        );
        Ok(Self {
            tag,
            context,
            dockerfile,
            args: env,
            target,
            pull,
            no_cache,
            builder,
        })
    }

    fn native(&self, store: &Path) -> Result<String> {
        // The engine changes this process for good. BuildKit may still need it.
        let worker = worker::Worker::start(0, || {
            let id = self.run_engine(store)?;
            engine::sync_later(store);
            Ok(id)
        })?;
        Ok(worker::wait_any(&mut vec![worker])?.1)
    }

    fn run_engine(&self, store: &Path) -> Result<String> {
        // Commands must not read the terminal or mix into Bolt's own output.
        let _streams = Streams::redirect()?;
        engine::build(
            store,
            &engine::Request {
                context: &self.context,
                dockerfile: &self.dockerfile,
                args: self.args.clone(),
                target: self.target.as_deref(),
                no_cache: self.no_cache,
                pull: self.pull,
                tags: vec![&self.tag],
            },
        )
    }

    fn export(&self, scratch: &Path, archive: &Path) -> Result<()> {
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

        let context = self
            .context
            .to_str()
            .context("expected UTF-8 context path")?;
        let files = files.to_str().context("expected UTF-8 store path")?;
        let mut build = Command::new("buildctl");
        build
            .args(["build", "--frontend", "dockerfile.v0", "--local"])
            .arg(format!("context={context}"))
            .arg("--local")
            .arg(format!("dockerfile={files}"))
            .args(["--opt", PLATFORM]);
        for (name, value) in &self.args.0 {
            build.arg("--opt").arg(format!("build-arg:{name}={value}"));
        }
        if let Some(stage) = &self.target {
            build.arg("--opt").arg(format!("target={stage}"));
        }
        if self.pull {
            build.args(["--opt", "image-resolve-mode=pull"]);
        }
        if self.no_cache {
            build.arg("--no-cache");
        }
        // A constant exporter keeps local tags and paths out of BuildKit's CSV
        // options. Build progress is inherited on stderr. Only stdout is tar.
        let status = build
            .args(["--output", "type=docker,name=bolt-build:local"])
            .stdin(Stdio::null())
            .stdout(File::create_new(archive)?)
            .status()
            .context("running buildctl (install BuildKit and configure BUILDKIT_HOST)")?;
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

/// Find a base image locally, or pull it under a name of its own.
fn base_image(base: &Path, name: &str, pull: bool) -> Result<image::Resolved> {
    if !pull && image::validate_tag(name).is_ok() {
        if let Ok(found) = registry::resolve(base, name) {
            return Ok(found);
        }
    }
    let tag = format!(
        "build-base-{}",
        &cache::Key::new("base").part(name).finish()[..32]
    );
    if pull || image::resolve(base, &tag).is_err() {
        registry::execute(base, vec![name.into(), tag.clone().into()])?;
    }
    image::resolve(base, &tag)
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let build = Build::parse(args)?;
    DirBuilder::new().recursive(true).mode(0o700).create(base)?;
    let store = fs::canonicalize(base)?;
    ensure!(
        !store.starts_with(&build.context) && !build.context.starts_with(&store),
        "keep the build context and BOLT_HOME in separate directories"
    );
    if build.builder != Builder::BuildKit {
        match build.native(&store) {
            Ok(id) => {
                println!("{} sha256:{id}", build.tag);
                return Ok(0);
            }
            Err(error) if build.builder == Builder::Auto && error.is::<plan::Unsupported>() => {
                eprintln!("bolt: building with BuildKit, because the native builder does not support this yet: {error}");
            }
            Err(error) => return Err(error),
        }
    }
    let scratch = registry::Temp::new(&store)?;
    let archive = scratch.0.join("image.tar");
    let source = format!(
        "docker-archive:{}",
        archive.to_str().context("expected UTF-8 store path")?
    );
    build.export(&scratch.0, &archive)?;
    registry::execute(&store, vec![source.into(), build.tag.into()])
}
