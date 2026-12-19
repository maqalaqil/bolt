//! Fresh network namespaces, made ahead of time by a helper process.
//!
//! Linux creates a network namespace under the same lock that it holds while
//! it tears down the namespaces of containers that just ended. Under steady
//! load a start could wait a long time for that lock. With the pool, a start
//! on a bridge network takes a namespace that already exists, and the helper
//! waits for the lock instead, outside every start.
//!
//! A pooled namespace is new and unused: nothing but the helper's `unshare()`
//! has touched it, and it belongs to the same user namespace as one that the
//! start would create itself. Each one is used once.
use anyhow::{Context, Result};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Mutex, OnceLock},
};

/// Namespaces kept ready. Enough for a pause of about 150 ms in the kernel's
/// teardown at 100 starts per second.
const READY: usize = 16;

static POOL: OnceLock<Mutex<UnixStream>> = OnceLock::new();

/// Start the helper. Call while the process has a single thread, in the user
/// namespace in which containers create their networks.
pub(crate) fn enable() -> Result<()> {
    let (server, helper) = UnixStream::pair()?;
    // SAFETY: a single-threaded process; the child never returns.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error()).context("starting the namespace helper");
    }
    if pid == 0 {
        drop(server);
        serve(helper);
    }
    drop(helper);
    server.set_nonblocking(true)?;
    // Each byte asks for one namespace.
    (&server).write_all(&[b'N'; READY])?;
    let _ = POOL.set(Mutex::new(server));
    Ok(())
}

/// A fresh network namespace, if one is ready. Never waits.
pub(crate) fn take() -> Option<OwnedFd> {
    let pool = POOL.get()?.lock().ok()?;
    let [namespace] = crate::exec::receive_fds::<1>(&pool).ok()?;
    // Replace it. If the helper is gone, starts create their own.
    let _ = (&*pool).write_all(b"N");
    Some(namespace)
}

fn serve(channel: UnixStream) -> ! {
    // SAFETY: plain system calls in a fresh single-threaded child.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        libc::dup2(channel.as_raw_fd(), 3);
        libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32);
        libc::prctl(libc::PR_SET_NAME, c"bolt-netns".as_ptr());
    }
    std::mem::forget(channel);
    // SAFETY: descriptor 3 is the channel, duplicated above.
    let mut channel = unsafe { UnixStream::from_raw_fd(3) };
    let mut order = [0u8];
    while channel.read_exact(&mut order).is_ok() {
        let Ok(namespace) = fresh() else { break };
        if crate::exec::send_fds_raw(&channel, [namespace.as_raw_fd()]).is_err() {
            break;
        }
    }
    // SAFETY: end the child without running the parent's exit handlers.
    unsafe { libc::_exit(0) }
}

/// Enter a new network namespace and return a handle of it. The previous one
/// lives on only through the handle that was sent for it.
fn fresh() -> io::Result<File> {
    // SAFETY: plain system call.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
        return Err(io::Error::last_os_error());
    }
    File::open("/proc/thread-self/ns/net")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn every_pooled_namespace_is_new_and_used_once() {
        // The helper's loop, run in this process's child so that the test
        // process keeps its own network.
        let (server, helper) = UnixStream::pair().unwrap();
        // SAFETY: the child only serves and then exits.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: plain system calls; a user namespace of its own gives
            // the right to make network namespaces, where the system allows.
            let allowed = unsafe {
                libc::unshare(libc::CLONE_NEWUSER) == 0 && libc::unshare(libc::CLONE_NEWNET) == 0
            };
            if !allowed {
                // SAFETY: end the child at once.
                unsafe { libc::_exit(2) }
            }
            drop(server);
            serve(helper);
        }
        drop(helper);
        (&server).write_all(b"NNN").unwrap();
        let own = std::fs::metadata("/proc/self/ns/net").unwrap().ino();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..3 {
            let Ok([namespace]) = crate::exec::receive_fds::<1>(&server) else {
                let mut status = 0;
                // SAFETY: our own child.
                unsafe { libc::waitpid(pid, &mut status, 0) };
                // Some systems refuse network namespaces to unprivileged user
                // namespaces. tests/api/networks.rs checks the helper there.
                assert!(
                    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 2,
                    "{status}"
                );
                eprintln!("no network namespaces for unprivileged users here");
                return;
            };
            let inode = File::from(namespace).metadata().unwrap().ino();
            assert_ne!(inode, own);
            assert!(seen.insert(inode), "a namespace came twice");
        }
        drop(server);
        let mut status = 0;
        // SAFETY: our own child, which ends when the channel closes.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }
}
