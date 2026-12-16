//! Delete volumes that contain data. A removed volume first moves out of the
//! way in one step, so its name is free at once and no interruption can leave
//! half of it behind under that name. Deleting the files can take long.
use super::{attach::open_child, private_dir};
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{self, ErrorKind, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const DIRECTORY: &str = "volume-trash";

/// Move a volume to the trash and return its name there. The caller holds
/// the volume's exclusive lease.
pub(super) fn retire(store: &Path, name: &str) -> Result<String> {
    let trash = store.join(DIRECTORY);
    private_dir(&trash, true)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let item = format!("{name}.{}.{}", std::process::id(), now.as_nanos());
    let (from, to) = (store.join("volumes").join(name), trash.join(&item));
    match fs::rename(&from, &to) {
        // Moving a directory changes its `..` entry and so needs access.
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            fs::set_permissions(&from, Permissions::from_mode(0o700))?;
            fs::rename(&from, &to)?;
        }
        result => result?,
    }
    Ok(item)
}

fn lock(store: &Path, mode: i32) -> Result<Option<File>> {
    let trash = store.join(DIRECTORY);
    match private_dir(&trash, false) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let file = File::open(&trash)?;
    // SAFETY: the lock stays with this open file description until close.
    if unsafe { libc::flock(file.as_raw_fd(), mode) } < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            ErrorKind::WouldBlock => Ok(None),
            _ => Err(error.into()),
        };
    }
    Ok(Some(file))
}

/// Delete retired volumes and return the size of their files.
pub(crate) fn purge(store: &Path, items: &[String]) -> Result<u64> {
    let _lock = lock(store, libc::LOCK_SH)?;
    let mut total = 0;
    for item in items {
        super::validate_name(&item[..item.len().min(128)])?;
        let path = store.join(DIRECTORY).join(item);
        // A container can nest directories deeper than any path can name.
        // The size is only a report and must not keep the files alive.
        total += size(&path, &mut HashSet::new()).unwrap_or_default();
        remove(&path).with_context(|| format!("deleting the files of {item:?}"))?;
    }
    Ok(total)
}

/// Delete what an interrupted removal left, unless one is still at work.
pub(crate) fn sweep(store: &Path) -> Result<()> {
    let Some(_lock) = lock(store, libc::LOCK_EX | libc::LOCK_NB)? else {
        return Ok(());
    };
    for entry in fs::read_dir(store.join(DIRECTORY))? {
        remove(&entry?.path())?;
    }
    Ok(())
}

pub(crate) fn is_empty(store: &Path) -> bool {
    fs::read_dir(store.join(DIRECTORY)).map_or(true, |mut entries| entries.next().is_none())
}

/// Count each file once, however many names it has.
fn size(path: &Path, seen: &mut HashSet<(u64, u64)>) -> Result<u64> {
    let mut total = 0;
    for entry in read_dir(path)? {
        let entry = entry?;
        let info = entry.path().symlink_metadata()?;
        if info.is_dir() {
            total += size(&entry.path(), seen)?;
        } else if info.nlink() < 2 || seen.insert((info.dev(), info.ino())) {
            total += info.len();
        }
    }
    Ok(total)
}

/// Containers can leave directories that even their owner may not enter.
fn read_dir(path: &Path) -> io::Result<fs::ReadDir> {
    match fs::read_dir(path) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
            fs::read_dir(path)
        }
        result => result,
    }
}

/// Make every directory accessible. Each one is named through a handle of its
/// parent, because the whole path can be too long.
fn unlock(parent: &File, name: &OsStr) -> Result<()> {
    let directory = open_child(parent, name, libc::O_PATH | libc::O_DIRECTORY)?;
    let path = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    fs::set_permissions(&path, Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            unlock(&directory, &entry.file_name())?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let absent = |result: io::Result<()>| match result {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    };
    match absent(fs::remove_dir_all(path)) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            let (parent, name) = path.parent().zip(path.file_name()).context("no parent")?;
            unlock(&File::open(parent)?, name)?;
            Ok(absent(fs::remove_dir_all(path))?)
        }
        result => Ok(result?),
    }
}

/// Private exec entry point of the API server. Without items, clean up after
/// an earlier interruption.
pub(crate) fn run(store: &Path, args: Vec<std::ffi::OsString>) -> Result<i32> {
    let items = args
        .into_iter()
        .map(|item| item.into_string().ok().context("invalid volume name"))
        .collect::<Result<Vec<_>>>()?;
    if items.is_empty() {
        sweep(store)?;
    } else {
        let size = purge(store, &items)?;
        // The server may have stopped meanwhile and no longer listen.
        let _ = writeln!(io::stdout(), "{size}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn very_deep_and_locked_directories_are_deleted() -> Result<()> {
        let store = std::env::temp_dir().join(format!("bolt-trash-{}", std::process::id()));
        private_dir(&store, true)?;
        private_dir(&store.join("volumes"), true)?;
        let volume = store.join("volumes/deep");
        private_dir(&volume, true)?;
        // Every step is relative, so the whole path can exceed 4096 bytes.
        let path = format!("/{}", "d".repeat(200)).repeat(30);
        let deepest = super::super::attach::walk(File::open(&volume)?, Path::new(&path), true)?;
        let deepest = PathBuf::from(format!("/proc/self/fd/{}", deepest.as_raw_fd()));
        fs::write(deepest.join("file"), "data")?;
        fs::set_permissions(&deepest, Permissions::from_mode(0o0))?;
        let item = retire(&store, "deep")?;
        purge(&store, &[item])?;
        assert!(is_empty(&store));
        fs::remove_dir_all(&store)?;
        Ok(())
    }
}
