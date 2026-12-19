//! A Docker API record keeps a detached, non-recursive clone of its own
//! overlay. It refers to the live merged tree, never a client-supplied path.
//! Only an explicit restart consumes this mount. The next attempt hands
//! back a new detached clone before any application code runs.
use super::scratch::Directory;
use anyhow::{Context, Result};
use std::{
    cell::RefCell,
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Default)]
pub struct Layer {
    root: RefCell<Option<File>>,
    pending: RefCell<Option<UnixStream>>,
    // Dropped last, after the mount that uses it.
    scratch: RefCell<Option<Rc<Directory>>>,
}

/// The files of a removed container and the mount that still uses them.
pub(crate) struct Discarded {
    pub(crate) path: PathBuf,
    pub(crate) root: Option<File>,
}

impl Layer {
    pub(super) fn begin(&self) -> Result<UnixStream> {
        // A start that failed late can have left its mount in the channel.
        // Closing that here would wait for the disk.
        self.reusable();
        let (receiver, sender) = UnixStream::pair()?;
        receiver.set_nonblocking(true)?;
        self.pending.replace(Some(receiver));
        Ok(sender)
    }

    pub(super) fn cancel(&self) {
        // A late launch failure (for example DNS setup) may occur after
        // the child transferred its replacement mount. Keep that pin.
        let _ = self.reusable();
        self.pending.take();
    }

    // A restart never falls back to a new blank upper directory if the
    // previous setup failed or the tree has not arrived yet.
    pub(crate) fn reusable(&self) -> bool {
        let mut pending = self.pending.borrow_mut();
        if let Some(stream) = pending.as_ref() {
            let Ok([fd]) = crate::exec::receive_fds::<1>(stream) else {
                return false;
            };
            self.save(fd.into());
            *pending = None;
        }
        self.saved()
    }

    /// Keep a writable layer on disk for as long as its container record.
    pub(super) fn hold(&self, scratch: Option<Rc<Directory>>) {
        self.scratch.replace(scratch);
    }

    /// The directory behind this layer, if it is not in memory.
    pub(super) fn held(&self) -> Option<Rc<Directory>> {
        self.scratch.borrow().clone()
    }

    /// Whether an earlier start may have changed the container's files.
    pub(crate) fn used(&self) -> bool {
        self.saved() || self.scratch.borrow().is_some()
    }

    /// Files on disk can be mounted again even if the old mount is gone.
    pub(crate) fn recoverable(&self) -> bool {
        self.reusable() || self.scratch.borrow().is_some()
    }

    /// Use the files of a container that an earlier server created.
    pub(crate) fn reopen(store: &Path, name: &str) -> Result<Self> {
        let layer = Self::default();
        layer.hold(Some(Rc::new(Directory::reopen(store, name)?)));
        Ok(layer)
    }

    /// The name under which another server can reopen the files.
    pub(crate) fn name(&self) -> Option<String> {
        // The mount can still be waiting in the channel of the last start.
        self.reusable();
        let scratch = self.scratch.borrow();
        let directory = scratch.as_ref().filter(|directory| directory.made())?;
        Some(directory.name()?.to_owned())
    }

    /// Whether a launcher still has to create the files.
    pub(crate) fn expected(&self) -> bool {
        self.reusable();
        let scratch = self.scratch.borrow();
        scratch.as_ref().is_some_and(|directory| !directory.made())
    }

    /// Choose the files of a container that has never run. Somebody else has
    /// to create them, and then confirm that.
    pub(crate) fn prepare(&self, store: &Path) -> Creation {
        let mut scratch = self.scratch.borrow_mut();
        Creation(
            scratch
                .get_or_insert_with(|| Rc::new(Directory::retained(store)))
                .clone(),
        )
    }

    /// The path of the files within the store, if they exist on disk.
    pub(crate) fn relative(&self) -> Option<String> {
        self.reusable();
        let scratch = self.scratch.borrow();
        let disk = scratch.as_ref()?.relative()?;
        disk.made.then(|| disk.path.to_owned())
    }

    /// The mount that the next start continues with.
    pub(crate) fn root(&self) -> Result<Option<File>> {
        Ok(self
            .root
            .borrow()
            .as_ref()
            .map(File::try_clone)
            .transpose()?)
    }

    /// Give up the files. Whoever receives them has to delete them.
    pub(crate) fn discard(&self) -> Option<Discarded> {
        // The mount can still be waiting in the channel of the last start.
        self.reusable();
        let directory = self.scratch.take()?;
        directory.keep();
        Some(Discarded {
            path: directory.path().to_owned(),
            root: self.root.take(),
        })
    }

    /// Give up only the mount. The last one to close it waits for the disk.
    pub(crate) fn detach(&self) -> Option<File> {
        self.reusable();
        self.root.take()
    }

    /// Leave the files on disk when this server stops.
    pub(crate) fn keep(&self) {
        if let Some(directory) = self.scratch.borrow().as_ref() {
            directory.keep();
        }
    }

    pub(super) fn save(&self, root: File) {
        if let Some(directory) = self.scratch.borrow().as_ref() {
            directory.confirm();
        }
        self.root.replace(Some(root));
    }

    /// Detach a deleted container's in-memory root for asynchronous close.
    pub(crate) fn take_memory_root(&mut self) -> Option<File> {
        if self.scratch.get_mut().is_some() {
            return None;
        }
        self.root.get_mut().take()
    }

    pub(crate) fn saved(&self) -> bool {
        self.root.borrow().is_some()
    }

    pub(super) fn restore(&self) -> Result<bool> {
        let root = self.root.borrow();
        let Some(tree) = root.as_ref() else {
            return Ok(false);
        };
        // SAFETY: the private launcher owns this detached mount. It can be
        // moved exactly once, into a fresh mount namespace at a fixed path.
        let moved = unsafe {
            libc::syscall(
                libc::SYS_move_mount,
                tree.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_FDCWD,
                c"launch/root".as_ptr(),
                libc::MOVE_MOUNT_F_EMPTY_PATH,
            )
        };
        if moved < 0 {
            return Err(io::Error::last_os_error())
                .context("restoring the writable container root");
        }
        Ok(true)
    }
}

/// Files that are being created for a container.
pub(crate) struct Creation(Rc<Directory>);

impl Creation {
    /// The path within the store.
    pub(crate) fn relative(&self) -> Option<String> {
        Some(self.0.relative()?.path.to_owned())
    }

    pub(crate) fn confirm(&self) {
        self.0.confirm();
    }
}

pub(super) fn publish_root(channel: &UnixStream, path: &std::ffi::CStr) -> Result<()> {
    // Do not retain procfs, /dev, DNS files, volumes or directory binds.
    // Those mounts are recreated independently on every start.
    let flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC;
    // SAFETY: static path in the new private mount namespace.
    let fd = unsafe { libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, path.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("pinning the writable container root");
    }
    // SAFETY: open_tree returned a new owned file descriptor.
    let tree = unsafe { File::from_raw_fd(fd as i32) };
    crate::exec::send_fds_raw(channel, [tree.as_raw_fd()])
}
