//! Fetch a trusted Linux image once, then let the normal image store serve it.
//! A deferred reference is intentionally separate from a materialized tag.
mod auth;
pub(crate) mod base64;
pub(crate) mod configure;
pub(crate) use auth::Credentials;
pub(crate) mod client;
pub(crate) mod http;
pub(crate) mod login;
pub(crate) mod patience;
pub(crate) mod pull;
pub(crate) mod push;
pub(crate) mod search;
pub(crate) mod settings;
mod tls;
use crate::image::{self, name::Remote, store::Platform};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const ARCHIVE: &str = "docker-archive:";
const USAGE: &str =
    "usage: bolt pull [--lazy | --platform linux/ARCH] IMAGE [LOCAL_NAME] | docker-archive:FILE LOCAL_NAME";

fn source_name(raw: &str) -> Result<String> {
    if let Some(path) = raw.strip_prefix(ARCHIVE) {
        ensure!(!path.is_empty(), "missing Docker archive path");
        let path = fs::canonicalize(path).context("locating Docker archive")?;
        ensure!(path.is_file(), "expected a Docker save tar file");
        return Ok(format!(
            "{ARCHIVE}{}",
            path.to_str().context("non-UTF-8 archive path")?
        ));
    }
    Remote::parse(raw)?;
    Ok(raw.into())
}

// CLI writers may wait for another process. A local API request must never
// hold up the daemon behind an importer or a deferred network pull.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TagLock {
    Wait,
    Try,
}

// Serialize cold pulls of the same tag while letting independent tags progress.
pub(crate) fn lock(base: &Path, tag: &str) -> Result<File> {
    lock_with(base, tag, TagLock::Wait)
}

fn lock_with(base: &Path, tag: &str, mode: TagLock) -> Result<File> {
    let entry = image::name::entry(base, "pull-locks", tag)?;
    let locks = base.join("pull-locks");
    for dir in [&locks, &base.join("pending")] {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry)?;
    let flags = match mode {
        TagLock::Wait => libc::LOCK_EX,
        TagLock::Try => libc::LOCK_EX | libc::LOCK_NB,
    };
    // SAFETY: the returned file owns the descriptor for the duration of the operation.
    if unsafe { libc::flock(file.as_raw_fd(), flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(file)
}

pub(crate) struct Temp(pub(crate) PathBuf);
impl Temp {
    pub(crate) fn new(base: &Path) -> Result<Self> {
        for n in 0u64.. {
            let p = base.join(format!(".pull-{}-{n}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&p) {
                Ok(()) => return Ok(Self(p)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn publish(base: &Path, tag: &str, archive: &Path) -> Result<String> {
    let digest = image::import_in(base, tag, archive, base, None)?;
    if let Err(e) = fs::remove_file(image::name::entry(base, "pending", tag)?) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e.into());
        }
    }
    Ok(digest)
}

/// Pull lines for people. Scripts read the result from standard output.
pub(crate) struct Terminal;

impl pull::Progress for Terminal {
    fn message(&self, text: &str) {
        eprintln!("{text}");
    }
    fn layer(&self, id: &str, state: &str) {
        if state != "Pulling fs layer" {
            eprintln!("{id}: {state}");
        }
    }
    fn bytes(&self, _: &str, _: &str, _: u64, _: u64) {}
}

/// Saved credentials. A broken helper must not stop a pull of a public image.
fn credentials(remote: &Remote) -> Option<auth::Credentials> {
    auth::lookup(&remote.registry).unwrap_or_else(|e| {
        eprintln!("bolt: continuing without saved credentials: {e:#}");
        None
    })
}

/// A client with the user's settings.
pub(crate) fn client() -> Result<http::Client> {
    Ok(http::Client::new(settings::Settings::load()?))
}

/// Pull under the image's own name, with the caller's credentials only.
pub(crate) fn pull_remote(
    base: &Path,
    remote: &Remote,
    platform: Platform,
    credentials: Option<Credentials>,
    progress: &dyn pull::Progress,
) -> Result<pull::Pulled> {
    let tag = remote.local();
    pull_as(base, remote, &tag, platform, credentials, progress)
}

/// Pull an image and store it under a name of the caller's choice.
pub(crate) fn pull_as(
    base: &Path,
    remote: &Remote,
    tag: &str,
    platform: Platform,
    credentials: Option<Credentials>,
    progress: &dyn pull::Progress,
) -> Result<pull::Pulled> {
    let _lock = lock(base, tag)?;
    let client = client()?;
    let request = pull::Request {
        remote,
        platform,
        tag,
        credentials,
    };
    pull::pull(base, base, &client, &request, progress)
}

/// The caller holds the lock of the tag.
fn fetch(
    base: &Path,
    tag: &str,
    source: &str,
    platform: Platform,
    scratch: &Path,
) -> Result<String> {
    if let Some(path) = source.strip_prefix(ARCHIVE) {
        let archive = File::open(path).with_context(|| format!("opening {path}"))?;
        return Ok(image::load::load_as(base, archive, tag)?.id);
    }
    let remote = Remote::parse(source)?;
    let client = client()?;
    let request = pull::Request {
        platform,
        tag,
        credentials: credentials(&remote),
        remote: &remote,
    };
    Ok(pull::pull(base, scratch, &client, &request, &Terminal)?
        .image
        .id)
}

// Writers must hold the destination lock. Errors never authorize replacement.
pub(crate) fn claimed(base: &Path, tag: &str) -> Result<bool> {
    Ok(image::present(base, "tags", tag)? || image::present(base, "pending", tag)?)
}

/// An explicit import supersedes a pending pull. First-run seeding instead
/// returns None if another writer has already claimed either reference.
pub fn import(base: &Path, tag: &str, archive: &Path, if_absent: bool) -> Result<Option<String>> {
    let _lock = lock(base, tag)?;
    if if_absent && claimed(base, tag)? {
        return Ok(None);
    }
    publish(base, tag, archive).map(Some)
}

// Both interfaces pin a complete materialized reference before taking the
// destination lock. A concurrent reimport cannot change that record.
pub(crate) fn tag_local(
    base: &Path,
    pinned: &image::Resolved,
    target: &str,
    mode: TagLock,
) -> Result<()> {
    image::name::validate_new(target)?;
    let _lease = match mode {
        TagLock::Wait => Some(image::layers::lease(base)?),
        TagLock::Try => image::layers::try_lease(base)?,
    }
    .ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock))?;
    let _lock = lock_with(base, target, mode)?;
    // Docker clients expect that a tag moves. Deferred pulls and damaged
    // entries stay, as nobody can tell what they stand for.
    let moves = mode == TagLock::Try
        && !image::present(base, "pending", target)?
        && image::entry_is_file(base, target)?;
    if !moves && claimed(base, target)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("tag {target} already exists"),
        )
        .into());
    }
    let temp = Temp::new(base)?;
    let reference = temp.0.join("reference");
    pinned.write_reference(&reference)?;
    let entry = image::name::entry(base, "tags", target)?;
    if moves {
        return fs::rename(reference, entry).with_context(|| format!("moving tag {target}"));
    }
    // Publish a complete record without overwriting even a racing entry.
    fs::hard_link(reference, entry).with_context(|| format!("creating tag {target}"))?;
    Ok(())
}

// A lazy pull has no local config yet. Report a broken local reference even
// when a pending record also exists. The offline check cannot repair it.
fn unresolved_issue(base: &Path, tag: &str) -> &'static str {
    for (dir, issue) in [("tags", "invalid_reference"), ("pending", "pending_pull")] {
        let Ok(path) = image::name::entry(base, dir, tag) else {
            return "invalid_reference";
        };
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => return issue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return "invalid_reference",
        }
    }
    "missing_tag"
}

fn check_images(base: &Path, names: &[&str]) -> Result<i32> {
    use serde::ser::{SerializeSeq, Serializer};
    for name in names {
        image::name::validate(name)?;
    }
    // Stream one record at a time. A batch can repeat large configurations.
    let mut writer = serde_json::Serializer::new(io::stdout().lock());
    let mut records = writer.serialize_seq(Some(names.len()))?;
    let mut failed = false;
    for name in names {
        // Only read the local store. The registry resolver can start a pull.
        let image = image::resolve(base, name).ok();
        let config = image.as_ref().and_then(image::Resolved::defaults);
        let has_command = image
            .as_ref()
            .map(|_| config.is_some_and(|c| c.has_default_command()));
        let mut issues = Vec::new();
        if image.is_none() {
            issues.push(unresolved_issue(base, name));
        } else {
            if image.as_ref().is_some_and(|i| i.check_user().is_err()) {
                issues.push("unsupported_user");
            }
            if has_command == Some(false) {
                issues.push("command_required");
            }
        }
        failed |= !issues.is_empty();
        records.serialize_element(&serde_json::json!({
            "tag": name,
            "id": image.as_ref().map(|i| format!("sha256:{}", i.id())),
            "user": config.map(|c| c.user()),
            "has_default_command": has_command,
            "issues": issues,
        }))?;
    }
    records.end()?;
    writeln!(writer.into_inner())?;
    Ok(i32::from(failed))
}

pub fn image_command(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .iter()
        .map(|s| s.to_str().context("expected a UTF-8 image argument"))
        .collect::<Result<Vec<_>>>()?;
    match args.as_slice() {
        ["ls"] => {
            for (name, digest) in image::list(base)? {
                println!("{name} sha256:{digest}");
            }
        }
        ["inspect", name] => {
            let image = resolve(base, name)?;
            let name = image::stored_name(base, name)?;
            println!("{}", serde_json::to_string_pretty(&image.inspect(&name)?)?);
        }
        ["check", names @ ..] if !names.is_empty() => return check_images(base, names),
        ["tag", source, target] => {
            // The registry resolver would start a deferred download.
            let pinned = image::resolve(base, source)?;
            tag_local(base, &pinned, target, TagLock::Wait)?;
            println!("{target} sha256:{}", pinned.id());
        }
        ["rm", images @ ..] => return image::remove::command(base, false, images),
        ["save", args @ ..] => return image::save::command(base, args),
        ["history", name] => return image::usage::command(base, name),
        ["prune", options @ ..] => return image::remove::command(base, true, options),
        _ => bail!("usage: bolt image ls | inspect TAG | check TAG [TAG ...] | tag SOURCE TARGET | rm [-f] IMAGE... | prune [-a] | save [-o FILE] IMAGE... | history IMAGE"),
    }
    Ok(0)
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let mut lazy = false;
    let mut platform = None;
    let mut names = Vec::new();
    let mut args = args.iter().map(|arg| arg.to_str().context(USAGE));
    while let Some(arg) = args.next() {
        match arg? {
            "--lazy" if !lazy => lazy = true,
            "--platform" if platform.is_none() => {
                platform = Some(Platform::parse(args.next().context(USAGE)??)?);
            }
            arg if arg.starts_with("--platform=") && platform.is_none() => {
                platform = Some(Platform::parse(&arg["--platform=".len()..])?);
            }
            arg if arg.starts_with('-') => bail!("{USAGE}"),
            arg => names.push(arg),
        }
    }
    let (source, tag) = match names[..] {
        [source, tag] => (source_name(source)?, tag.to_owned()),
        [source] if !source.starts_with(ARCHIVE) => {
            (source.to_owned(), Remote::parse(source)?.local())
        }
        _ => bail!("{USAGE}"),
    };
    if names.len() == 2 {
        image::name::validate_new(&tag)?;
    }
    let tag = tag.as_str();
    let _lock = lock(base, tag)?;
    if lazy {
        ensure!(
            platform.is_none(),
            "--lazy always uses the native platform, pull without it to choose another"
        );
        ensure!(
            !image::present(base, "tags", tag)?,
            "tag {tag} is already materialized, use a new tag or pull without --lazy"
        );
        let temp = Temp::new(base)?;
        let meta = temp.0.join("source");
        fs::write(&meta, source)?;
        fs::rename(meta, image::name::entry(base, "pending", tag)?)?;
        println!("{tag} pending (full pull on first use)");
    } else {
        let platform = platform.unwrap_or_else(Platform::native);
        let digest = fetch(base, tag, &source, platform, base)?;
        println!("{tag} sha256:{digest}");
    }
    Ok(0)
}

/// `bolt push IMAGE`
pub fn push(base: &Path, args: Vec<OsString>) -> Result<i32> {
    const USAGE: &str = "usage: bolt push IMAGE";
    let [name] = args.as_slice() else {
        bail!("{USAGE}")
    };
    let name = name.to_str().context(USAGE)?;
    ensure!(!name.starts_with('-'), "{USAGE}");
    let remote = Remote::parse(name)?;
    let pushed = push_remote(base, &remote, credentials(&remote), &Terminal)?;
    println!("{} {}", remote.local(), pushed.digest);
    Ok(0)
}

/// Push the local image of this name.
pub(crate) fn push_remote(
    base: &Path,
    remote: &Remote,
    credentials: Option<Credentials>,
    progress: &dyn pull::Progress,
) -> Result<push::Pushed> {
    let name = remote.local();
    if !image::present(base, "tags", &image::stored_name(base, &name)?)? {
        return Err(client::NotFound(format!(
            "An image does not exist locally with the tag: {name}"
        ))
        .into());
    }
    let image = image::resolve(base, &name)?;
    let client = client()?;
    push::push(base, &client, &image, remote, credentials, progress)
}

/// `bolt load [-i FILE]`, with the archive on standard input by default.
pub fn load(base: &Path, args: Vec<OsString>) -> Result<i32> {
    const USAGE: &str = "usage: bolt load [-i FILE]";
    let file = match args.as_slice() {
        [] => None,
        [flag, path] if flag == "-i" || flag == "--input" => Some(Path::new(path).to_owned()),
        [arg] => {
            let arg = arg.to_str().context(USAGE)?;
            Some(PathBuf::from(arg.strip_prefix("--input=").context(USAGE)?))
        }
        _ => bail!("{USAGE}"),
    };
    let loaded = match &file {
        Some(path) => {
            let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
            image::load::load(base, file, None)?
        }
        None => {
            let input = io::stdin();
            ensure!(
                !io::IsTerminal::is_terminal(&input),
                "expected an image archive on standard input, or {USAGE}"
            );
            image::load::load(
                base,
                input.as_fd().try_clone_to_owned().map(File::from)?,
                None,
            )?
        }
    };
    for image in loaded {
        for name in image.names {
            println!("{name} sha256:{}", image.id);
        }
    }
    Ok(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Policy {
    #[default]
    Missing,
    Always,
    Never,
}

impl std::str::FromStr for Policy {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        match text {
            "missing" => Ok(Self::Missing),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            _ => bail!("expected --pull always, missing or never"),
        }
    }
}

/// Downloads use threads. A process that still has to enter new namespaces
/// must not, so they always run in a child.
fn download(base: &Path, args: &[&OsStr]) -> Result<()> {
    let status = Command::new("/proc/self/exe")
        .args(args)
        .env("BOLT_HOME", base)
        .stdin(Stdio::null())
        // Standard output belongs to the job that follows.
        .stdout(io::stderr().as_fd().try_clone_to_owned()?)
        .status()
        .context("starting the image download")?;
    ensure!(status.success(), "could not get the image");
    Ok(())
}

/// The image of a new job, pulled first if the policy asks for that.
pub(crate) fn obtain(base: &Path, tag: &str, policy: Policy) -> Result<image::Resolved> {
    if policy != Policy::Always {
        let error = match resolve(base, tag) {
            Ok(image) => return Ok(image),
            Err(e) => e,
        };
        let stored = image::stored_name(base, tag)?;
        if policy == Policy::Never || claimed(base, &stored)? || Remote::parse(tag).is_err() {
            return Err(error);
        }
        eprintln!("bolt: no local image {tag:?}, pulling it");
    }
    let base = std::path::absolute(base)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&base)?;
    download(&base, &["pull".as_ref(), tag.as_ref()])?;
    image::resolve(&base, tag)
}

/// Store a single image from an archive under this name.
pub(crate) fn load_archive(base: &Path, archive: &Path, tag: &str) -> Result<String> {
    let archive = archive.to_str().context("expected UTF-8 store path")?;
    let _lock = lock(base, tag)?;
    let source = format!("{ARCHIVE}{archive}");
    fetch(base, tag, &source, Platform::native(), base)
}

/// Where an image for another platform is kept, so that it never replaces the
/// one that this machine runs under the normal name.
pub(crate) fn foreign_name(remote: &Remote, platform: &Platform) -> String {
    let host = remote.registry.replace(':', "-");
    let version = match (&remote.digest, &remote.tag) {
        (Some(digest), _) => digest.replace(':', "-"),
        (None, Some(tag)) => tag.clone(),
        (None, None) => "latest".into(),
    };
    let platform = platform.to_string().replace('/', "-");
    format!("{platform}.platform.bolt/{host}/{}:{version}", remote.path)
}

fn is_for(image: &image::Resolved, platform: &Platform) -> Result<bool> {
    Ok(match image.config_bytes()? {
        Some(bytes) => platform.matches(&serde_json::from_slice(&bytes)?),
        // An imported directory tree does not say what it is for.
        None => *platform == Platform::native(),
    })
}

/// An image for one platform. `fetch` gets the name to store it under.
pub(crate) fn obtain_with(
    base: &Path,
    tag: &str,
    platform: &Platform,
    policy: Policy,
    fetch: &dyn Fn(&str) -> Result<()>,
) -> Result<image::Resolved> {
    let native = *platform == Platform::native();
    let resolved = image::resolve(base, tag).ok();
    let known = resolved.is_some();
    if let Some(image) = resolved {
        if policy != Policy::Always && is_for(&image, platform)? {
            return Ok(image);
        }
    }
    let Ok(remote) = Remote::parse(tag) else {
        return image::resolve(base, tag);
    };
    let name = match native && (!known || policy == Policy::Always) {
        true => remote.local(),
        false => foreign_name(&remote, platform),
    };
    if policy != Policy::Always {
        if let Ok(image) = image::resolve(base, &name) {
            return Ok(image);
        }
        // A broken local image is an error, not a reason to replace it.
        if claimed(base, &name)? {
            return image::resolve(base, &name);
        }
        eprintln!("bolt: no local image {tag:?} for {platform}, pulling it");
    }
    fetch(&name)?;
    image::resolve(base, &name)
}

/// The same, with the downloads in a child process.
pub(crate) fn obtain_for(
    base: &Path,
    tag: &str,
    platform: &Platform,
    policy: Policy,
) -> Result<image::Resolved> {
    obtain_with(base, tag, platform, policy, &|name| {
        // A pull that was put off until now has its own source.
        if pending(base, tag)?.is_some() && *platform == Platform::native() {
            return resolve(base, tag).map(drop);
        }
        let platform = platform.to_string();
        let args = ["pull", "--platform", &platform, tag, name];
        download(base, &args.map(OsStr::new))
    })
}

/// Keep the warm path identical to local images. No registry calls or locks.
pub fn resolve(base: &Path, tag: &str) -> Result<image::Resolved> {
    let initial = image::resolve(base, tag);
    if initial.is_ok() || pending(base, tag)?.is_none() {
        return initial;
    }
    let base = std::path::absolute(base)?;
    let scratch = Temp::new(&base)?;
    let args = [
        "--resolve-pending".as_ref(),
        tag.as_ref(),
        scratch.0.as_os_str(),
    ];
    download(&base, &args)?;
    image::resolve(&base, tag)
}

/// The spelling of a name under which a deferred pull is recorded.
fn pending(base: &Path, tag: &str) -> Result<Option<String>> {
    let other = image::name::alternate(tag);
    for name in std::iter::once(tag).chain(other.as_deref()) {
        if image::present(base, "pending", name)? {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

pub(crate) fn resolve_in(base: &Path, tag: &str, scratch: &Path) -> Result<image::Resolved> {
    let initial = image::resolve(base, tag);
    if initial.is_ok() {
        return initial;
    }
    let Some(tag) = pending(base, tag)? else {
        // A concurrent cold pull can complete between the two lookups.
        return image::resolve(base, tag);
    };
    let tag = tag.as_str();
    let pending = image::name::entry(base, "pending", tag)?;
    let _lock = lock(base, tag)?;
    if let Ok(path) = image::resolve(base, tag) {
        return Ok(path);
    }
    let source = source_name(&fs::read_to_string(pending)?)?;
    fetch(base, tag, &source, Platform::native(), scratch)?;
    image::resolve(base, tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_flags_urls_and_inline_credentials() {
        for name in [
            "-",
            "--insecure",
            "https://repo/name",
            "name:password@host/path",
            "bad\nname",
            "docker-archive:",
            "image@sha256:123",
            "../file",
        ] {
            assert!(source_name(name).is_err(), "{name}");
        }
        for name in [
            "alpine:3.22",
            "registry.example:5000/org/image:v1",
            &format!("repo/img@sha256:{}", "a".repeat(64)),
        ] {
            assert_eq!(source_name(name).unwrap(), name);
        }
    }
}
