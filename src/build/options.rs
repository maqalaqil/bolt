//! The command line of `bolt build`. Docker's spelling works where the option
//! exists here. Anything else is an error, not a silent difference.
use super::{
    contexts::{self, Named},
    expand,
    hosts::{self, Host},
    mount,
    output::Output,
    plan::{self, Unsupported},
    remote::{Files, Source},
    transfer::Place,
};
use crate::image::{self, store::Platform};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStringExt, fs::FileTypeExt},
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: bolt build {-t TAG [-t TAG] | -o DIR|-|type=tar,dest=FILE} [-f FILE|-] [--build-arg NAME[=VALUE]] [--target STAGE] [--platform linux/ARCH] [--label NAME=VALUE] [--secret id=ID[,src=FILE|,env=NAME]] [--ssh default|ID[=SOCKET]] [--network default|none] [--cache-from type=local,src=DIR] [--cache-to type=local,dest=DIR[,mode=max]] [--pull] [--no-cache | --no-cache-filter STAGE[,STAGE...]] [-q] [--iidfile FILE] [--builder auto|native|buildkit] DIRECTORY|ADDRESS|-";

pub struct Options {
    pub tags: Vec<String>,
    /// Store the files there instead of an image.
    pub output: Option<Output>,
    /// Empty until a remote one is received.
    pub context: PathBuf,
    pub remote: Option<(Source, Files)>,
    /// None reads it from standard input, unless the remote context has it.
    pub dockerfile: Option<PathBuf>,
    pub args: expand::Env,
    pub target: Option<String>,
    pub platform: Platform,
    pub labels: Vec<(String, String)>,
    pub secrets: Vec<(String, Vec<u8>)>,
    pub ssh: Vec<(String, PathBuf)>,
    pub hosts: Vec<Host>,
    pub contexts: Vec<(String, Named)>,
    /// Contexts that are still to be received, by their place in `contexts`.
    pub wanted: Vec<(usize, Source)>,
    pub cache_from: Vec<Place>,
    pub cache_to: Option<Place>,
    /// Options for BuildKit, spelled as buildctl wants them.
    pub passed: Vec<String>,
    /// Something that only BuildKit can do.
    pub unsupported: Option<String>,
    pub offline: bool,
    pub pull: bool,
    pub no_cache: bool,
    pub no_cache_filter: super::StageFilter,
    pub quiet: bool,
    pub id_file: Option<PathBuf>,
    /// None if the command did not choose, then the saved choice counts.
    pub builder: Option<Builder>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Builder {
    /// Bolt's own engine, or BuildKit for what it cannot build yet.
    Auto,
    Native,
    BuildKit,
}

impl Builder {
    pub fn named(name: &str) -> Result<Self> {
        Ok(match name {
            "auto" => Self::Auto,
            "native" => Self::Native,
            "buildkit" => Self::BuildKit,
            name => bail!("expected the builder auto, native or buildkit, not {name:?}"),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Native => "native",
            Self::BuildKit => "buildkit",
        }
    }
}

// Match the Docker CLI's Go boolean flags. A bare flag must leave the
// following positional argument (the build context) untouched.
pub(crate) fn switch(flag: &str, inline: Option<&str>) -> Result<bool> {
    match inline {
        None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => Ok(true),
        Some("0" | "f" | "F" | "false" | "FALSE" | "False") => Ok(false),
        _ => bail!("expected true or false for {flag}"),
    }
}

/// The ID and value of `--secret`. Errors name the source, never the value.
fn secret(text: &str) -> Result<(String, Vec<u8>)> {
    const LIMIT: u64 = 500 << 10;
    let (mut id, mut file, mut variable, mut kind) = (None, None, None, None);
    for (name, value) in mount::options(text) {
        let slot = match name.as_str() {
            "id" => &mut id,
            "src" | "source" => &mut file,
            "env" => &mut variable,
            "type" => &mut kind,
            _ => bail!("unexpected option {name:?} in --secret"),
        };
        *slot = Some(value.with_context(|| format!("{name} needs a value in --secret"))?);
    }
    let name = id
        .or(variable)
        .or_else(|| Path::new(file?).file_name()?.to_str())
        .filter(|id| !id.is_empty())
        .context("--secret needs an id")?;
    // Docker looks for a variable with this name before a file.
    let source = match kind {
        Some("env") => Err(variable.or(file).unwrap_or(name)),
        Some("file") => Ok(file.unwrap_or(name)),
        Some(kind) => bail!("invalid secret type {kind:?}, expected file or env"),
        None => match (file, variable) {
            (Some(file), None) => Ok(file),
            (None, Some(variable)) => Err(variable),
            (Some(_), Some(_)) => bail!("choose src or env for secret {name}"),
            (None, None) if std::env::var_os(name).is_some() => Err(name),
            (None, None) => Ok(name),
        },
    };
    let bytes = match source {
        Ok(path) => {
            let file = File::open(path).with_context(|| format!("opening secret file {path:?}"))?;
            ensure!(
                file.metadata()?.is_file(),
                "secret file {path:?} is not a regular file"
            );
            let mut bytes = Vec::new();
            file.take(LIMIT + 1).read_to_end(&mut bytes)?;
            bytes
        }
        Err(variable) => std::env::var_os(variable)
            .with_context(|| format!("variable {variable} for secret {name} is not set"))?
            .into_vec(),
    };
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "secret {name} is larger than 500 KiB"
    );
    Ok((name.to_owned(), bytes))
}

/// The ID and agent socket of `--ssh`.
pub fn agent(text: &str) -> Result<(String, PathBuf)> {
    let (id, path) = match text.split_once('=') {
        Some((id, path)) => (id, PathBuf::from(path)),
        None => (
            text,
            std::env::var_os("SSH_AUTH_SOCK")
                .context("--ssh needs a running SSH agent, but SSH_AUTH_SOCK is not set")?
                .into(),
        ),
    };
    ensure!(!id.is_empty(), "--ssh needs an id");
    let kind = fs::metadata(&path)
        .with_context(|| format!("opening the SSH agent {path:?}"))?
        .file_type();
    ensure!(
        kind.is_socket(),
        "{path:?} is not an agent's socket, add the key to an agent with ssh-add"
    );
    Ok((id.to_owned(), fs::canonicalize(path)?))
}

/// `--cache-from` and `--cache-to`. None means that only BuildKit has this kind.
fn cache(flag: &str, text: &str) -> Result<Option<Place>> {
    let (mut kind, mut path, mut all) = (None, None, false);
    let place = if flag == "--cache-to" { "dest" } else { "src" };
    for (name, value) in mount::options(text) {
        match (name.as_str(), value) {
            ("type", Some(value)) => kind = Some(value),
            ("mode", Some("max")) => all = true,
            ("mode", Some("min")) => all = false,
            (name, Some(value)) if name == place => path = Some(value),
            _ => {}
        }
    }
    // Docker reads a bare name as an image.
    if kind != Some("local") {
        return Ok(None);
    }
    let path = path.with_context(|| format!("{flag} type=local needs {place}=DIRECTORY"))?;
    Ok(Some(Place {
        path: std::path::absolute(path)?,
        all,
    }))
}

impl Options {
    pub fn parse(args: Vec<OsString>) -> Result<Self> {
        let mut tags: Vec<String> = Vec::new();
        let mut file = None;
        let mut context = None;
        let mut given = Self {
            tags: Vec::new(),
            output: None,
            context: PathBuf::new(),
            remote: None,
            dockerfile: None,
            args: expand::Env::default(),
            target: None,
            platform: Platform::native(),
            labels: Vec::new(),
            secrets: Vec::new(),
            ssh: Vec::new(),
            hosts: Vec::new(),
            contexts: Vec::new(),
            wanted: Vec::new(),
            cache_from: Vec::new(),
            cache_to: None,
            passed: Vec::new(),
            unsupported: None,
            offline: false,
            pull: false,
            no_cache: false,
            no_cache_filter: super::StageFilter::default(),
            quiet: false,
            id_file: None,
            builder: None,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let raw = arg.to_str().context("expected UTF-8 build arguments")?;
            // "-" alone is a value. Every other dash starts an option.
            if raw == "-" || !raw.starts_with('-') {
                ensure!(!raw.is_empty() && context.replace(raw).is_none(), "{USAGE}");
                continue;
            }
            let (flag, inline) = raw
                .split_once('=')
                .map_or((raw, None), |(f, v)| (f, Some(v)));
            if given.switch(flag, inline)? {
                continue;
            }
            let value = match inline {
                Some(value) => value,
                None if !takes_value(flag) => bail!("unsupported build option {flag}"),
                None => args
                    .next()
                    .context(USAGE)?
                    .to_str()
                    .context("expected UTF-8 build arguments")?,
            };
            ensure!(!value.is_empty(), "empty value for {flag}");
            match flag {
                "-t" | "--tag" => {
                    image::name::validate_new(value)?;
                    if !tags.iter().any(|tag| tag == value) {
                        tags.push(value.to_owned());
                    }
                }
                "-f" | "--file" => {
                    ensure!(file.replace(value).is_none(), "specify one Dockerfile");
                }
                _ => given.option(flag, value)?,
            }
        }
        given.no_cache_filter.check(given.no_cache)?;
        match given.output {
            None => ensure!(!tags.is_empty(), "{USAGE}"),
            Some(_) => ensure!(
                given.id_file.is_none(),
                "--output stores files and no image, so there is no ID for --iidfile"
            ),
        }
        given.tags = tags;
        let context = context.context(USAGE)?;
        if let Some(source) = Source::parse(context) {
            let files = match file {
                Some("-") => {
                    ensure!(
                        source != Source::Input,
                        "standard input cannot be both the context and the Dockerfile"
                    );
                    Files::Any
                }
                file => Files::Dockerfile(file.map(str::to_owned)),
            };
            given.remote = Some((source, files));
            return Ok(given);
        }
        given.context = fs::canonicalize(context).context("locating build context")?;
        ensure!(
            given.context.is_dir(),
            "build context must be a local directory"
        );
        if file != Some("-") {
            let path = file.map_or_else(|| given.context.join("Dockerfile"), PathBuf::from);
            ensure!(
                path.symlink_metadata()
                    .with_context(|| format!("locating {}", path.display()))?
                    .is_file(),
                "expected a regular Dockerfile"
            );
            given.dockerfile = Some(path);
        }
        Ok(given)
    }

    /// Options that stand alone. False means that this is not one of them.
    fn switch(&mut self, flag: &str, inline: Option<&str>) -> Result<bool> {
        match flag {
            "--pull" => self.pull = switch(flag, inline)?,
            "--no-cache" => self.no_cache = switch(flag, inline)?,
            "-q" | "--quiet" => self.quiet = switch(flag, inline)?,
            // Docker has these too. Here nothing else happens anyway.
            "--load" | "--rm" | "--force-rm" => drop(switch(flag, inline)?),
            "--push" => bail!("build the image first, then push it"),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn option(&mut self, flag: &str, value: &str) -> Result<()> {
        match flag {
            "--no-cache-filter" => self
                .no_cache_filter
                .add(value)
                .context("--no-cache-filter")?,
            "--build-arg" => {
                let (name, value) = match value.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    // Without a value it comes from the environment, if set.
                    None => (value, std::env::var(value).ok()),
                };
                ensure!(expand::is_name(name), "invalid build argument name");
                if let Some(value) = value {
                    self.args.set(name, &value);
                }
            }
            "--label" => {
                let (name, value) = value.split_once('=').unwrap_or((value, ""));
                ensure!(!name.is_empty(), "a label needs a name");
                self.labels.retain(|(known, _)| known != name);
                self.labels.push((name.to_owned(), value.to_owned()));
            }
            "--secret" => {
                let (id, bytes) = secret(value)?;
                ensure!(
                    self.secrets.iter().all(|(known, _)| *known != id),
                    "duplicate secret {id}"
                );
                self.secrets.push((id, bytes));
                self.passed.extend(["--secret".into(), value.into()]);
            }
            "--ssh" => {
                let (id, socket) = agent(value)?;
                ensure!(
                    self.ssh.iter().all(|(known, _)| *known != id),
                    "duplicate SSH agent {id}"
                );
                self.ssh.push((id, socket));
                self.passed.extend(["--ssh".into(), value.into()]);
            }
            "--build-context" => {
                let (name, source) = value.split_once('=').context("expected NAME=SOURCE")?;
                let mut source = source.to_owned();
                let remote = Source::parse(&source)
                    .filter(|it| *it != Source::Input && !name.is_empty() && !name.contains("::"));
                if let Some(remote) = remote {
                    self.wanted.push((self.contexts.len(), remote));
                    let later = Named::Directory(PathBuf::new());
                    self.contexts.push((name.to_owned(), later));
                    self.passed
                        .extend(["--opt".into(), format!("context:{name}={source}")]);
                    return Ok(());
                }
                match contexts::parse(value) {
                    Ok((name, named)) => {
                        if matches!(named, Named::Directory(_)) {
                            let local = format!("context-{}={source}", self.contexts.len());
                            source = format!("local:context-{}", self.contexts.len());
                            self.passed.extend(["--local".into(), local]);
                        }
                        self.contexts.push((name, named));
                    }
                    Err(error) if error.is::<Unsupported>() => {
                        self.unsupported.get_or_insert(error.to_string());
                    }
                    Err(error) => return Err(error),
                }
                self.passed
                    .extend(["--opt".into(), format!("context:{name}={source}")]);
            }
            "--add-host" => self.hosts.push(hosts::parse(value)?),
            "--cache-from" | "--cache-to" => {
                let place = cache(flag, value)?;
                let local = place.is_some();
                match place {
                    Some(place) if flag == "--cache-from" => self.cache_from.push(place),
                    Some(place) => ensure!(
                        self.cache_to.replace(place).is_none(),
                        "specify one place for --cache-to"
                    ),
                    None => {
                        self.unsupported
                            .get_or_insert_with(|| format!("{flag} {value}"));
                    }
                }
                let name = match flag {
                    "--cache-from" => "--import-cache",
                    _ => "--export-cache",
                };
                let spelled = match local || value.contains("type=") {
                    true => value.to_owned(),
                    false => format!("type=registry,ref={value}"),
                };
                self.passed.extend([name.into(), spelled]);
            }
            "--builder" => {
                self.builder = Some(Builder::named(value)?);
            }
            "--target" => {
                ensure!(
                    self.target.replace(value.to_owned()).is_none(),
                    "specify one target stage"
                );
            }
            "--platform" => {
                self.platform = plan::platform(value).map_err(|error| {
                    match error.downcast::<Unsupported>() {
                        Ok(reason) => anyhow::anyhow!("{reason} is not supported"),
                        Err(error) => error,
                    }
                })?;
            }
            "--network" => {
                self.offline = match value {
                    "default" | "bridge" => false,
                    "none" => true,
                    _ => bail!("expected --network default or none, not {value:?}"),
                }
            }
            "-o" | "--output" => {
                ensure!(self.output.is_none(), "specify one --output");
                self.output = Output::parse(value)?;
            }
            "--iidfile" => self.id_file = Some(value.into()),
            "--progress" => ensure!(
                matches!(value, "auto" | "plain" | "tty" | "quiet"),
                "unknown --progress {value:?}"
            ),
            _ => bail!("unsupported build option {flag}"),
        }
        Ok(())
    }
}

/// An unknown option must not swallow the build context.
fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-t" | "--tag"
            | "-f"
            | "--file"
            | "--build-arg"
            | "--label"
            | "--secret"
            | "--ssh"
            | "--add-host"
            | "--build-context"
            | "--cache-from"
            | "--cache-to"
            | "--no-cache-filter"
            | "--builder"
            | "--target"
            | "--platform"
            | "--network"
            | "--iidfile"
            | "-o"
            | "--output"
            | "--progress"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(extra: &[&str]) -> Result<Options> {
        let mut args = vec!["-f", "-", "-t", "a:1"];
        args.extend(extra);
        args.push("/");
        Options::parse(args.into_iter().map(OsString::from).collect())
    }

    #[test]
    fn docker_options_are_understood() {
        let options = parse(&[
            "-t=b",
            "--tag",
            "a:1",
            "--label",
            "x=1=2",
            "--label=x=3",
            "--label",
            "y",
            "--network=none",
            "-q",
            "--rm",
            "--pull=false",
            "--platform",
            "linux/arm64/v8",
            "--cache-from=type=local,src=/c",
            "--cache-to",
            "type=local,dest=/d,mode=max",
            "--build-arg",
            "BOLT_TEST_NOT_SET",
            "--build-arg",
            "A=b=c",
            "--add-host=db:10.0.0.1",
            "--add-host",
            "six=::1",
        ])
        .unwrap();
        assert_eq!(options.tags, ["a:1", "b"]);
        assert_eq!(
            options.labels,
            [("x".into(), "3".into()), ("y".into(), "".into())]
        );
        assert_eq!(options.hosts.len(), 2);
        assert!(options.offline && options.quiet && !options.pull);
        assert_eq!(options.platform.to_string(), "linux/arm64");
        assert_eq!(options.args.0, [("A".into(), "b=c".into())]);
        assert!(options.dockerfile.is_none() && options.unsupported.is_none());
        assert_eq!(options.cache_from[0].path, Path::new("/c"));
        let to = options.cache_to.unwrap();
        assert!(to.all && to.path == Path::new("/d"));
        assert_eq!(options.output, None);
        let options = parse(&["-o=out"]).unwrap();
        assert_eq!(options.output, Some(Output::Directory("out".into())));
    }

    #[test]
    fn stage_cache_filters_combine_and_respect_the_last_whole_build_switch() {
        let options = parse(&[
            "--no-cache-filter=Test,package",
            "--no-cache",
            "--no-cache-filter",
            "verify,test",
            "--no-cache=false",
        ])
        .unwrap();
        assert_eq!(
            options.no_cache_filter.names().as_deref(),
            Some("package,test,verify")
        );
        assert!(!options.no_cache);
        for flags in [
            &["--no-cache-filter="][..],
            &["--no-cache-filter=deps,,package"],
            &["--no-cache-filter", "--pull"],
            &["--no-cache-filter=deps", "--no-cache"],
            &["--no-cache", "--no-cache-filter=deps"],
        ] {
            assert!(parse(flags).is_err(), "{flags:?}");
        }
    }

    #[test]
    fn mistakes_and_foreign_caches_are_named() {
        for bad in [
            &["--nope"][..],
            &["--squash", "/x"],
            &["--network=host"],
            &["--platform=linux/amd64,linux/arm64"],
            &["--platform=windows/amd64"],
            &["--cache-to=type=local"],
            &["--push"],
            &["-o", "type=oci,dest=x"],
            &["-o", "a", "-o", "b"],
            &["-o", "a", "--iidfile", "x"],
            &["--add-host", "db"],
            &["--build-context", "docs=/does/not/exist"],
            &["-t", "not a name"],
            &["--build-arg", "1x=2"],
            &["-"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let options = parse(&["--build-context=a=/", "--build-context=b=https://x"]).unwrap();
        assert!(options.unsupported.is_none() && options.contexts.len() == 2);
        assert_eq!(options.wanted, [(1, Source::File("https://x".into()))]);
        assert_eq!(
            options.passed,
            [
                "--local",
                "context-0=/",
                "--opt",
                "context:a=local:context-0",
                "--opt",
                "context:b=https://x"
            ]
        );
        for (text, passed) in [
            ("user/app:cache", "type=registry,ref=user/app:cache"),
            ("type=gha", "type=gha"),
        ] {
            let options = parse(&["--cache-from", text]).unwrap();
            assert!(options.unsupported.is_some());
            assert_eq!(options.passed, ["--import-cache", passed]);
        }
    }
}
