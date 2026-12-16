//! Fetch a trusted Linux image once, then let the normal image store serve it.
//! Crane handles registry auth, transport, layer verification and whiteouts.
//! A deferred reference is intentionally separate from a materialized tag.
use crate::image;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const ARCHIVE: &str = "docker-archive:";
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};
const USAGE: &str = "usage: bolt pull [--lazy] REGISTRY_IMAGE|docker-archive:FILE LOCAL_TAG";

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
    let (name, digest) = raw
        .split_once('@')
        .map_or((raw, None), |(n, d)| (n, Some(d)));
    ensure!(
        raw.len() <= 1024
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_.:-".contains(&c))
            && !name.contains("//")
            && !name.contains(".."),
        "expected a registry reference without URL scheme or credentials"
    );
    if let Some(d) = digest {
        ensure!(
            d.strip_prefix("sha256:")
                .is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())),
            "expected @sha256: followed by 64 hex digits"
        );
    }
    Ok(raw.into())
}

// CLI writers may wait for another process. A local API request must never
// hold up the daemon behind an importer or a deferred network pull.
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

fn crane(command: &mut Command, operation: &str) -> Result<()> {
    let status = command
        .stdout(Stdio::null())
        .status()
        .context("running crane (install google/go-containerregistry's crane on PATH)")?;
    ensure!(status.success(), "crane {operation} failed ({status})");
    Ok(())
}

// Check the selected image, including single-platform registry responses
// that cannot be filtered by the manifest-list platform selector.
fn json_member(path: &Path, name: &str) -> Result<serde_json::Value> {
    let mut archive = tar::Archive::new(File::open(path)?);
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.path()?.as_ref() == Path::new(name) {
            ensure!(entry.size() <= 16 * 1024 * 1024, "oversized image metadata");
            return Ok(serde_json::from_reader(entry.take(16 * 1024 * 1024))?);
        }
    }
    bail!("missing {name} in Docker save archive")
}
fn image_defaults(path: &Path) -> Result<crate::config::Defaults> {
    let manifest = json_member(path, "manifest.json")?;
    ensure!(
        manifest.as_array().is_some_and(|a| a.len() == 1),
        "expected a single image"
    );
    let config = json_member(
        path,
        manifest[0]["Config"].as_str().context("missing config")?,
    )?;
    ensure!(
        config["os"] == "linux" && config["architecture"] == ARCH,
        "expected linux/{ARCH}, found {}/{}",
        config["os"],
        config["architecture"]
    );
    crate::config::Defaults::from_oci(&config["config"])
}

fn publish(
    base: &Path,
    tag: &str,
    archive: &Path,
    scratch: &Path,
    config: Option<&crate::config::Defaults>,
) -> Result<String> {
    let digest = image::import_in(base, tag, archive, scratch, config)?;
    if let Err(e) = fs::remove_file(image::name::entry(base, "pending", tag)?) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e.into());
        }
    }
    Ok(digest)
}

fn fetch(base: &Path, tag: &str, source: &str, scratch: &Path) -> Result<String> {
    let temp = Temp::new(scratch)?;
    let archive = if let Some(path) = source.strip_prefix(ARCHIVE) {
        PathBuf::from(path)
    } else {
        let path = temp.0.join("image.tar");
        crane(
            Command::new("crane")
                .args(["pull", "--platform", &format!("linux/{ARCH}"), source])
                .arg(&path)
                .stdin(Stdio::null()),
            "pull",
        )?;
        path
    };
    crane(
        Command::new("crane")
            .args(["validate", "--tarball"])
            .arg(&archive)
            .stdin(Stdio::null()),
        "validate",
    )?;
    let config = image_defaults(&archive)?;
    let rootfs = temp.0.join("rootfs.tar");
    crane(
        Command::new("crane")
            .args(["export", "-"])
            .arg(&rootfs)
            .stdin(File::open(&archive)?),
        "export",
    )?;
    publish(base, tag, &rootfs, &temp.0, Some(&config))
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
    publish(base, tag, archive, base, None).map(Some)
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
    let _lock = lock_with(base, target, mode)?;
    if claimed(base, target)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("tag {target} already exists"),
        )
        .into());
    }
    let temp = Temp::new(base)?;
    let reference = temp.0.join("reference");
    pinned.write_reference(&reference)?;
    // Publish a complete record without overwriting even a racing entry.
    fs::hard_link(reference, image::name::entry(base, "tags", target)?)
        .with_context(|| format!("creating tag {target}"))?;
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
        _ => bail!("usage: bolt image ls | inspect TAG | check TAG [TAG ...] | tag SOURCE TARGET"),
    }
    Ok(0)
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let lazy = args.first().is_some_and(|x| x == "--lazy");
    let args = &args[usize::from(lazy)..];
    ensure!(args.len() == 2, "{USAGE}");
    let source = source_name(args[0].to_str().context(USAGE)?)?;
    let tag = args[1].to_str().context(USAGE)?;
    image::name::validate_new(tag)?;
    let _lock = lock(base, tag)?;
    if lazy {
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
        let digest = fetch(base, tag, &source, base)?;
        println!("{tag} sha256:{digest}");
    }
    Ok(0)
}

/// Keep the warm path identical to local images. No registry calls or locks.
pub fn resolve(base: &Path, tag: &str) -> Result<image::Resolved> {
    resolve_in(base, tag, base)
}

pub(crate) fn resolve_in(base: &Path, tag: &str, scratch: &Path) -> Result<image::Resolved> {
    let initial = image::resolve(base, tag);
    if initial.is_ok() {
        return initial;
    }
    let other = image::name::alternate(tag);
    let mut deferred = None;
    for name in std::iter::once(tag).chain(other.as_deref()) {
        if image::present(base, "pending", name)? {
            deferred = Some(name);
            break;
        }
    }
    let Some(tag) = deferred else {
        // A concurrent cold pull can complete between the two lookups.
        return image::resolve(base, tag);
    };
    let pending = image::name::entry(base, "pending", tag)?;
    let _lock = lock(base, tag)?;
    if let Ok(path) = image::resolve(base, tag) {
        return Ok(path);
    }
    let source = source_name(&fs::read_to_string(pending)?)?;
    fetch(base, tag, &source, scratch)?;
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
