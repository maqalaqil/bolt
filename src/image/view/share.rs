//! How a flat tree gets the files of its layers without copying them. Where
//! the file system can share blocks (Btrfs, XFS, bcachefs), every file is a
//! clone with its own inode, so it shows one link as in Docker. Elsewhere,
//! such as on ext4, the tree hard-links the layer's file, which then shows
//! one more link per tree. Files that were hard links inside one layer stay
//! hard links in both cases. Symbolic links are always made anew.
use anyhow::Result;
use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

/// `_IOW(0x94, 9, int)`, the same on every Linux architecture Bolt supports.
const FICLONE: u32 = 0x4004_9409;

#[derive(Default)]
pub(super) struct Sharing {
    /// Unknown until the first regular file, then fixed for the whole tree.
    clones: Option<bool>,
    /// Layer inode to the first clone of it and that clone's inode.
    first: HashMap<(u64, u64), (PathBuf, u64)>,
}

impl Sharing {
    /// Put a layer's file at `target`, which does not exist yet.
    pub(super) fn place(
        &mut self,
        source: &Path,
        meta: &fs::Metadata,
        target: &Path,
    ) -> Result<()> {
        if meta.is_symlink() {
            // A new link costs as much as a hard link, and shows one link.
            std::os::unix::fs::symlink(fs::read_link(source)?, target)?;
            return set_times(target, meta);
        }
        if !meta.is_file() || self.clones == Some(false) {
            return Ok(fs::hard_link(source, target)?);
        }
        let key = (meta.dev(), meta.ino());
        if let Some((first, inode)) = self.first.get(&key) {
            // An upper layer may have replaced that path meanwhile.
            if first.symlink_metadata().is_ok_and(|m| m.ino() == *inode) {
                return Ok(fs::hard_link(first, target)?);
            }
        }
        match clone(source, meta, target) {
            Ok(inode) => {
                self.clones = Some(true);
                if meta.nlink() > 1 {
                    self.first.insert(key, (target.to_owned(), inode));
                }
                Ok(())
            }
            Err(error) => {
                let _ = fs::remove_file(target);
                let refused = error
                    .downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error);
                let unsupported = matches!(
                    refused,
                    Some(
                        libc::EOPNOTSUPP | libc::EXDEV | libc::EINVAL | libc::ENOTTY | libc::ENOSYS
                    )
                );
                if self.clones.is_none() && unsupported {
                    self.clones = Some(false);
                    return Ok(fs::hard_link(source, target)?);
                }
                Err(error)
            }
        }
    }
}

fn set_times(target: &Path, meta: &fs::Metadata) -> Result<()> {
    let path = std::ffi::CString::new(target.as_os_str().as_encoded_bytes())?;
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    // SAFETY: a live path and both times.
    let set = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    anyhow::ensure!(set == 0, io::Error::last_os_error());
    Ok(())
}

/// A new inode that shares the source's blocks. Returns its inode number.
fn clone(source: &Path, meta: &fs::Metadata, target: &Path) -> Result<u64> {
    let from = File::open(source)?;
    let to = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)?;
    // SAFETY: two live descriptors; the kernel reads only the source's number.
    if unsafe { libc::ioctl(to.as_raw_fd(), FICLONE as _, from.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    super::copy_metadata(source, target, meta)?;
    Ok(to.metadata()?.ino())
}
