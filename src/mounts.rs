//! Bind mounts and volumes for trusted jobs. The parent leases named volumes until
//! reap. Only the child, inside its private mount namespace, attaches them.
use crate::api::labels;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod attach;
mod copy;
mod fill;
pub(crate) mod trash;
pub(crate) use attach::{attach, bind_source, install, walk};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    source: String,
    target: PathBuf,
    read_only: bool,
    external: bool,
    /// Start an empty volume with the image's files.
    copy: bool,
    /// The volume belongs to this container and has a generated name.
    anonymous: bool,
}

impl Mount {
    pub(crate) fn volume_name(&self) -> Option<&str> {
        (!self.source.starts_with('/')).then_some(self.source.as_str())
    }

    /// Where the data is on the host.
    pub(crate) fn host_path(&self, base: &Path) -> PathBuf {
        match self.volume_name() {
            Some(name) => base.join("volumes").join(name),
            None => PathBuf::from(&self.source),
        }
    }

    pub(crate) fn require_existing(&mut self) {
        self.external = true;
    }

    pub(crate) fn without_copy(mut self) -> Self {
        self.copy = false;
        self
    }

    pub(crate) fn anonymous(&self) -> bool {
        self.anonymous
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

/// The label by which Docker, its clients and Bolt recognize volumes that
/// nobody has named. Pruning selects them by default.
pub(crate) const ANONYMOUS: &str = "com.docker.volume.anonymous";

pub(crate) fn generated_name() -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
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

/// Resolve `.`, `..` and repeated slashes by name alone, as Docker does.
fn clean_path(path: &str) -> Result<String> {
    ensure!(
        path.starts_with('/') && !path.contains('\0'),
        "mount path {path:?} must be absolute"
    );
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            name => parts.push(name),
        }
    }
    ensure!(
        !matches!(parts.first(), None | Some(&("proc" | "sys" | "dev"))),
        "invalid or reserved mount path {path:?}"
    );
    Ok(format!("/{}", parts.join("/")))
}

pub(crate) fn new(source: &str, target: &str, read_only: bool) -> Result<Mount> {
    let target = clean_path(target)?.into();
    let source = if source.starts_with('/') {
        clean_path(source)?
    } else {
        validate_name(source)?;
        source.to_owned()
    };
    Ok(Mount {
        source,
        target,
        read_only,
        external: false,
        copy: true,
        anonymous: false,
    })
}

/// A new volume for one container. Its name is chosen here, so a container
/// that restarts finds the same data.
pub(crate) fn anonymous(target: &str, read_only: bool) -> Result<Mount> {
    Ok(Mount {
        anonymous: true,
        ..new(&generated_name()?, target, read_only)?
    })
}

pub fn parse(spec: &str) -> Result<Mount> {
    let mut parts = spec.split(':');
    let source = parts.next().unwrap();
    let Some(target) = parts.next() else {
        return anonymous(source, false);
    };
    let (mut mode, mut nocopy) = (None, false);
    for option in parts.next().into_iter().flat_map(|list| list.split(',')) {
        match option {
            "ro" | "rw" if mode.is_none() => mode = Some(option == "ro"),
            "nocopy" if !nocopy && !source.starts_with('/') => nocopy = true,
            _ => bail!("unsupported or duplicate mount option {option:?}"),
        }
    }
    ensure!(parts.next().is_none(), "unexpected mount field");
    let mount = new(source, target, mode.unwrap_or(false))?;
    Ok(if nocopy { mount.without_copy() } else { mount })
}

pub fn parse_long(spec: &str) -> Result<Mount> {
    let (mut kind, mut source, mut target) = (None, None, None);
    let (mut read_only, mut nocopy) = (None, None);
    for field in spec.split(',') {
        let (key, value) = field.split_once('=').unwrap_or((field, "true"));
        let switch = match key {
            "ro" | "readonly" => Some(&mut read_only),
            "volume-nocopy" => Some(&mut nocopy),
            _ => None,
        };
        if let Some(switch) = switch {
            let value = value
                .parse::<bool>()
                .with_context(|| format!("expected {key}=true or false"))?;
            ensure!(
                switch.replace(value).is_none(),
                "duplicate mount option {key:?}"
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
    let target = target.context("missing mount target")?;
    let read_only = read_only.unwrap_or(false);
    let kind = kind.unwrap_or("volume");
    let source = match source {
        None if kind == "volume" => {
            let mount = anonymous(target, read_only)?;
            return Ok(if nocopy == Some(true) {
                mount.without_copy()
            } else {
                mount
            });
        }
        source => source.context("missing mount source")?,
    };
    match kind {
        "bind" => {
            clean_path(source)?;
            ensure!(nocopy.is_none(), "volume-nocopy requires type=volume");
        }
        "volume" => validate_name(source)?,
        _ => bail!("expected type=bind or type=volume"),
    }
    let mount = new(source, target, read_only)?;
    Ok(if nocopy == Some(true) {
        mount.without_copy()
    } else {
        mount
    })
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

const RESOLVER: &str = "/etc/resolv.conf";

/// A file of the user's own replaces the private resolver configuration.
pub(crate) fn own_resolver(mounts: &[Mount]) -> bool {
    mounts.iter().any(replaces_resolver)
}

fn replaces_resolver(m: &Mount) -> bool {
    m.target == Path::new(RESOLVER) && m.volume_name().is_none()
}

pub fn validate_resolver(mounts: &[Mount]) -> Result<()> {
    for m in mounts {
        ensure!(
            replaces_resolver(m) || !overlap(&m.target, Path::new(RESOLVER)),
            "mount target {:?} conflicts with the private {RESOLVER}",
            m.target
        );
    }
    Ok(())
}

pub fn validate(mounts: &[Mount]) -> Result<()> {
    ensure!(mounts.len() <= 64, "at most 64 mounts per job");
    for (i, entry) in mounts.iter().enumerate() {
        ensure!(
            mounts[..i].iter().all(|m| m.target != entry.target),
            "duplicate mount point {:?}",
            entry.target
        );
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
// volume for use. A holder needs it for a moment, so wait for that, but never
// long enough to block the API event loop noticeably.
fn lock_volume_root(root: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    // SAFETY: the lock stays with this open file description until close.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_micros(200));
            }
            io::ErrorKind::Interrupted => {}
            _ => return Err(error).context("volume store is busy"),
        }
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
        // Container users other than root need to enter it. The private
        // directory around all volumes keeps other host users out.
        DirBuilder::new().mode(0o755).create(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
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
        let labels = entry
            .anonymous
            .then(|| (ANONYMOUS.to_owned(), String::new()))
            .into_iter()
            .collect();
        let (lease, created) = volume(store, name, Some(&labels), false)?;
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

/// What is left to do for a volume whose name no longer exists.
pub(crate) enum Removed {
    Done,
    /// Files wait in the trash under this name, see [`trash::purge`].
    Files(String),
}

pub(crate) fn remove_volume(store: &Path, name: &str) -> Result<Removed> {
    remove_volume_if(store, name, |_| true)?.context("volume was not removed")
}

pub(crate) fn remove_volume_if(
    store: &Path,
    name: &str,
    selected: impl FnOnce(&VolumeLabels) -> bool,
) -> Result<Option<Removed>> {
    let _lease = volume(store, name, None, true)?;
    let _guard = lock_volume_root(&store.join("volumes"))?;
    // Read and match the current labels under both locks. Another client
    // may have replaced a volume by the same name since enumeration.
    if !selected(&read_labels(store, name)?) {
        return Ok(None);
    }
    let removed = match fs::remove_dir(store.join("volumes").join(name)) {
        Ok(()) => Removed::Done,
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
            Removed::Files(trash::retire(store, name)?)
        }
        Err(e) => return Err(e.into()),
    };
    // The volume is gone. `create_volume` never inherits what is left here.
    if let Err(error) = forget_labels(store, name) {
        eprintln!("bolt: deleting the labels of the removed volume {name:?}: {error:#}");
    }
    Ok(Some(removed))
}

const VOLUME_USAGE: &str = "usage: bolt volume create [--label KEY[=VALUE]]... NAME | ls [--filter label=KEY[=VALUE]]... | inspect NAME | rm [-f] NAME...";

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

/// Delete the anonymous volumes of a container that no longer exists. One
/// that another container still uses is kept, as in Docker.
pub(crate) fn remove_anonymous(store: &Path, mounts: &[Mount]) {
    for m in mounts.iter().filter(|m| m.anonymous) {
        let result = match remove_volume(store, &m.source) {
            Ok(Removed::Files(item)) => trash::purge(store, &[item]).map(drop),
            Ok(Removed::Done) => Ok(()),
            Err(e) if missing(&e) || busy(&e) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(error) = result {
            eprintln!("bolt: removing anonymous volume {}: {error:#}", m.source);
        }
    }
}

pub(crate) fn busy(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock)
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    // Volumes can belong to any container user.
    crate::runtime::identity::enter(store)?;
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
                        Err(e) if missing(&e) => continue,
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
        ["rm", names @ ..] => {
            let force = matches!(names.first(), Some(&("-f" | "--force")));
            let names = &names[usize::from(force)..];
            ensure!(!names.is_empty(), VOLUME_USAGE);
            let mut code = 0;
            for name in names {
                let files = |removed| match removed {
                    Removed::Files(item) => trash::purge(store, &[item]).map(drop),
                    Removed::Done => Ok(()),
                };
                match remove_volume(store, name).and_then(files) {
                    Ok(()) => println!("{name}"),
                    // Like Docker, force only tolerates a missing volume and
                    // one failure does not keep the others.
                    Err(e) if force && missing(&e) => (),
                    Err(e) => {
                        eprintln!("bolt: removing volume {name:?}: {e:#}");
                        code = 125;
                    }
                }
            }
            return Ok(code);
        }
        _ => bail!(VOLUME_USAGE),
    }
    Ok(0)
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
    fn creating_a_volume_waits_for_another_creation_but_not_forever() -> Result<()> {
        let store = std::env::temp_dir().join(format!("bolt-busy-{}", std::process::id()));
        fs::create_dir(&store)?;
        volume(&store, "first", Some(&VolumeLabels::new()), false)?;
        let held = lock_volume_root(&store.join("volumes"))?;
        let create = |name| volume(&store, name, Some(&VolumeLabels::new()), false).map(drop);
        std::thread::scope(|scope| {
            let second = scope.spawn(|| create("second"));
            std::thread::sleep(Duration::from_millis(50));
            drop(held);
            second.join().unwrap()
        })?;
        let _held = lock_volume_root(&store.join("volumes"))?;
        let error = create("third").unwrap_err();
        assert!(error.to_string().contains("volume store is busy"));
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
        assert_eq!(
            parse("cache:/tmp:nocopy,ro")?,
            parse_long("src=cache,dst=/tmp,volume-nocopy,readonly")?
        );
        assert_eq!(
            parse("cache:/tmp")?,
            parse_long("src=cache,dst=/tmp,volume-nocopy=false")?
        );
        for invalid in [
            "",
            "tmp",
            "/proc/x",
            "../x:/tmp",
            "a/b:/tmp",
            "cache:/tmp:Z",
            "cache:/tmp:ro:rw",
            "cache:/tmp:ro,rw",
            "cache:/tmp:",
            "cache:/tmp:nocopy,nocopy",
            "/work:/tmp:nocopy",
            "cache:relative",
            "cache:/",
            "cache:/..",
            "cache:/data/../..",
            "cache:/data/../proc/x",
            "cache://dev/null",
            "/data/../..:/export",
            "/data/../proc/self:/data",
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
            "type=bind,target=/src",
            "src=cache,dst=/data,readonly,ro",
            "src=cache,dst=/data,src=other",
            "src=cache,dst=/data,destination=/other",
            "src=cache,dst=/data,foo=x",
            "src=cache,dst=/data,ro=invalid",
            "src=cache,dst=/data,volume-nocopy=1",
            "type=bind,src=/work,dst=/data,volume-nocopy",
        ] {
            assert!(parse_long(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn a_target_alone_names_a_new_volume() -> Result<()> {
        let mounts = [
            parse("/data")?,
            parse("/data/")?,
            parse_long("dst=/data")?,
            parse_long("type=volume,dst=/data,ro")?,
        ];
        for (index, mount) in mounts.iter().enumerate() {
            assert!(mount.anonymous() && mount.target() == Path::new("/data"));
            assert_eq!(mount.read_only(), index == 3);
            let name = mount.volume_name().unwrap();
            assert!(name.len() == 64 && mounts[..index].iter().all(|m| m.source != name));
        }
        assert!(!parse("cache:/data")?.anonymous());
        Ok(())
    }

    #[test]
    fn paths_are_cleaned_by_name_before_any_check() -> Result<()> {
        for (written, clean) in [
            ("/a/b/../c//d/./", "/a/c/d"),
            ("/../../data", "/data"),
            ("/proc/../srv", "/srv"),
            ("/a b/...", "/a b/..."),
        ] {
            let mount = parse(&format!("{written}:{written}"))?;
            assert_eq!(mount, new(clean, clean, false)?);
            assert_eq!(mount.source(), clean);
            assert_eq!(mount.target(), Path::new(clean));
        }
        Ok(())
    }

    #[test]
    fn resolver_conflicts_are_component_wise() -> Result<()> {
        let own = [parse("/srv/resolv.conf:/etc/resolv.conf")?];
        validate_resolver(&own)?;
        assert!(own_resolver(&own) && !own_resolver(&[parse("a:/etc/resolv")?]));
        for target in ["/etc", "/etc/resolv.conf", "/etc/resolv.conf/data"] {
            assert!(validate_resolver(&[parse(&format!("cache:{target}"))?]).is_err());
        }
        validate_resolver(&[parse("cache:/etc/resolv.conf.d")?, parse("data:/etc/ssl")?])
    }

    #[test]
    fn each_target_is_used_once_and_may_contain_others() -> Result<()> {
        for target in ["/data", "/data/", "/x/../data"] {
            let mounts = [parse("first:/data")?, parse(&format!("second:{target}"))?];
            assert!(validate(&mounts).is_err(), "{target}");
        }
        validate(&[parse("first:/data/folder")?, parse("second:/data")?])?;
        validate(&[parse("first:/data")?, parse("second:/database")?])?;
        let lots = (0..65)
            .map(|i| parse(&format!("vol{i}:/dest{i}")))
            .collect::<Result<Vec<_>>>()?;
        assert!(validate(&lots).is_err());
        Ok(())
    }
}
