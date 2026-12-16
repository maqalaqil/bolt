//! Project DNS configuration lives on the job's private tmpfs. Pin the
//! destination before attaching it, and never write to a file from the image.
use crate::mounts;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::CString,
    fs::{File, Permissions},
    io::{self, Write},
    net::Ipv4Addr,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::PermissionsExt,
    },
    path::Path,
};

pub(super) fn destination(root: File, name: &str) -> Result<File> {
    let name = CString::new(name)?;
    let etc =
        mounts::walk(root, Path::new("/etc"), true).context("expected a real /etc directory")?;
    let flags = libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: etc is pinned, the name is a single fixed component, and
    // O_PATH avoids opening an image-provided device or blocking on a FIFO.
    let mut fd = unsafe { libc::openat(etc.as_raw_fd(), name.as_ptr(), flags | libc::O_PATH) };
    if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
        // SAFETY: create only a new, empty placeholder in the upper layer.
        fd = unsafe {
            libc::openat(
                etc.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o644 as libc::mode_t,
            )
        };
    }
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a fresh descriptor.
    let target = unsafe { File::from_raw_fd(fd) };
    ensure!(
        target.metadata()?.is_file(),
        "expected a regular /etc/{} without symlinks",
        name.to_string_lossy()
    );
    Ok(target)
}

pub(super) fn install(address: Ipv4Addr, mounts: &[mounts::Mount]) -> Result<()> {
    mounts::validate_resolver(mounts)?;
    let target = destination(File::open("launch/root")?, "resolv.conf")?;
    if mounts::own_resolver(mounts) {
        return Ok(());
    }
    let mut source = File::create_new("launch/resolv.conf")?;
    writeln!(source, "nameserver {address}")?;
    source.set_permissions(Permissions::from_mode(0o444))?;
    mounts::attach(source, target, true)
}
