//! Build a single native image with an existing BuildKit daemon. Only a
//! completed, validated Docker archive can replace the selected local tag.
#[allow(dead_code)]
mod beneath;
#[allow(dead_code)]
mod dockerfile;
#[allow(dead_code)]
mod expand;
#[allow(dead_code)]
mod hashes;
#[allow(dead_code)]
mod ignore;
#[allow(dead_code)]
mod plan;
#[allow(dead_code)]
mod state;
#[allow(dead_code)]
mod tree;
#[allow(dead_code)]
mod write;
use crate::{image, registry};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const USAGE: &str = "usage: bolt build -t TAG [-f FILE] [--build-arg NAME=VALUE] [--target STAGE] [--pull] [--no-cache] CONTEXT";
const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "platform=linux/arm64"
} else {
    "platform=linux/amd64"
};

struct Build {
    tag: String,
    context: PathBuf,
    dockerfile: PathBuf,
    opts: Vec<String>,
    no_cache: bool,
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
        let mut opts = Vec::new();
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
                    let (key, _) = pair
                        .split_once('=')
                        .context("expected --build-arg NAME=VALUE")?;
                    ensure!(
                        key.as_bytes()
                            .first()
                            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                        "invalid build argument name"
                    );
                    opts.push(format!("build-arg:{pair}"));
                }
                "--target" => {
                    ensure!(
                        target.replace(value()?).is_none(),
                        "specify one target stage"
                    );
                }
                "--pull" => pull = switch(flag, inline)?,
                "--no-cache" => no_cache = switch(flag, inline)?,
                _ if raw.starts_with('-') => bail!("unsupported build option {flag}"),
                _ => ensure!(!raw.is_empty() && context.replace(raw).is_none(), "{USAGE}"),
            }
        }
        if let Some(stage) = target {
            opts.push(format!("target={stage}"));
        }
        if pull {
            opts.push("image-resolve-mode=pull".into());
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
            opts,
            no_cache,
        })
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
        for opt in &self.opts {
            build.arg("--opt").arg(opt);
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

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let build = Build::parse(args)?;
    DirBuilder::new().recursive(true).mode(0o700).create(base)?;
    let store = fs::canonicalize(base)?;
    ensure!(
        !store.starts_with(&build.context) && !build.context.starts_with(&store),
        "keep the build context and BOLT_HOME in separate directories"
    );
    let scratch = registry::Temp::new(&store)?;
    let archive = scratch.0.join("image.tar");
    let source = format!(
        "docker-archive:{}",
        archive.to_str().context("expected UTF-8 store path")?
    );
    build.export(&scratch.0, &archive)?;
    registry::execute(&store, vec![source.into(), build.tag.into()])
}
