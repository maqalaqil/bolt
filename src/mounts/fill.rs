//! An empty volume starts with the files that the image has at its target,
//! as in Docker. The copy is prepared in a directory inside the volume and
//! moved into place when complete, so an interrupted one is never mistaken
//! for data.
use super::copy::{self, Copier};
use anyhow::{Context, Result};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};

const STAGING: &str = ".bolt-copy-in-progress";
// The same tree, before and after its last file was written.
const PARTIAL: &str = "partial";
const COMPLETE: &str = "complete";

/// Fill `volume` from `source`, the image's directory at the target.
pub(super) fn populate(volume: &File, source: Option<&File>) -> Result<()> {
    loop {
        let (staging, data) = contents(volume)?;
        if data && !staging {
            return Ok(());
        }
        let source = source.map(copy::reopen).transpose()?;
        if !staging {
            let Some(source) = &source else {
                return Ok(());
            };
            if copy::entries(source)?.next().is_none() {
                return copy::attributes(source, &copy::reopen(volume)?);
            }
        }
        // Wait for another container that fills the same volume, then look
        // again, because it normally leaves nothing to do.
        if let Some(staging) = claim(volume)? {
            return fill(volume, &staging, source.as_ref());
        }
    }
}

/// Whether a copy was started, and whether there is anything else.
fn contents(volume: &File) -> Result<(bool, bool)> {
    let (mut staging, mut data) = (false, false);
    for entry in copy::entries(volume)? {
        let entry = entry?;
        if entry.file_name() == STAGING && entry.file_type()?.is_dir() {
            staging = true;
        } else {
            data = true;
        }
    }
    Ok((staging, data))
}

fn claim(volume: &File) -> Result<Option<File>> {
    let staging = copy::directory(volume, OsStr::new(STAGING))?;
    // SAFETY: the lock stays with this open file description until close.
    copy::check(unsafe { libc::flock(staging.as_raw_fd(), libc::LOCK_EX) })?;
    let current = super::attach::open_child(volume, OsStr::new(STAGING), libc::O_PATH);
    let id = |file: &File| file.metadata().map(|info| (info.dev(), info.ino()));
    let held = id(&staging)?;
    Ok(current
        .is_ok_and(|file| id(&file).is_ok_and(|now| now == held))
        .then_some(staging))
}

fn fill(volume: &File, staging: &File, source: Option<&File>) -> Result<()> {
    let complete = || super::attach::open_child(staging, OsStr::new(COMPLETE), copy::DIRECTORY);
    if complete().is_err() {
        let (_, data) = contents(volume)?;
        clear(staging)?;
        // A container that started before the interruption may have written
        // files. They win over a copy that nobody has seen.
        let Some(source) = source.filter(|_| !data) else {
            return remove(volume, staging);
        };
        let tree = copy::directory(staging, OsStr::new(PARTIAL))?;
        if let Err(error) = Copier::run(source, tree) {
            let _ = clear(staging).and_then(|()| remove(volume, staging));
            return Err(error).context("filling the volume from the image");
        }
        copy::rename(staging, OsStr::new(PARTIAL), staging, OsStr::new(COMPLETE))?;
    }
    let tree = complete()?;
    for entry in copy::entries(&tree)?.collect::<io::Result<Vec<_>>>()? {
        let name = entry.file_name();
        match copy::rename(&tree, &name, volume, &name) {
            // Another container was faster. Keep its file.
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) => {}
            result => result.with_context(|| format!("filling the volume with {name:?}"))?,
        }
    }
    clear(staging)?;
    remove(volume, staging)?;
    match source {
        Some(source) => copy::attributes(source, &copy::reopen(volume)?),
        None => Ok(()),
    }
}

fn clear(staging: &File) -> Result<()> {
    for entry in copy::entries(staging)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            // This never follows a symlink, even one put there meanwhile.
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn remove(volume: &File, _claimed: &File) -> Result<()> {
    let name = copy::name(OsStr::new(STAGING))?;
    // SAFETY: a pinned directory and a single terminated name.
    copy::check(unsafe { libc::unlinkat(volume.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) })
        .context("removing the copy directory")
}
