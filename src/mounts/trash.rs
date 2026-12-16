//! Delete volumes that contain data. A removed volume first moves out of the
//! way in one step, so its name is free at once and no interruption can leave
//! half of it behind under that name. Deleting the files can take long.
use super::{attach::open_child, private_dir};
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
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

/// Delete retired volumes and return the size of their files. One that cannot
/// be deleted does not keep the others.
pub(crate) fn purge(store: &Path, items: &[String]) -> Result<u64> {
    let _lock = lock(store, libc::LOCK_SH)?;
    let items: Vec<_> = items.iter().map(OsStr::new).collect();
    delete(store, &items)
}

/// Delete what an earlier attempt left, unless one is still at work.
fn retry(store: &Path, items: &[&OsStr]) -> Result<()> {
    let _lock = lock(store, libc::LOCK_EX | libc::LOCK_NB)?
        .context("another process is deleting removed volumes")?;
    delete(store, items).map(drop)
}

fn delete(store: &Path, items: &[&OsStr]) -> Result<u64> {
    let trash = store.join(DIRECTORY);
    let (mut total, mut failed) = (0, 0);
    for item in items {
        ensure!(
            Path::new(item).file_name() == Some(*item),
            "invalid name of a removed volume"
        );
        let path = trash.join(item);
        match size(&path) {
            Ok(size) => total += size,
            // The size is only a report and must not keep the files alive.
            Err(error) => eprintln!("bolt: measuring the removed volume {path:?}: {error:#}"),
        }
        if let Err(error) = remove(&path) {
            eprintln!("bolt: deleting the removed volume {path:?}: {error:#}");
            failed += 1;
        }
    }
    ensure!(
        failed == 0,
        "could not delete the files of {failed} removed volumes, a running `bolt serve` tries again"
    );
    Ok(total)
}

/// Some of the volumes whose files still exist.
pub(crate) fn pending(store: &Path) -> Vec<OsString> {
    // Far below the limit for the arguments of a process.
    const BATCH: usize = 1000;
    fs::read_dir(store.join(DIRECTORY)).map_or_else(
        |_| Vec::new(),
        |entries| {
            let names = entries.filter_map(|entry| Some(entry.ok()?.file_name()));
            names.take(BATCH).collect()
        },
    )
}

fn size(path: &Path) -> Result<u64> {
    let (parent, name) = path.parent().zip(path.file_name()).context("no parent")?;
    match open_child(&File::open(parent)?, name, libc::O_PATH | libc::O_DIRECTORY) {
        Err(e) if super::missing(&e) => Ok(0),
        directory => count(&directory?, &mut HashSet::new()),
    }
}

/// Count each file once, however many names it has. A container can nest
/// directories deeper than any path can name, so go through handles.
fn count(directory: &File, seen: &mut HashSet<(u64, u64)>) -> Result<u64> {
    let mut total = 0;
    for entry in read_dir(&handle(directory))? {
        let entry = entry?;
        let info = entry.path().symlink_metadata()?;
        if info.is_dir() {
            let flags = libc::O_PATH | libc::O_DIRECTORY;
            total += count(&open_child(directory, &entry.file_name(), flags)?, seen)?;
        } else if info.nlink() < 2 || seen.insert((info.dev(), info.ino())) {
            total += info.len();
        }
    }
    Ok(total)
}

fn handle(directory: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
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
    let path = handle(&directory);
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

/// Argument of [`run`] for names that an earlier attempt left.
pub(crate) const RETRY: &str = "--retry";

/// Private exec entry point of the API server.
pub(crate) fn run(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let (again, items) = match args.split_first() {
        Some((first, rest)) if first == RETRY => (true, rest),
        _ => (false, &args[..]),
    };
    let items: Vec<_> = items.iter().map(OsString::as_os_str).collect();
    if again {
        retry(store, &items)?;
    } else {
        let _lock = lock(store, libc::LOCK_SH)?;
        let size = delete(store, &items)?;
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
        // The size counts files that no path can name.
        assert_eq!(purge(&store, &[item])?, 4);
        assert!(pending(&store).is_empty());
        fs::remove_dir_all(&store)?;
        Ok(())
    }

    #[test]
    fn one_failure_does_not_keep_the_other_volumes() -> Result<()> {
        let store = std::env::temp_dir().join(format!("bolt-trash-two-{}", std::process::id()));
        private_dir(&store, true)?;
        let trash = store.join(DIRECTORY);
        private_dir(&trash, true)?;
        fs::write(trash.join("broken"), "not a directory")?;
        private_dir(&trash.join("good"), true)?;
        fs::write(trash.join("good/file"), "data")?;
        assert!(purge(&store, &["broken".into(), "good".into()]).is_err());
        assert_eq!(pending(&store), ["broken"]);
        assert!(purge(&store, &["../volumes".into()]).is_err());
        fs::remove_dir_all(&store)?;
        Ok(())
    }
}
