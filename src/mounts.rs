//! Directory mounts for trusted jobs. The parent leases named volumes until
//! reap. Only the child, inside its private mount namespace, attaches them.
use crate::{api::labels, handover::Identity};
pub(crate) mod grants;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{CString, OsString},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    source: String,
    target: PathBuf,
    read_only: bool,
    external: bool,
    /// Mount the source only if it still is this file.
    expected: Option<Identity>,
}

impl Mount {
    pub(crate) fn expected(&self) -> Option<Identity> {
        self.expected
    }

    pub(crate) fn expect(&mut self, identity: Identity) {
        self.expected = Some(identity);
    }

    pub(crate) fn expect_anything(&mut self) {
        self.expected = None;
    }

    /// Open what this mounts. The store must be a canonical path.
    pub(crate) fn open(&self, store: &Path) -> Result<File> {
        open_source(&self.source, self.expected, store)
    }

    pub(crate) fn volume_name(&self) -> Option<&str> {
        (!self.source.starts_with('/')).then_some(self.source.as_str())
    }

    pub(crate) fn require_existing(&mut self) {
        self.external = true;
    }

    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    pub(crate) fn target(&self) -> &Path {
        &self.target
    }

    pub(crate) fn read_only(&self) -> bool {
        self.read_only
    }
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 128
            && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
        "invalid volume name {name:?}, expected a letter or digit followed by letters, digits, dots, underscores or hyphens (128 bytes max)"
    );
    Ok(())
}

fn check_path(path: &str) -> Result<()> {
    let rest = path
        .strip_prefix('/')
        .context("mount path must be absolute")?;
    ensure!(
        !path.contains('\0')
            && rest.split('/').all(|p| !matches!(p, "" | "." | ".."))
            && !matches!(rest.split('/').next(), Some("proc" | "sys" | "dev")),
        "invalid or reserved mount path {path:?}"
    );
    Ok(())
}

pub(crate) fn new(source: &str, target: &str, read_only: bool) -> Result<Mount> {
    check_path(target)?;
    if source.starts_with('/') {
        check_path(source)?;
    } else {
        validate_name(source)?;
    }
    Ok(Mount {
        source: source.to_owned(),
        target: target.into(),
        read_only,
        external: false,
        expected: None,
    })
}

pub fn parse(spec: &str) -> Result<Mount> {
    let mut parts = spec.split(':');
    let source = parts.next().unwrap();
    let target = parts.next().context("expected SOURCE:/target[:ro|rw]")?;
    let read_only = match parts.next() {
        Some("ro") => true,
        None | Some("rw") => false,
        _ => bail!("expected mount mode ro or rw"),
    };
    ensure!(parts.next().is_none(), "unexpected mount option");
    new(source, target, read_only)
}

pub fn parse_long(spec: &str) -> Result<Mount> {
    let (mut kind, mut source, mut target, mut read_only) = (None, None, None, None);
    for field in spec.split(',') {
        let (key, value) = field.split_once('=').unwrap_or((field, "true"));
        if matches!(key, "ro" | "readonly") {
            ensure!(read_only.is_none(), "duplicate read-only option");
            read_only = Some(
                value
                    .parse::<bool>()
                    .context("expected readonly=true or false")?,
            );
            continue;
        }
        ensure!(field.contains('='), "expected key=value in --mount");
        let slot = match key {
            "type" => &mut kind,
            "src" | "source" => &mut source,
            "dst" | "target" | "destination" => &mut target,
            _ => bail!("unsupported mount option {key:?}"),
        };
        ensure!(
            slot.replace(value).is_none(),
            "duplicate mount option {key:?}"
        );
    }
    let source = source.context("missing mount source")?;
    match kind.unwrap_or("volume") {
        "bind" => check_path(source)?,
        "volume" => validate_name(source)?,
        _ => bail!("expected type=bind or type=volume"),
    }
    new(
        source,
        target.context("missing mount target")?,
        read_only.unwrap_or(false),
    )
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub fn validate_resolver(mounts: &[Mount]) -> Result<()> {
    for m in mounts {
        ensure!(
            !overlap(&m.target, Path::new("/etc/resolv.conf")),
            "mount target {:?} conflicts with the private /etc/resolv.conf",
            m.target
        );
    }
    Ok(())
}

pub fn validate(mounts: &[Mount]) -> Result<()> {
    ensure!(mounts.len() <= 64, "at most 64 mounts per job");
    for (i, entry) in mounts.iter().enumerate() {
        for other in &mounts[..i] {
            ensure!(
                !overlap(&entry.target, &other.target),
                "overlapping mount targets {:?} and {:?}",
                entry.target,
                other.target
            );
        }
    }
    Ok(())
}

fn private_dir(path: &Path, create: bool) -> io::Result<bool> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a real volume directory",
        ));
    }
    Ok(false)
}

type VolumeLabels = std::collections::BTreeMap<String, String>;

// Never put metadata inside a mounted directory. The volume owner can write
// its contents, and an empty data directory must remain removable with rmdir.
fn labels_path(store: &Path, name: &str, create: bool) -> Result<Option<PathBuf>> {
    let dir = store.join("volume-labels");
    match private_dir(&dir, create) {
        Ok(_) => Ok(Some(dir.join(name))),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !create => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_labels(store: &Path, name: &str) -> Result<VolumeLabels> {
    let Some(path) = labels_path(store, name, false)? else {
        return Ok(VolumeLabels::new());
    };
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VolumeLabels::new()),
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "invalid volume labels file"
    );
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "oversized volume labels");
    labels::from_stored(&bytes)
}

fn forget_labels(store: &Path, name: &str) -> Result<()> {
    if let Some(path) = labels_path(store, name, false)? {
        match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => result?,
        }
    }
    Ok(())
}

// Serialize publication and removal across the CLI and all daemons. This
// lock is never held for the life of a job, nor when opening an existing
// volume for use. Its acquisition must not block the API event loop.
fn lock_volume_root(root: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    // SAFETY: the lock stays with this open file description until close.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error()).context("volume store is busy");
    }
    Ok(file)
}

fn create_volume(store: &Path, name: &str, labels: &VolumeLabels) -> Result<bool> {
    let root = store.join("volumes");
    let path = root.join(name);
    let exists = || match private_dir(&path, false) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    if exists()? {
        return Ok(false);
    }
    let _guard = lock_volume_root(&root)?;
    if exists()? {
        return Ok(false);
    }
    // A crash between preparing metadata and publishing the directory, or
    // between removal and cleanup, can leave an orphan. Never inherit it.
    forget_labels(store, name)?;
    let publish = || -> Result<()> {
        if !labels.is_empty() {
            let file = labels_path(store, name, true)?.context("missing volume label directory")?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(file)?;
            output.write_all(&serde_json::to_vec(labels)?)?;
            output.sync_all()?;
        }
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(())
    };
    if let Err(e) = publish() {
        let _ = forget_labels(store, name);
        return Err(e);
    }
    Ok(true)
}

fn volume(
    store: &Path,
    name: &str,
    labels: Option<&VolumeLabels>,
    exclusive: bool,
) -> Result<(File, bool)> {
    let create = labels.is_some();
    validate_name(name)?;
    let root = store.join("volumes");
    if create {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(store)?;
    }
    private_dir(&root, create)?;
    let path = root.join(name);
    let created = match labels {
        Some(labels) => create_volume(store, name, labels)?,
        None => false,
    };
    private_dir(&path, false).with_context(|| format!("opening volume {name:?}"))?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&path)?;
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: the lock stays with this open file description until close.
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("volume {name:?} is busy"));
    }
    // A concurrent removal may have won the lock before we opened the directory.
    let (before, after) = (file.metadata()?, path.symlink_metadata()?);
    ensure!(
        (before.dev(), before.ino()) == (after.dev(), after.ino()),
        "volume {name:?} changed while opening"
    );
    Ok((file, created))
}

fn lease_external(store: &Path, name: &str) -> Result<File> {
    let (lease, _) = volume(store, name, None, false)
        .with_context(|| format!("opening existing external volume {name:?}"))?;
    Ok(lease)
}

pub(crate) fn hold_external<'a>(
    store: &Path,
    mounts: impl Iterator<Item = &'a Mount>,
) -> Result<Vec<File>> {
    let mut seen = std::collections::BTreeSet::new();
    mounts
        .filter(|m| m.external)
        .filter_map(Mount::volume_name)
        .filter(|name| seen.insert(*name))
        .map(|name| lease_external(store, name))
        .collect()
}

pub fn hold_volumes(store: &Path, mounts: &[Mount]) -> Result<Vec<File>> {
    hold_volumes_with(store, mounts, |_| {})
}

pub(crate) fn hold_volumes_with(
    store: &Path,
    mounts: &[Mount],
    mut on_create: impl FnMut(&str),
) -> Result<Vec<File>> {
    validate(mounts)?;
    let mut held = Vec::new();
    for (index, entry) in mounts.iter().enumerate() {
        let Some(name) = entry.volume_name() else {
            continue;
        };
        // A job can mount a volume more than once. One shared lease per
        // name suffices, even for different destinations and access modes.
        if mounts[..index]
            .iter()
            .any(|m| m.volume_name() == Some(name))
        {
            continue;
        }
        // Detached supervisors close inherited descriptors. Reopen without
        // creation on every launch, including retries after an exit.
        if entry.external {
            held.push(lease_external(store, name)?);
            continue;
        }
        let (lease, created) = volume(store, name, Some(&VolumeLabels::new()), false)?;
        if created {
            on_create(name);
        }
        held.push(lease);
    }
    Ok(held)
}

pub(crate) fn volume_names(store: &Path, limit: usize) -> Result<Vec<String>> {
    let root = store.join("volumes");
    if let Err(e) = private_dir(&root, false) {
        if e.kind() == io::ErrorKind::NotFound {
            return Ok(Vec::new());
        }
        return Err(e.into());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&root)? {
        ensure!(names.len() < limit, "too many local volumes to list");
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_dir(),
            "expected a real volume directory"
        );
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid volume name"))?;
        validate_name(&name)?;
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct VolumeInfo {
    name: String,
    driver: &'static str,
    scope: &'static str,
    mountpoint: String,
    pub(crate) labels: VolumeLabels,
    options: VolumeLabels,
}

pub(crate) fn volume_info(
    store: &Path,
    name: &str,
    create: Option<&VolumeLabels>,
) -> Result<(VolumeInfo, bool)> {
    let (_lease, created) = volume(store, name, create, false)?;
    let path = store.join("volumes").join(name).canonicalize()?;
    Ok((
        VolumeInfo {
            name: name.to_owned(),
            driver: "local",
            scope: "local",
            mountpoint: path
                .to_str()
                .context("expected a UTF-8 store path")?
                .to_owned(),
            labels: read_labels(store, name)?,
            options: VolumeLabels::new(),
        },
        created,
    ))
}

pub(crate) fn volume_in_use(store: &Path, name: &str) -> Result<bool> {
    // A temporary exclusive lock also detects CLI jobs and other daemons.
    match volume(store, name, None, true) {
        Ok(_) => Ok(false),
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
        {
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn remove_volume(store: &Path, name: &str) -> Result<()> {
    remove_volume_if(store, name, |_| true).map(|_| ())
}

pub(crate) fn remove_volume_if(
    store: &Path,
    name: &str,
    selected: impl FnOnce(&VolumeLabels) -> bool,
) -> Result<bool> {
    let _lease = volume(store, name, None, true)?;
    let _guard = lock_volume_root(&store.join("volumes"))?;
    // Read and match the current labels under both locks. Another client
    // may have replaced a volume by the same name since enumeration.
    if !selected(&read_labels(store, name)?) {
        return Ok(false);
    }
    fs::remove_dir(store.join("volumes").join(name))
        .context("only empty, unused volumes can be removed")?;
    forget_labels(store, name)?;
    Ok(true)
}

const VOLUME_USAGE: &str = "usage: bolt volume create [--label KEY[=VALUE]]... NAME | ls [--filter label=KEY[=VALUE]]... | inspect NAME | rm NAME";

fn volume_options<'a>(
    args: &[&'a str],
    long: &str,
    short: &str,
    mut apply: impl FnMut(&str) -> Result<()>,
) -> Result<Option<&'a str>> {
    let mut name = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            ensure!(name.replace(arg).is_none(), VOLUME_USAGE);
            continue;
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        ensure!(flag == long || flag == short, VOLUME_USAGE);
        apply(inline.or_else(|| args.next()).context(VOLUME_USAGE)?)?;
    }
    Ok(name)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .iter()
        .map(|arg| arg.to_str().context("expected UTF-8 volume arguments"))
        .collect::<Result<Vec<_>>>()?;
    match args.as_slice() {
        ["ls", options @ ..] => {
            let mut filter = labels::Filter::default();
            let name = volume_options(options, "--filter", "-f", |value| {
                filter.push(
                    value
                        .strip_prefix("label=")
                        .context("expected label=KEY[=VALUE]")?,
                )
            })?;
            ensure!(name.is_none(), VOLUME_USAGE);
            for name in volume_names(store, usize::MAX)? {
                if !filter.is_empty() {
                    // Hold a shared lease while checking metadata, just as
                    // inspect does. Another CLI may remove a listed name.
                    match volume_info(store, &name, None) {
                        Ok((info, _)) if filter.matches(&info.labels) => (),
                        Ok(_) => continue,
                        Err(e)
                            if e.downcast_ref::<io::Error>()
                                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
                        {
                            continue
                        }
                        Err(e) => return Err(e),
                    }
                }
                println!("{name}");
            }
        }
        ["create", options @ ..] => {
            let mut labels = VolumeLabels::new();
            let name = volume_options(options, "--label", "-l", |pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                ensure!(
                    labels.insert(key.to_owned(), value.to_owned()).is_none(),
                    "duplicate volume label"
                );
                Ok(())
            })?
            .context(VOLUME_USAGE)?;
            labels::validate(&labels)?;
            volume(store, name, Some(&labels), false)?;
            println!("{name}");
        }
        ["inspect", name] => {
            let (info, _) = volume_info(store, name, None)?;
            println!("{}", serde_json::json!([info]));
        }
        ["rm", name] => {
            remove_volume(store, name)?;
            println!("{name}");
        }
        _ => bail!(VOLUME_USAGE),
    }
    Ok(0)
}

// Pin each component without ever following a symlink. A missing directory
// may be created only beneath a writable overlay, never on a bind source.
pub(crate) fn walk(mut dir: File, path: &Path, create: bool) -> Result<File> {
    for part in path.strip_prefix("/")?.iter() {
        let name = CString::new(part.as_encoded_bytes())?;
        let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: name is a single validated component, dir remains open.
        let open = || unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        let mut fd = open();
        if fd < 0 && create && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            // SAFETY: the parent fd is pinned and the name contains no slash.
            if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } < 0 {
                return Err(io::Error::last_os_error().into());
            }
            fd = open();
        }
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: ownership of the fresh descriptor transfers to File exactly once.
        dir = unsafe { File::from_raw_fd(fd) };
    }
    Ok(dir)
}

pub(crate) fn attach(source: File, target: File, read_only: bool) -> Result<()> {
    let flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as u32;
    // SAFETY: every syscall uses pinned fds with an empty C pathname.
    // This makes a detached, non-recursive clone, excluding host submounts.
    let fd = unsafe { libc::syscall(libc::SYS_open_tree, source.as_raw_fd(), c"".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("open_tree");
    }
    // SAFETY: open_tree returned a fresh descriptor.
    let tree = unsafe { File::from_raw_fd(fd as i32) };
    let mut attr = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_NODEV | libc::MOUNT_ATTR_NOSUID,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    if read_only {
        attr.attr_set |= libc::MOUNT_ATTR_RDONLY;
    }
    // SAFETY: attr is initialized and sized according to the Linux UAPI.
    // Only add flags, preserving any stricter restrictions on the host.
    if unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            &attr,
            std::mem::size_of_val(&attr),
        )
    } < 0
    {
        return Err(io::Error::last_os_error()).context("mount_setattr (Linux 5.12+ required)");
    }
    // SAFETY: both file descriptors stay open until attachment completes.
    if unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            target.as_raw_fd(),
            c"".as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
        )
    } < 0
    {
        return Err(io::Error::last_os_error()).context("move_mount");
    }
    Ok(())
}

// Two paths on the same filesystem under different mount IDs can alias
// through a bind mount even when neither path contains a symlink.
fn mount_id(file: &File) -> Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let value = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .context("missing mount ID")?;
    Ok(value.trim().parse()?)
}

pub(crate) fn bind_source(path: &Path, store: &Path) -> Result<File> {
    ensure!(!overlap(path, store), "bind source overlaps the Bolt store");
    let source = walk(File::open("/")?, path, false)
        .with_context(|| format!("opening bind source {path:?} without symlinks"))?;
    let root = File::open(store)?;
    if source.metadata()?.dev() == root.metadata()?.dev() {
        ensure!(
            mount_id(&source)? == mount_id(&root)?,
            "cannot verify bind source on a separate mount of the Bolt store filesystem"
        );
    }
    Ok(source)
}

/// Open what a container mounts, a named volume or a directory of the host.
/// Refuse a directory that is not the one that was shared.
pub(crate) fn open_source(source: &str, expected: Option<Identity>, store: &Path) -> Result<File> {
    if !source.starts_with('/') {
        let volume = Path::new("/volumes").join(source);
        return walk(File::open(store)?, &volume, false);
    }
    let file = bind_source(Path::new(source), store)?;
    if let Some(expected) = expected {
        ensure!(
            Identity::of(&file)? == expected,
            "{source:?} was replaced since the container was created. Create the container again, or allow the directory with: bolt bind allow DIR"
        );
    }
    Ok(file)
}

pub fn install(store: &Path, mounts: &[Mount], read_only_root: bool) -> Result<()> {
    if mounts.is_empty() {
        return Ok(());
    }
    let store = store.canonicalize()?;
    for m in mounts {
        let source = m.open(&store)?;
        let target = walk(File::open(".")?, &m.target, !read_only_root).with_context(|| {
            format!(
                "opening mount target {:?} (read-only roots need an existing directory)",
                m.target
            )
        })?;
        attach(source, target, m.read_only)
            .with_context(|| format!("mounting {:?} at {:?}", m.source, m.target))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_leases_never_create_missing_data_on_relaunch() -> Result<()> {
        let store = std::env::temp_dir().join(format!("bolt-external-{}", std::process::id()));
        fs::create_dir(&store)?;
        let mut entries = [parse("input:/one")?, parse("input:/two:ro")?];
        for mount in &mut entries {
            mount.require_existing();
        }
        assert!(hold_external(&store, entries.iter()).is_err());
        assert!(!store.join("volumes").exists());
        volume(&store, "input", Some(&VolumeLabels::new()), false)?;
        let startup = hold_external(&store, entries.iter())?;
        assert_eq!(startup.len(), 1);
        let job = hold_volumes(&store, &entries)?;
        drop(startup);
        assert!(remove_volume(&store, "input").is_err());
        drop(job);
        remove_volume(&store, "input")?;
        assert!(hold_volumes(&store, &entries).is_err());
        assert!(!store.join("volumes/input").exists());
        fs::remove_dir_all(store)?;
        Ok(())
    }

    #[test]
    fn mount_syntax_and_modes() -> Result<()> {
        assert_eq!(
            parse("/work dir:/src:ro")?,
            parse_long("type=bind,source=/work dir,target=/src,readonly")?
        );
        assert_eq!(
            parse("cache-1:/tmp:rw")?,
            parse_long("src=cache-1,dst=/tmp,readonly=false")?
        );
        assert_eq!(
            parse("cache:/tmp")?,
            parse_long("type=volume,src=cache,destination=/tmp")?
        );
        for invalid in [
            "",
            "tmp",
            "../x:/tmp",
            "a/b:/tmp",
            "cache:/tmp:Z",
            "cache:/tmp:ro:rw",
            "cache:relative",
            "cache:/",
            "cache:/./etc",
            "cache:/tmp/../bin",
            "cache:/etc//data",
            "cache:/dev/null",
            "cache:/proc",
            "cache:/sys",
            "/:/export",
            "/dev/shm:/data",
            "/proc/self/fd:/data",
            "/sys:/data",
            ":/data",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        for invalid in [
            "type=bind,src=cache,dst=/data",
            "type=volume,src=/work,target=/dest",
            "type=tmpfs,src=cache,dst=/data",
            "src=cache",
            "target=/src",
            "src=cache,dst=/data,readonly,ro",
            "src=cache,dst=/data,src=other",
            "src=cache,dst=/data,destination=/other",
            "src=cache,dst=/data,foo=x",
            "src=cache,dst=/data,ro=invalid",
        ] {
            assert!(parse_long(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn resolver_conflicts_are_component_wise() -> Result<()> {
        for target in ["/etc", "/etc/resolv.conf", "/etc/resolv.conf/data"] {
            assert!(validate_resolver(&[parse(&format!("cache:{target}"))?]).is_err());
        }
        validate_resolver(&[parse("cache:/etc/resolv.conf.d")?, parse("data:/etc/ssl")?])
    }

    #[test]
    fn mount_conflicts() -> Result<()> {
        for target in ["/data", "/data/folder", "/data/folder/archive"] {
            let mut mounts = [parse("first:/data")?, parse(&format!("second:{target}"))?];
            assert!(validate(&mounts).is_err());
            mounts.reverse();
            assert!(validate(&mounts).is_err());
        }
        validate(&[parse("first:/data")?, parse("second:/database")?])?;
        let lots = (0..65)
            .map(|i| parse(&format!("vol{i}:/dest{i}")))
            .collect::<Result<Vec<_>>>()?;
        assert!(validate(&lots).is_err());
        Ok(())
    }
}
