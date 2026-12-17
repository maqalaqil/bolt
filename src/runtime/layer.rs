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
    rc::Rc,
};

#[derive(Default)]
pub struct Layer {
    root: RefCell<Option<File>>,
    pending: RefCell<Option<UnixStream>>,
    // Dropped last, after the mount that uses it.
    scratch: RefCell<Option<Rc<Directory>>>,
}

impl Layer {
    pub(super) fn begin(&self) -> Result<UnixStream> {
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

    /// The directory behind the saved root, if it is not in memory.
    pub(super) fn held(&self) -> Option<Rc<Directory>> {
        self.scratch.borrow().clone().filter(|_| self.saved())
    }

    pub(super) fn save(&self, root: File) {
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
