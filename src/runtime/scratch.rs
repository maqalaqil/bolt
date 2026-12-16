//! A container's writable layer normally lives in memory. OverlayFS records
//! replaced directories in extended attributes, which tmpfs can only store
//! since Linux 6.6. Earlier kernels need a directory on disk instead, or
//! removing a directory of the image fails with an I/O error.
//!
//! API containers that stay after they exit always have a directory. Their
//! server owns it, so that its successor can open the same files again. But
//! it only chooses the name. A busy disk can hold up whoever creates files,
//! so the container's own launcher does that.
use super::check;
use anyhow::{Context, Result};
use std::{
    cell::Cell,
    ffi::CStr,
    fs::{self, DirBuilder, File},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Parent of the writable layers of retained API containers.
const RETAINED: &str = "writable";
/// Creating a folder locks the one around it, and can wait for the disk with
/// that lock. Containers that start together use different ones.
const SHELVES: u32 = 16;

/// Held by every process handle and retained root that uses the directory.
/// The lock tells later launches that an interrupted one left it behind.
pub(crate) struct Directory {
    path: PathBuf,
    // Tells later launches whether an interrupted one left it behind. The
    // API server holds one lock for all retained directories instead.
    lock: Option<File>,
    keep: Cell<bool>,
    /// Whether the files exist for certain. Never replace them by empty ones.
    made: Cell<bool>,
}

/// A writable layer as its launcher sees it, from inside the store.
#[derive(Clone, Copy)]
pub(super) struct Disk<'a> {
    pub(super) path: &'a str,
    pub(super) made: bool,
}

impl Directory {
    /// Return nothing if memory can hold this job's writable layer. An
    /// explicit size limit always selects memory, which alone enforces it.
    pub(super) fn prepare(store: &Path, job: &super::Job) -> Result<Option<Self>> {
        if job.read_only || job.scratch_mb.is_some() || memory_keeps_attributes() {
            return Ok(None);
        }
        Self::create(&store.join("scratch"))
            .context("preparing the writable layer")
            .map(Some)
    }

    /// A directory that only its container record or the server can delete.
    /// Nothing exists yet. The name never repeats, even if another server gets
    /// the same process ID later.
    pub(super) fn retained(store: &Path) -> Self {
        static STARTED: OnceLock<u128> = OnceLock::new();
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let started = STARTED.get_or_init(|| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            now.map_or(0, |time| time.as_nanos())
        });
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{started}-{}-{number}", std::process::id());
        Self {
            path: shelf(store, number).join(name),
            lock: None,
            keep: Cell::new(false),
            made: Cell::new(false),
        }
    }

    /// Open the directory of a container that an earlier server created.
    pub(super) fn reopen(store: &Path, name: &str) -> Result<Self> {
        let valid = name.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        let number = name.rsplit('-').next().and_then(|n| n.parse().ok());
        let number = number.filter(|_| valid);
        let path = shelf(store, number.context("invalid writable layer name")?).join(name);
        for part in ["upper", "work"] {
            anyhow::ensure!(
                fs::symlink_metadata(path.join(part))
                    .context("the container's files are missing")?
                    .is_dir(),
                "invalid writable layer"
            );
        }
        Ok(Self {
            path,
            lock: None,
            keep: Cell::new(true),
            made: Cell::new(true),
        })
    }

    /// Let the files outlive the last user of this handle.
    pub(super) fn keep(&self) {
        self.keep.set(true);
    }

    /// The launcher has mounted the files.
    pub(super) fn confirm(&self) {
        self.made.set(true);
    }

    pub(super) fn made(&self) -> bool {
        self.made.get()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn name(&self) -> Option<&str> {
        self.path.file_name()?.to_str()
    }

    pub(crate) fn create(parent: &Path) -> Result<Self> {
        match DirBuilder::new().mode(0o700).create(parent) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => sweep(parent)?,
        }
        loop {
            let path = unused(parent)?;
            // A concurrent launch can take the new directory for an abandoned
            // one until it is locked.
            if let Some(lock) = claim(&path)? {
                return Self::fill(path, Some(lock));
            }
        }
    }

    fn fill(path: PathBuf, lock: Option<File>) -> Result<Self> {
        let directory = Self {
            path,
            lock,
            keep: Cell::new(false),
            made: Cell::new(true),
        };
        for name in ["upper", "work"] {
            fs::create_dir(directory.path.join(name))?;
        }
        // It becomes the container's root directory, which every user has to
        // enter. The API server creates files without access for others.
        let upper = directory.path.join("upper");
        fs::set_permissions(upper, fs::Permissions::from_mode(0o755))?;
        Ok(directory)
    }

    /// Launches work inside the store, where no path needs any quoting.
    pub(super) fn relative(&self) -> Option<Disk<'_>> {
        let depth = if self.lock.is_some() { 2 } else { 3 };
        let store = self.path.ancestors().nth(depth)?;
        Some(Disk {
            path: self.path.strip_prefix(store).ok()?.to_str()?,
            made: self.made.get(),
        })
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if self.keep.get() {
            return;
        }
        if let Err(error) = remove(&self.path) {
            eprintln!("bolt: removing {:?}: {error}", self.path);
        }
    }
}

fn shelf(store: &Path, number: u32) -> PathBuf {
    store.join(RETAINED).join((number % SHELVES).to_string())
}

/// Prepare the folders around those of retained containers.
pub(crate) fn prepare_shelves(store: &Path) -> io::Result<()> {
    let create = |path: &Path| DirBuilder::new().mode(0o700).recursive(true).create(path);
    let parent = store.join(RETAINED);
    create(&parent)?;
    spread(&File::open(&parent)?);
    (0..SHELVES).try_for_each(|number| create(&shelf(store, number)))
}

/// Ext4 places folders next to each other, where they share blocks that only
/// one transaction at a time can change. Ask it to spread these, as it does at
/// the top of the filesystem. Other filesystems do not need or know this.
fn spread(directory: &File) {
    const GET_FLAGS: u32 = 0x8008_6601;
    const SET_FLAGS: u32 = 0x4008_6602;
    const TOP_DIRECTORY: libc::c_int = 0x0002_0000;
    let mut flags: libc::c_int = 0;
    // SAFETY: a live descriptor. Both requests use this integer only.
    unsafe {
        if libc::ioctl(directory.as_raw_fd(), GET_FLAGS as _, &mut flags) == 0 {
            flags |= TOP_DIRECTORY;
            libc::ioctl(directory.as_raw_fd(), SET_FLAGS as _, &flags);
        }
    }
}

/// The folders of all retained containers.
pub(crate) fn retained(store: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for number in 0..SHELVES {
        let entries = match fs::read_dir(shelf(store, number)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            found.push(entry?.path());
        }
    }
    Ok(found)
}

pub(crate) fn is_retained(path: &Path) -> bool {
    let parent = path.ancestors().nth(2).and_then(Path::file_name);
    parent == Some(RETAINED.as_ref())
}

/// Create the files of a container that has never run. An earlier launch can
/// have failed on the way, before anything ran.
pub(super) fn make(layer: &str, mode: u32) -> io::Result<()> {
    let layer = Path::new(layer);
    let create = |path: &Path| match DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    };
    create(layer)?;
    create(&layer.join("upper"))?;
    create(&layer.join("work"))?;
    fs::set_permissions(layer.join("upper"), fs::Permissions::from_mode(mode))
}

/// Create a directory under a name that no other container of the store has.
fn unused(parent: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{}-{number}", std::process::id()));
        match DirBuilder::new().mode(0o700).create(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| path),
        }
    }
}

/// Lock a directory, unless another process holds or has removed it.
fn claim(path: &Path) -> Result<Option<File>> {
    let lock = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    // SAFETY: a live descriptor and integer flags.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error.into())
        };
    }
    let current = fs::symlink_metadata(path).is_ok_and(|now| {
        lock.metadata()
            .is_ok_and(|held| (held.dev(), held.ino()) == (now.dev(), now.ino()))
    });
    Ok(current.then_some(lock))
}

fn sweep(parent: &Path) -> Result<()> {
    for entry in fs::read_dir(parent)? {
        let path = entry?.path();
        if let Some(_lock) = claim(&path)? {
            remove(&path).with_context(|| format!("removing abandoned {path:?}"))?;
        }
    }
    Ok(())
}

/// Containers can leave directories that even their owner may not enter.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            unlock(path)?;
            fs::remove_dir_all(path)
        }
        result => result,
    }
}

fn unlock(directory: &Path) -> io::Result<()> {
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            unlock(&entry.path())?;
        }
    }
    Ok(())
}

fn memory_keeps_attributes() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        // SAFETY: uname fills the zeroed structure with terminated strings.
        let release = unsafe {
            let mut name: libc::utsname = std::mem::zeroed();
            if check(libc::uname(&mut name)).is_err() {
                return false;
            }
            CStr::from_ptr(name.release.as_ptr()).to_owned()
        };
        version(&release.to_string_lossy()).is_some_and(|found| found >= (6, 6))
    })
}

fn version(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_versions_are_compared_by_number() {
        for (release, expected) in [
            ("5.15.0-208-generic", Some((5, 15))),
            ("6.6.87.2-microsoft-standard-WSL2", Some((6, 6))),
            ("6.12+deb13-arm64", Some((6, 12))),
            ("unknown", None),
        ] {
            assert_eq!(version(release), expected);
        }
        assert!((6, 12) > (6, 6) && (5, 15) < (6, 6));
    }

    #[test]
    fn directories_disappear_with_their_owner_or_with_the_next_launch() -> Result<()> {
        let parent = std::env::temp_dir().join(format!("bolt-scratch-{}", std::process::id()));
        let first = Directory::create(&parent)?;
        let closed = first.path.join("upper/closed");
        fs::create_dir_all(closed.join("inner"))?;
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o0))?;
        fs::create_dir(parent.join("abandoned"))?;
        let second = Directory::create(&parent)?;
        assert!(first.path.exists() && !parent.join("abandoned").exists());
        drop(first);
        assert_eq!(fs::read_dir(&parent)?.count(), 1);
        drop(second);
        Ok(fs::remove_dir(&parent)?)
    }
}
