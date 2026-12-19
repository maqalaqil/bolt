//! Copies named volumes of another engine. Its API has no call that reads a
//! volume, so Bolt creates a container that never runs, reads the files
//! through it and removes it again.
use super::{
    select::{archive_of, helper, user},
    source::Source,
};
use crate::runtime::identity;
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{chown, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};
use tar::EntryType;

pub(super) fn copy(store: &Path, source: &mut Source, name: &str) -> Result<()> {
    if let Some(user) = user(&source.json("/containers/json")?, name) {
        bail!("container {user} is using it. Stop that container first");
    }
    let body = helper(&source.json("/images/json")?, name)?;
    let helper = source.create(&body)?;
    let result = source
        .stream(&archive_of(&helper))
        .and_then(|archive| receive(store, name, archive));
    let removed = source.remove(&helper);
    result?;
    removed.with_context(|| format!("removing the helper container {helper}"))
}

/// Create the volume and fill it. A copy that fails leaves no volume.
pub(super) fn receive(store: &Path, name: &str, archive: impl Read) -> Result<()> {
    volume(store, "create", name)?;
    let path = store.join("volumes").join(name);
    // The lock keeps containers away from a half filled volume.
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&path)?;
    // SAFETY: the lock stays with this open file description until close.
    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    ensure!(locked == 0, "volume {name} is busy");
    let mut archive = archive;
    // The rest of the stream (padding after the end of the archive) is read
    // too: the caller may answer on the same connection.
    let result = in_child(store, || {
        unpack(&path, &mut archive)?;
        io::copy(&mut archive, &mut io::sink())?;
        Ok(())
    });
    if result.is_err() {
        in_child(store, || clear(&path))?;
        drop(lock);
        volume(store, "rm", name)?;
    }
    result
}

fn volume(store: &Path, action: &str, name: &str) -> Result<()> {
    let out = Command::new("/proc/self/exe")
        .args(["volume", action, name])
        .env("BOLT_HOME", store)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        bail!("{}", text.trim().trim_start_matches("bolt: "));
    }
    Ok(())
}

/// Files of container users need the mapped user namespace.
fn in_child(store: &Path, work: impl FnOnce() -> Result<()>) -> Result<()> {
    // SAFETY: the client is single threaded and the child never returns.
    let pid = unsafe { libc::fork() };
    ensure!(pid >= 0, io::Error::last_os_error());
    if pid == 0 {
        let result = identity::enter(store).and_then(|()| work());
        if let Err(e) = &result {
            eprintln!("bolt: {e:#}");
        }
        // SAFETY: end the child without running the parent's destructors.
        unsafe { libc::_exit(i32::from(result.is_err())) }
    }
    let mut status = 0;
    // SAFETY: wait only for the child forked above.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    ensure!(status == 0, "the volume was not copied");
    Ok(())
}

fn clear(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn unpack(path: &Path, archive: &mut impl Read) -> Result<()> {
    let mut archive = tar::Archive::new(archive);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    archive.set_unpack_xattrs(true);
    let mut directories = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.into_owned();
        match entry.header().entry_type() {
            // Their times and modes are set last, after their contents.
            EntryType::Directory => directories.push(entry),
            EntryType::Char | EntryType::Block | EntryType::Fifo => {
                eprintln!("bolt: skipped the special file {}", name.display());
            }
            _ => {
                let inside = entry
                    .unpack_in(path)
                    .with_context(|| format!("writing {}", name.display()))?;
                ensure!(inside, "{} leaves the volume", name.display());
            }
        }
    }
    for mut entry in directories.into_iter().rev() {
        let name = entry.path()?.into_owned();
        if name.components().all(|part| part == Component::CurDir) {
            // Databases check the owner and mode of their directory. This is
            // the first entry, so nothing changes its time afterwards.
            let header = entry.header();
            chown(path, Some(header.uid()? as u32), Some(header.gid()? as u32))?;
            let root = File::open(path)?;
            root.set_permissions(fs::Permissions::from_mode(header.mode()?))?;
            root.set_modified(UNIX_EPOCH + Duration::from_secs(header.mtime()?))?;
            continue;
        }
        let inside = entry.unpack_in(path)?;
        ensure!(inside, "{} leaves the volume", name.display());
    }
    Ok(())
}
