//! What a container changed compared to its image, as `docker diff` shows it.
use super::tree::{handle, is_whiteout, names, open_at, read_link};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    ffi::{CString, OsStr},
    fs::{File, Metadata},
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    path::Path,
};

const MODIFIED: u8 = 0;
const ADDED: u8 = 1;
const DELETED: u8 = 2;

/// Empty files and directories that only exist to be mounted over. They
/// belong to Bolt, not to the container.
const MOUNT_POINTS: [&str; 6] = [
    "/dev",
    "/proc",
    "/sys",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/resolv.conf",
];

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Change {
    path: String,
    kind: u8,
}

/// With `upper`, the files are only what changed, in the form that OverlayFS
/// stores it. Otherwise every file of the container is compared.
pub(super) fn changes(image: &File, files: &File, upper: bool) -> Result<Vec<Change>> {
    let mut found = Found {
        changes: Vec::new(),
        device: (!upper)
            .then(|| files.metadata().map(|m| m.dev()))
            .transpose()?,
    };
    found.directory(Some(image), files, Path::new("/"), !upper)?;
    found.changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found.changes)
}

struct Found {
    changes: Vec<Change>,
    /// Directories of other filesystems are mounts, such as /proc.
    device: Option<u64>,
}

impl Found {
    fn report(&mut self, path: &Path, kind: u8) {
        self.changes.push(Change {
            path: path.to_string_lossy().into_owned(),
            kind,
        });
    }

    /// Compare the entries of a directory. If it is `complete`, files of the
    /// image that it does not list are gone.
    fn directory(
        &mut self,
        image: Option<&File>,
        files: &File,
        path: &Path,
        complete: bool,
    ) -> Result<()> {
        let present = names(files).with_context(|| format!("reading {path:?}"))?;
        for name in &present {
            // A running container can remove files at any time.
            let Some(now) = open(files, name)? else {
                continue;
            };
            let old = image.map(|image| open(image, name)).transpose()?.flatten();
            self.entry(old.as_ref(), &now, &path.join(name), complete)?;
        }
        if let (Some(image), true) = (image, complete) {
            for name in names(image)? {
                if present.binary_search(&name).is_err() {
                    self.report(&path.join(name), DELETED);
                }
            }
        }
        Ok(())
    }

    fn entry(&mut self, old: Option<&File>, now: &File, path: &Path, complete: bool) -> Result<()> {
        let meta = now.metadata()?;
        let mounted = self.device.is_some_and(|device| {
            (meta.is_dir() && meta.dev() != device)
                || MOUNT_POINTS.iter().any(|p| path == Path::new(p))
        });
        if mounted {
            return Ok(());
        }
        if !complete && is_whiteout(&meta) {
            if old.is_some() {
                self.report(path, DELETED);
            }
            return Ok(());
        }
        let Some(old) = old else {
            if !is_mount_point(path, now, &meta)? {
                self.report(path, ADDED);
                if meta.is_dir() {
                    self.directory(None, now, path, complete)?;
                }
            }
            return Ok(());
        };
        let before = old.metadata()?;
        if !(before.is_dir() && meta.is_dir()) {
            if !same(old, &before, now, &meta)? {
                self.report(path, MODIFIED);
                if meta.is_dir() {
                    self.directory(None, now, path, complete)?;
                }
            }
            return Ok(());
        }
        // The container may have removed the directory and created it again.
        let complete = complete || is_opaque(now)?;
        let count = self.changes.len();
        self.directory(Some(old), now, path, complete)?;
        let attributes = |m: &Metadata| (m.mode(), m.uid(), m.gid());
        if self.changes.len() > count || attributes(&before) != attributes(&meta) {
            self.report(path, MODIFIED);
        }
        Ok(())
    }
}

fn open(dir: &File, name: &OsStr) -> Result<Option<File>> {
    match open_at(dir, name, libc::O_PATH | libc::O_NOFOLLOW) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        result => Ok(Some(result?)),
    }
}

fn same(old: &File, before: &Metadata, now: &File, after: &Metadata) -> io::Result<bool> {
    let facts = |m: &Metadata| {
        (
            (m.mode(), m.uid(), m.gid(), m.rdev()),
            (m.size(), m.mtime(), m.mtime_nsec()),
        )
    };
    if facts(before) != facts(after) {
        return Ok(false);
    }
    Ok(!after.is_symlink() || read_link(old)? == read_link(now)?)
}

fn is_mount_point(path: &Path, file: &File, meta: &Metadata) -> Result<bool> {
    if !MOUNT_POINTS.iter().any(|point| path == Path::new(point)) {
        return Ok(false);
    }
    Ok(if meta.is_dir() {
        names(file)?.is_empty()
    } else {
        meta.is_file() && meta.len() == 0
    })
}

fn is_opaque(dir: &File) -> io::Result<bool> {
    let path = CString::new(handle(dir).as_os_str().as_encoded_bytes())?;
    let mut value = [0u8; 2];
    // SAFETY: terminated strings and a buffer of the stated length.
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"user.overlay.opaque".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    Ok(size == 1 && value[0] == b'y')
}
