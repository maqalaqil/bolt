//! Give a helper process access to a container's files. It is already in the
//! account's mapped user namespace, if there is one, and has one thread.
use super::{accounts, check, mount, overlay};
use crate::config::User;
use anyhow::{Context, Result};
use std::{
    ffi::CString,
    fs::{self, File},
    os::fd::AsRawFd,
};

const TARGET: &std::ffi::CStr = c"launch";

/// Without delegated IDs, every container has its own user namespace.
pub(crate) fn join_files(pid: libc::pid_t) -> Result<()> {
    let theirs = format!("/proc/{pid}/ns/user");
    let own = fs::read_link("/proc/self/ns/user")?;
    if fs::read_link(&theirs).context("the container has just stopped")? == own {
        return Ok(());
    }
    let namespace = File::open(theirs)?;
    // SAFETY: a live namespace descriptor in a process with one thread.
    check(unsafe { libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWUSER) })
        .context("joining the container's user namespace")
}

/// Mount the files of a stopped container on a private `launch` directory of
/// the store, which is the current directory.
pub(crate) fn mount_files(digest: &str, layer: &str, write: bool) -> Result<()> {
    // SAFETY: plain credential queries.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let own = if uid == 0 { 0 } else { libc::CLONE_NEWUSER };
    // SAFETY: a process with one thread leaves the shared mount table.
    check(unsafe { libc::unshare(libc::CLONE_NEWNS | own) })?;
    if own != 0 {
        fs::write("/proc/self/setgroups", "deny")?;
        fs::write("/proc/self/uid_map", format!("0 {uid} 1"))?;
        fs::write("/proc/self/gid_map", format!("0 {gid} 1"))?;
    }
    mount(c"none", c"/", c"", libc::MS_REC | libc::MS_PRIVATE, None)?;
    let options = if write {
        overlay(digest, layer)?
    } else {
        // Reading must not count as a second user of the writable layer.
        CString::new(format!("lowerdir={layer}/upper:images/{digest},userxattr"))?
    };
    let flags = libc::MS_NODEV | libc::MS_NOSUID;
    mount(c"overlay", TARGET, c"overlay", flags, Some(&options))
        .context("mounting the container's files")
}

pub(crate) fn unmount_files() -> Result<()> {
    // SAFETY: a static path to our own mount. A busy one is an error.
    check(unsafe { libc::umount2(TARGET.as_ptr(), 0) }).context("unmounting the container's files")
}

pub(crate) fn account_ids(user: &str, passwd: &[u8], group: &[u8]) -> Result<(u32, u32)> {
    let account = accounts::resolve(&User::parse(user)?, &[], passwd, group)?;
    Ok((account.uid, account.gid))
}
