//! Give a helper process access to a container's files. It is already in the
//! account's mapped user namespace, if there is one, and has one thread.
use super::{accounts, check, mount, occupied, prepare_layer};
use crate::config::User;
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    os::fd::{AsRawFd, BorrowedFd},
    path::{Path, PathBuf},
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
/// the store, which is the current directory. Create them for a container that
/// has none yet.
pub(crate) fn mount_files(
    digest: &str,
    layer: &str,
    create: bool,
    write: Option<(&str, BorrowedFd)>,
) -> Result<()> {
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
    let tree = Path::new("images").join(digest);
    let lowers = crate::image::layers::lowers(&tree)?;
    let flags = libc::MS_NODEV | libc::MS_NOSUID;
    let target = Path::new(TARGET.to_str()?);
    if let Some((container, client)) = write {
        // This process has nothing that its server could miss.
        let go_on = |report| {
            if report {
                occupied::announce(container);
            }
            !disconnected(client)
        };
        if !create {
            occupied::settle(layer, || Ok(()), go_on)?;
        }
        prepare_layer(&lowers[0], layer, !create)?;
        let mount = |extra| {
            let writable = Some((Path::new(layer), extra));
            crate::image::layers::mount(&lowers, writable, target, flags)
        };
        // Otherwise the unmount syncs the whole disk, with the files of every
        // other container. Kernels before 5.10 lack the option.
        mount("volatile").or_else(|_| mount(""))
    } else {
        // Reading must not count as a second user of the writable layer.
        let upper = PathBuf::from(format!("{layer}/upper"));
        let all: Vec<PathBuf> = std::iter::once(upper).chain(lowers).collect();
        crate::image::layers::mount(&all, None, target, flags)
    }
    .context("mounting the container's files")
}

/// Only the end of the connection counts. A client may close its sending side.
fn disconnected(client: BorrowedFd) -> bool {
    let mut state = libc::pollfd {
        fd: client.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one live entry, and no wait.
    unsafe { libc::poll(&mut state, 1, 0) > 0 }
}

/// Unmount the files, and make a layer that was written ready for its next
/// mount.
pub(crate) fn unmount_files(written: Option<&str>) -> Result<()> {
    // SAFETY: a static path to our own mount. A busy one is an error.
    check(unsafe { libc::umount2(TARGET.as_ptr(), 0) })
        .context("unmounting the container's files")?;
    written.map_or(Ok(()), super::clear_volatile)
}

pub(crate) fn account_ids(user: &str, passwd: &[u8], group: &[u8]) -> Result<(u32, u32)> {
    let account = accounts::resolve(&User::parse(user)?, &[], passwd, group)?;
    Ok((account.uid, account.gid))
}
