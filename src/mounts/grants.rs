//! Directories that the owner of a store lets Docker clients mount. A socket
//! client cannot change them: only the command line writes this file.
use super::{bind_source, new, overlap, Mount};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const FILE: &str = "binds.json";
const LIMIT: usize = 256;
const MAX_SIZE: u64 = 2 << 20;
const USAGE: &str = "usage: bolt bind allow [--ro] DIR | bolt bind ls | bolt bind rm DIR";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    path: PathBuf,
    read_only: bool,
}

impl Grant {
    /// Whether this grant permits the mount. Symlinks need no thought here,
    /// because a bind source never contains one.
    pub(crate) fn permits(&self, mount: &Mount) -> bool {
        Path::new(mount.source()).starts_with(&self.path) && (mount.read_only() || !self.read_only)
    }
}

pub(crate) fn read(store: &Path) -> Result<Vec<Grant>> {
    let path = store.join(FILE);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("opening {path:?}")),
    };
    let found = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let owner = unsafe { libc::geteuid() };
    ensure!(
        found.is_file() && found.uid() == owner && found.mode() & 0o077 == 0,
        "{path:?} must be a file that only you can access"
    );
    let mut text = Vec::new();
    file.take(MAX_SIZE).read_to_end(&mut text)?;
    serde_json::from_slice(&text).with_context(|| format!("reading {path:?}"))
}

/// Change the list while no other command does.
fn update(store: &Path, change: impl FnOnce(&mut Vec<Grant>) -> Result<()>) -> Result<()> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(store.join("binds.lock"))?;
    // SAFETY: the lock ends with this open file.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
    let mut grants = read(store)?;
    change(&mut grants)?;
    let staged = store.join("binds.new");
    match fs::remove_file(&staged) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        result => result?,
    }
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)?;
    file.write_all(&serde_json::to_vec(&grants)?)?;
    file.sync_all()?;
    fs::rename(&staged, store.join(FILE))?;
    Ok(())
}

fn allow(store: &Path, directory: &Path, read_only: bool) -> Result<PathBuf> {
    let path = directory
        .canonicalize()
        .with_context(|| format!("opening {directory:?}"))?;
    let name = path.to_str().context("expected a UTF-8 directory")?;
    new(name, "/share", read_only)?;
    fs::create_dir_all(store)?;
    let store = store.canonicalize()?;
    ensure!(
        !overlap(&path, &store),
        "{path:?} contains, or is part of, the Bolt store {store:?}. Choose a directory beside it."
    );
    bind_source(&path, &store)?;
    update(&store, |grants| {
        grants.retain(|grant| grant.path != path);
        ensure!(grants.len() < LIMIT, "at most {LIMIT} directories");
        grants.push(Grant {
            path: path.clone(),
            read_only,
        });
        Ok(())
    })?;
    Ok(path)
}

fn remove(store: &Path, directory: &Path) -> Result<()> {
    // The directory itself can be gone already.
    let path = match directory.canonicalize() {
        Ok(path) => path,
        Err(_) => std::path::absolute(directory)?,
    };
    update(store, |grants| {
        let before = grants.len();
        grants.retain(|grant| grant.path != path);
        ensure!(grants.len() < before, "{path:?} is not allowed");
        Ok(())
    })
}

pub(crate) fn execute(store: &Path, args: Vec<OsString>) -> Result<()> {
    let args: Vec<&Path> = args.iter().map(Path::new).collect();
    let names: Vec<&str> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    match names.as_slice() {
        ["allow", "--ro", _] => {
            let path = allow(store, args[2], true)?;
            println!("{} (read-only)", path.display());
        }
        ["allow", option, ..] if option.starts_with('-') => anyhow::bail!(USAGE),
        ["allow", _] => println!("{}", allow(store, args[1], false)?.display()),
        ["ls"] => {
            for grant in read(store)? {
                let mode = if grant.read_only { "ro" } else { "rw" };
                println!("{mode} {}", grant.path.display());
            }
        }
        ["rm", _] => remove(store, args[1])?,
        _ => anyhow::bail!(USAGE),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Directory(PathBuf);

    impl Directory {
        fn new(name: &str) -> Result<Self> {
            let path = std::env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("store"))?;
            fs::create_dir_all(path.join("work/inner"))?;
            Ok(Self(path.canonicalize()?))
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_grant_covers_its_directory_and_nothing_beside_it() -> Result<()> {
        let dir = Directory::new("grants")?;
        let (store, work) = (dir.0.join("store"), dir.0.join("work"));
        assert_eq!(read(&store)?, []);
        symlink("work", dir.0.join("link"))?;
        assert_eq!(allow(&store, &dir.0.join("link"), true)?, work);
        let grant = &read(&store)?[0];
        let mount = |suffix: &str, read_only| {
            new(&format!("{}{suffix}", work.display()), "/data", read_only).unwrap()
        };
        assert!(grant.permits(&mount("", true)));
        assert!(grant.permits(&mount("/inner", true)));
        assert!(!grant.permits(&mount("", false)));
        assert!(!grant.permits(&mount("-other", true)));
        // One file does not open its directory.
        let file = work.join("file");
        fs::write(&file, "")?;
        allow(&store, &file, false)?;
        let only = &read(&store)?[1];
        assert!(only.permits(&mount("/file", false)));
        assert!(!only.permits(&mount("", true)) && !only.permits(&mount("/file2", true)));
        remove(&store, &file)?;
        // A second grant for the same directory replaces the first.
        allow(&store, &work, false)?;
        let grants = read(&store)?;
        assert_eq!(grants.len(), 1);
        assert!(grants[0].permits(&mount("", false)));
        fs::remove_dir_all(&work)?;
        remove(&store, &work)?;
        assert_eq!(read(&store)?, []);
        assert!(remove(&store, &work).is_err());
        Ok(())
    }

    #[test]
    fn the_store_and_directories_around_it_are_refused() -> Result<()> {
        let dir = Directory::new("grants-store")?;
        let store = dir.0.join("store");
        fs::create_dir(store.join("run"))?;
        symlink("../store/run", dir.0.join("work/run"))?;
        for path in ["", "store", "store/run", "work/run"] {
            assert!(allow(&store, &dir.0.join(path), true).is_err(), "{path}");
        }
        assert!(allow(&store, &dir.0.join("missing"), true).is_err());
        assert_eq!(read(&store)?, []);
        Ok(())
    }

    #[test]
    fn a_list_that_others_can_change_is_not_trusted() -> Result<()> {
        let dir = Directory::new("grants-mode")?;
        let store = dir.0.join("store");
        allow(&store, &dir.0.join("work"), false)?;
        let file = store.join(FILE);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o620))?;
        assert!(read(&store).is_err());
        fs::rename(&file, store.join("elsewhere"))?;
        symlink("elsewhere", &file)?;
        assert!(read(&store).is_err());
        Ok(())
    }
}
