//! Directories of `RUN --mount=type=cache`. They stay between builds. A lock
//! on the directory decides who can use one, and shows which are in use.
use super::{beneath::check, mount::Sharing};
use anyhow::{Context, Result};
use std::{
    fs::{self, DirBuilder, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
        },
    },
    path::{Path, PathBuf},
};

/// A cache that this step may use until the value is dropped.
pub struct Cache {
    pub data: PathBuf,
    _lock: File,
}

fn lock(path: &Path, mode: i32) -> Result<Option<File>> {
    loop {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error.into()),
            _ => {}
        }
        let file = match File::open(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        // SAFETY: a live descriptor and integer flags.
        match check(unsafe { libc::flock(file.as_raw_fd(), mode) }) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        // It can have been pruned before the lock was ours.
        let held = file.metadata()?;
        if fs::symlink_metadata(path)
            .is_ok_and(|now| (now.dev(), now.ino()) == (held.dev(), held.ino()))
        {
            return Ok(Some(file));
        }
    }
}

impl Cache {
    /// `fill` creates the content of a new cache at the given path.
    pub fn open(
        base: &Path,
        key: &str,
        sharing: Sharing,
        waiting: impl FnOnce(),
        fill: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        let parent = base.join("build/caches");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)?;
        let mut path = parent.join(key);
        let held = match sharing {
            Sharing::Shared => lock(&path, libc::LOCK_SH)?,
            Sharing::Locked => match lock(&path, libc::LOCK_EX | libc::LOCK_NB)? {
                Some(file) => Some(file),
                None => {
                    waiting();
                    lock(&path, libc::LOCK_EX)?
                }
            },
            Sharing::Private => {
                let mut held = None;
                for number in 1.. {
                    held = lock(&path, libc::LOCK_EX | libc::LOCK_NB)?;
                    if held.is_some() {
                        break;
                    }
                    path = parent.join(format!("{key}-{number}"));
                }
                held
            }
        }
        .context("locking a cache mount")?;
        let data = path.join("data");
        if !data.try_exists()? {
            create(&path, &data, fill).context("creating a cache mount")?;
        }
        Ok(Self { data, _lock: held })
    }
}

// Two builds can share a new cache. The first one to finish decides.
fn create(path: &Path, data: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let staged = path.join(format!("new-{}", std::process::id()));
    if staged.try_exists()? {
        fs::remove_dir_all(&staged)?;
    }
    fill(&staged)?;
    let from = std::ffi::CString::new(staged.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(data.as_os_str().as_bytes())?;
    // SAFETY: two live paths and plain integers.
    match check(unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } as i32)
    {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_dir_all(&staged)?;
        }
        result => drop(result?),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_decides_who_waits_and_who_gets_a_copy() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-caches-{}", std::process::id()));
        let open = |sharing, waiting: &dyn Fn()| {
            let fill = |path: &Path| Ok(fs::create_dir(path)?);
            Cache::open(&base, "key", sharing, waiting, fill)
        };
        let never = || panic!("nobody may wait here");
        let first = open(Sharing::Shared, &never)?;
        fs::write(first.data.join("kept"), "")?;
        let second = open(Sharing::Shared, &never)?;
        assert_eq!(first.data, second.data);
        let private = open(Sharing::Private, &never)?;
        assert_ne!(private.data, first.data);
        assert!(!private.data.join("kept").exists());
        drop((second, private));
        // Whoever wants it alone waits for the last user. Processes that other
        // tests start can hold a copy of the lock a moment longer.
        let users = std::cell::Cell::new(Some(first));
        let locked = open(Sharing::Locked, &|| {
            users.take().expect("waiting is reported once");
        })?;
        assert!(users.take().is_none(), "the cache was still in use");
        assert!(locked.data.join("kept").exists());
        Ok(fs::remove_dir_all(base)?)
    }
}
