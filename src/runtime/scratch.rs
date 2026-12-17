//! A container's writable layer normally lives in memory. OverlayFS records
//! replaced directories in extended attributes, which tmpfs can only store
//! since Linux 6.6. Earlier kernels need a directory on disk instead, or
//! removing a directory of the image fails with an I/O error.
use super::check;
use anyhow::{Context, Result};
use std::{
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
};

/// Held by every process handle and retained root that uses the directory.
/// The lock tells later launches that an interrupted one left it behind.
pub(crate) struct Directory {
    path: PathBuf,
    _lock: File,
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

    pub(crate) fn create(parent: &Path) -> Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        match DirBuilder::new().mode(0o700).create(parent) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => sweep(parent)?,
        }
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{}-{number}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
            // A concurrent launch can take the new directory for an abandoned
            // one until it is locked.
            let Some(lock) = claim(&path)? else {
                continue;
            };
            let directory = Self { path, _lock: lock };
            for name in ["upper", "work"] {
                fs::create_dir(directory.path.join(name))?;
            }
            // It becomes the container's root directory, which every user has to
            // enter. The API server creates files without access for others.
            let upper = directory.path.join("upper");
            fs::set_permissions(upper, fs::Permissions::from_mode(0o755))?;
            return Ok(directory);
        }
    }

    #[allow(dead_code)] // For the build engine.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Launches work inside the store, where no path needs any quoting.
    pub(super) fn relative(&self) -> Option<&str> {
        let store = self.path.parent()?.parent()?;
        self.path.strip_prefix(store).ok()?.to_str()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = remove(&self.path) {
            eprintln!("bolt: removing {:?}: {error}", self.path);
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
fn remove(path: &Path) -> io::Result<()> {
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
