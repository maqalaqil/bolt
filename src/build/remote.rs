//! Build contexts that are not a directory of this machine: an archive or a
//! single Dockerfile from standard input or an address, and Git repositories.
use super::{
    beneath,
    classic::{prepared, run, unpacked, Upload},
    dockerfile, engine, git, ignore,
    plan::Unsupported,
    state::{is_remote, is_repository},
    worker::Worker,
    write::{is_tar_start, Writer},
};
use crate::registry::{
    http::{Client, Url},
    settings::Settings,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, BufReader, Read},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const SINGLE: &str = "expected a tar archive, not a single file";
/// One block of a tar archive, which tells every format apart.
const START: u64 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Input,
    File(String),
    Repository(String),
}

impl Source {
    /// An address from a client. Directories here are none of its business.
    pub fn address(text: &str) -> Result<Self> {
        Self::parse(text)
            .filter(|source| *source != Self::Input)
            .with_context(|| format!("invalid address of a build context {text:?}"))
    }

    /// Whether the download needs the user's SSH agent.
    pub fn over_ssh(&self) -> bool {
        matches!(self, Self::Repository(address) if git::over_ssh(address))
    }

    /// None means a directory.
    pub fn parse(text: &str) -> Option<Self> {
        if text == "-" {
            Some(Self::Input)
        } else if is_repository(text) {
            Some(Self::Repository(text.to_owned()))
        } else if is_remote(text) {
            Some(Self::File(text.to_owned()))
        } else if text.starts_with("github.com/") && !Path::new(text).exists() {
            Some(Self::Repository(format!("https://{text}")))
        } else {
            None
        }
    }
}

/// What a context has to contain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Files {
    /// The Dockerfile comes from elsewhere.
    Any,
    /// The Dockerfile at this path, or at the usual one.
    Dockerfile(Option<String>),
    /// `choose` decides it later.
    Undecided,
}

impl Files {
    /// Docker clients always send a name, even if it is the usual one.
    pub fn named(name: &str) -> Self {
        Self::Dockerfile((name != "Dockerfile").then(|| name.to_owned()))
    }

    /// Put the Dockerfile next to the context. Links in an untrusted context
    /// must not decide what is read later.
    fn take(&self, upload: &Upload, root: &File) -> Result<()> {
        let Self::Dockerfile(name) = self else {
            return Ok(());
        };
        let name = name.as_deref().unwrap_or("Dockerfile");
        let text = engine::read_inside(root, name, dockerfile::MAX_FILE)?
            .with_context(|| format!("cannot locate the Dockerfile {name:?} in the context"))?;
        fs::write(upload.path.join("Dockerfile"), text)?;
        let own = format!("{name}.dockerignore");
        if let Some(text) = engine::read_inside(root, &own, ignore::MAX_FILE)? {
            fs::write(upload.path.join("Dockerfile.dockerignore"), text)?;
        }
        Ok(())
    }
}

/// A received context. It is removed with this value.
pub struct Remote(pub(super) Upload);

impl Remote {
    /// `keep_git` leaves the `.git` directory of a repository in place, and
    /// `agent` is for repositories over SSH.
    pub fn receive(
        base: &Path,
        source: &Source,
        files: &Files,
        keep_git: bool,
        agent: Option<&Path>,
    ) -> Result<Self> {
        let upload = Upload::create(base)?;
        receive(&upload, source, files, keep_git, agent)?;
        Ok(Self(upload))
    }

    /// The same in another process. Dropping the worker stops it.
    pub fn start(
        base: &Path,
        source: &Source,
        files: &Files,
        keep_git: bool,
        agent: Option<&Path>,
    ) -> Result<(Self, Worker)> {
        let upload = Upload::create(base)?;
        let worker = Worker::start(0, || receive(&upload, source, files, keep_git, agent))?;
        Ok((Self(upload), worker))
    }

    /// Use a file that has arrived already.
    pub fn stored(base: &Path, file: File, files: &Files) -> Result<Self> {
        let upload = Upload::create(base)?;
        stream(&upload, file, files).context("reading the build context")?;
        Ok(Self(upload))
    }

    /// Check a context that came without a decision about its Dockerfile.
    pub fn choose(&self, files: &Files) -> Result<()> {
        if self.dockerfile().try_exists()? {
            ensure!(*files == Files::Dockerfile(None), SINGLE);
            return Ok(());
        }
        self.inside(|root| files.take(&self.0, root))
    }

    /// A small text file of the context, if it has one at this path.
    pub fn file(&self, path: &str) -> Result<Option<String>> {
        self.inside(|root| engine::read_inside(root, path, dockerfile::MAX_FILE))
    }

    /// Archives can have files that only their owner may read.
    fn inside<T: Serialize + DeserializeOwned>(
        &self,
        work: impl FnOnce(&File) -> Result<T>,
    ) -> Result<T> {
        self.0.inside(|| work(&File::open(self.context())?))
    }

    pub fn text(&self) -> Result<String> {
        Ok(fs::read_to_string(self.dockerfile())?)
    }

    pub fn context(&self) -> PathBuf {
        self.0.context()
    }

    pub fn dockerfile(&self) -> PathBuf {
        self.0.path.join("Dockerfile")
    }
}

fn receive(
    upload: &Upload,
    source: &Source,
    files: &Files,
    keep_git: bool,
    agent: Option<&Path>,
) -> Result<()> {
    match source {
        Source::Input => stream(upload, io::stdin().lock(), files),
        Source::File(address) => {
            let url = Url::parse(address)?;
            let client = Client::new(Settings::load()?.only_verified());
            let reply = client.get(&url, &[])?;
            ensure!(
                reply.status == 200,
                "invalid response status {}",
                reply.status
            );
            stream(upload, reply, files)
        }
        Source::Repository(address) => {
            let address = git::Address::parse(&upload.base, address, agent).map_err(|error| {
                match error.is::<Unsupported>() {
                    // This is the user's own address, so there is an easy way out.
                    true => error.context("clone it first and build from its directory"),
                    false => error,
                }
            })?;
            repository(upload, &address, files, keep_git)
        }
    }
    .context("receiving the build context")
}

fn stream(upload: &Upload, mut reader: impl Read, files: &Files) -> Result<()> {
    let mut start = Vec::new();
    reader.by_ref().take(START).read_to_end(&mut start)?;
    let mut body = start.as_slice().chain(reader);
    let take = |root: &File| files.take(upload, root);
    match start.as_slice() {
        [0x1f, 0x8b, ..] => {
            let body = flate2::read::MultiGzDecoder::new(BufReader::new(body));
            unpacked(upload, body, true, take)
        }
        [b'B', b'Z', b'h', ..]
        | [0xfd, b'7', b'z', b'X', b'Z', 0, ..]
        | [0x28, 0xb5, 0x2f, 0xfd, ..] => prepared(upload, |root| {
            let path = upload.path.join("archive");
            let mut file = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            fs::remove_file(path)?;
            io::copy(&mut body, &mut file)?;
            io::Seek::rewind(&mut file)?;
            ensure!(
                Writer::archive(root, file)?,
                "expected a tar archive or a Dockerfile"
            );
            take(root)
        }),
        _ if is_tar_start(&start) => unpacked(upload, body, true, take),
        [] => bail!("the build context is empty"),
        _ => {
            ensure!(
                matches!(files, Files::Dockerfile(None) | Files::Undecided),
                SINGLE
            );
            let mut text = String::new();
            body.take(dockerfile::MAX_FILE + 1)
                .read_to_string(&mut text)
                .context("expected a tar archive or a Dockerfile")?;
            ensure!(
                text.len() as u64 <= dockerfile::MAX_FILE,
                "the Dockerfile is too large"
            );
            DirBuilder::new().mode(0o755).create(upload.context())?;
            Ok(fs::write(upload.path.join("Dockerfile"), text)?)
        }
    }
}

fn repository(upload: &Upload, address: &git::Address, files: &Files, keep: bool) -> Result<()> {
    run(|| {
        // SAFETY: umask has no failure mode. This is a separate process.
        unsafe { libc::umask(0o022) };
        let tree = upload.path.join("tree");
        address.fetch(&address.resolve()?, &tree, keep)?;
        let wanted = address.directory.trim_start_matches('/');
        // A link in the repository must not lead to a directory of the host.
        let root = File::open(&tree)?;
        let found = beneath::open(&root, wanted, libc::O_PATH | libc::O_DIRECTORY)?
            .with_context(|| format!("opening the directory {wanted:?} of the repository"))?;
        let found = beneath::location(&root, &found)?.context("invalid directory")?;
        fs::rename(tree.join(found), upload.context())?;
        files.take(upload, &File::open(upload.context())?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_told_from_directories() {
        let file = |text: &str| Some(Source::File(text.into()));
        let repository = |text: &str| Some(Source::Repository(text.into()));
        for (text, expected) in [
            ("-", Some(Source::Input)),
            (".", None),
            ("/srv/app.git", None),
            ("https://h/c.tar.gz", file("https://h/c.tar.gz")),
            ("https://h/r.git#v1:d", repository("https://h/r.git#v1:d")),
            ("git@h:r.git", repository("git@h:r.git")),
            ("github.com/a/b", repository("https://github.com/a/b")),
        ] {
            assert_eq!(Source::parse(text), expected, "{text}");
        }
    }
}
