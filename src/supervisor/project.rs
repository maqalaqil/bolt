//! Compose projects are found by name. Earlier versions found them by the
//! path of the Compose file, and one of those may still be running.
use super::{connect, Endpoint};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};

/// The Compose file that started a project, next to its control socket.
pub(super) const OWNER: &str = "source";

/// The supervisor's directory name and, for Compose, the file it runs.
#[derive(Clone, Copy)]
pub struct Key<'a> {
    pub name: &'a str,
    pub file: Option<&'a Path>,
    /// The project uses volumes named after the path of its file.
    pub old_volumes: bool,
}

/// Compose project names are lowercase and contain no separators or dots.
pub fn project_key(name: &str) -> String {
    format!("compose-{name}")
}

/// The key and volume prefix of versions that used the path of the file.
pub fn path_key(file: &Path) -> String {
    format!(
        "compose-{:.20}",
        format!("{:x}", Sha256::digest(file.as_os_str().as_bytes()))
    )
}

fn running(base: &Path, key: &str) -> Result<bool> {
    let Err(e) = connect(base, key) else {
        return Ok(true);
    };
    match e.downcast_ref::<io::Error>().map(io::Error::kind) {
        Some(io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Ok(false),
        _ => Err(e),
    }
}

/// The file of a project that runs under this key, unless it is `file`.
fn other_owner(base: &Path, key: &str, file: &Path) -> Result<Option<PathBuf>> {
    let mut owner = Vec::new();
    match File::open(base.join("services").join(key).join(OWNER)) {
        Ok(record) => record.take(8192).read_to_end(&mut owner)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("reading the project's Compose file name"),
    };
    let owner = PathBuf::from(OsStr::from_bytes(&owner));
    Ok((owner != file).then_some(owner))
}

/// The key of the running project that a command such as `down` means. Only
/// an explicit `-p` may select a project that another file started.
pub fn select(base: &Path, name: &str, file: &Path, explicit: bool) -> Result<Option<String>> {
    let key = project_key(name);
    if running(base, &key)? {
        if let Some(owner) = other_owner(base, &key, file)?.filter(|_| !explicit) {
            bail!(
                "project {name:?} was started from {}. Use -p {name} to control that project, or give this one another name",
                owner.display()
            );
        }
        return Ok(Some(key));
    }
    let old = path_key(file);
    if running(base, &old)? {
        ensure!(
            !explicit,
            "an earlier version of Bolt started the project of this file, without a name. Run the command without -p"
        );
        return Ok(Some(old));
    }
    Ok(None)
}

/// Refuse a second copy of a running project. Keep the result until the
/// supervisor starts, so that an earlier version cannot start one either.
pub fn vacant(base: &Path, name: &str, file: &Path, old_volumes: bool) -> Result<Option<File>> {
    let key = project_key(name);
    if running(base, &key)? {
        match other_owner(base, &key, file)? {
            Some(owner) => bail!(
                "project {name:?} is already running from {}. Give this project another name with -p NAME, or stop the other one with bolt compose -p {name} down",
                owner.display()
            ),
            None => bail!("project is already running"),
        }
    }
    old_lease(base, file, old_volumes)
}

/// Earlier versions lock this directory while they run the file. A project
/// that uses their volumes does the same.
fn old_lease(base: &Path, file: &Path, old_volumes: bool) -> Result<Option<File>> {
    let key = path_key(file);
    ensure!(
        !running(base, &key)?,
        "an earlier version of Bolt still runs this project. Stop it with bolt compose down, then try again"
    );
    if !old_volumes {
        return Ok(None);
    }
    let dir = Endpoint::open(base, &key, true)?.dir;
    // SAFETY: the descriptor stays open for the whole call.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(dir));
    }
    let error = io::Error::last_os_error();
    ensure!(
        error.kind() == io::ErrorKind::WouldBlock,
        "locking the project of an earlier version: {error}"
    );
    bail!("another project from this Compose file uses the same volumes. Stop it first")
}

impl Key<'_> {
    /// Record the owner. The caller holds the lock of `endpoint`.
    pub(super) fn claim(&self, base: &Path, endpoint: &Endpoint) -> Result<Option<File>> {
        let Some(file) = self.file else {
            return Ok(None);
        };
        let lease = old_lease(base, file, self.old_volumes)?;
        let dir = PathBuf::from(format!("/proc/self/fd/{}", endpoint.dir.as_raw_fd()));
        let draft = dir.join(format!("{OWNER}.new"));
        fs::write(&draft, file.as_os_str().as_bytes())?;
        fs::rename(&draft, dir.join(OWNER))?;
        Ok(lease)
    }
}
