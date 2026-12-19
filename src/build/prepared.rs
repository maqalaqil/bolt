//! Mounts that the builder makes itself. A detached copy travels to the new
//! container as a descriptor, so no host path or option is resolved there.
use super::{
    beneath::{self, check},
    tree::c_name,
};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
    path::{Path, PathBuf},
};

pub(crate) struct Prepared {
    tree: File,
    target: PathBuf,
    directory: bool,
}

/// A place to mount on, and what had to be created for it.
pub(super) struct Target {
    pub file: File,
    /// The deepest directory that existed before.
    pub existing: File,
    /// Names created below it, one inside the other.
    pub made: Vec<OsString>,
}

impl Target {
    pub fn open(root: &File, path: &Path, directory: bool) -> Result<Self> {
        let mut at = path.strip_prefix("/").unwrap_or(path);
        let mut missing = Vec::new();
        let existing = loop {
            match beneath::open(root, at, libc::O_PATH)? {
                Ok(file) => break file,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound && !at.as_os_str().is_empty() =>
                {
                    missing.push(at.file_name().context("invalid mount target")?.to_owned());
                    at = at.parent().unwrap_or(Path::new(""));
                }
                Err(error) => return Err(error.into()),
            }
        };
        missing.reverse();
        let mut file = existing.try_clone()?;
        for (index, name) in missing.iter().enumerate() {
            file = make(&file, name, directory || index + 1 < missing.len())?;
        }
        ensure!(
            file.metadata()?.is_dir() == directory,
            if directory {
                "cannot mount a directory on a file"
            } else {
                "cannot mount a file on a directory"
            }
        );
        Ok(Self {
            file,
            existing,
            made: missing,
        })
    }
}

fn make(parent: &File, name: &OsStr, directory: bool) -> io::Result<File> {
    let name = c_name(name).map_err(io::Error::other)?;
    if directory {
        // SAFETY: a live descriptor and name.
        check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) })?;
    } else {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        beneath::open_at(parent, &name, flags, 0o644)?;
    }
    beneath::open_at(parent, &name, libc::O_PATH, 0)
}

impl Prepared {
    /// Copy the mount that shows `source`, without the mounts below it.
    pub fn new(source: &File, target: &str, read_only: bool) -> Result<Self> {
        let directory = source.metadata()?.is_dir();
        let flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as u32;
        // SAFETY: a live descriptor with an empty path names the file itself.
        let fd =
            unsafe { libc::syscall(libc::SYS_open_tree, source.as_raw_fd(), c"".as_ptr(), flags) };
        check(fd as i32).context("copying a mount")?;
        // SAFETY: the kernel just returned this new descriptor.
        let tree = unsafe { File::from_raw_fd(fd as i32) };
        let mut attributes = libc::mount_attr {
            attr_set: libc::MOUNT_ATTR_NODEV | libc::MOUNT_ATTR_NOSUID,
            attr_clr: 0,
            propagation: 0,
            userns_fd: 0,
        };
        if read_only {
            attributes.attr_set |= libc::MOUNT_ATTR_RDONLY;
        }
        // SAFETY: a live descriptor and an initialized structure of this size.
        check(unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                tree.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_EMPTY_PATH,
                &attributes,
                std::mem::size_of_val(&attributes),
            )
        } as i32)
        .context("restricting a mount (Linux 5.12 or later is required)")?;
        Ok(Self {
            tree,
            target: target.into(),
            directory,
        })
    }

    pub(crate) fn target(&self) -> &Path {
        &self.target
    }

    pub(super) fn directory(&self) -> bool {
        self.directory
    }

    /// Attach it in a new container whose root is the working directory.
    pub fn attach(&self) -> Result<()> {
        (|| -> Result<()> {
            // Open the root each time to see the mounts already in place.
            let target = Target::open(&File::open(".")?, &self.target, self.directory)?;
            // SAFETY: both descriptors are live, and empty paths name them.
            check(unsafe {
                libc::syscall(
                    libc::SYS_move_mount,
                    self.tree.as_raw_fd(),
                    c"".as_ptr(),
                    target.file.as_raw_fd(),
                    c"".as_ptr(),
                    libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
                )
            } as i32)?;
            Ok(())
        })()
        .with_context(|| format!("mounting {:?}", self.target))
    }
}
