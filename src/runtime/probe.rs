//! A service's PID 1 may never call waitpid. Adopt orphaned probe processes
//! inside its PID namespace so repeated shell checks cannot fill its task
//! budget with dead children. The supervisor only monitors this short-lived
//! reaper, which already has the service's limits and dropped capabilities.
use super::{check, Child};
use anyhow::{ensure, Result};
use std::{
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::Command,
    time::{Duration, Instant},
};

pub(super) fn run(mut command: Command, deadline: Instant) -> Result<i32> {
    ensure!(Instant::now() < deadline, "probe timed out before launch");
    // SAFETY: single-threaded exec child, already inside the service. Only
    // descendants of this particular probe can be adopted by its reaper.
    let parent = unsafe {
        check(libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0))?;
        libc::getpid()
    };
    let pid = unsafe { libc::fork() };
    check(pid)?;
    if pid == 0 {
        // A separate process group lets the reaper kill the command and its
        // descendants together while staying alive to collect their status.
        unsafe {
            check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0))?;
            ensure!(libc::getppid() == parent, "probe reaper exited");
            check(libc::setpgid(0, 0))?;
        }
        return Err(command.exec().into());
    }
    let mut child = Child {
        pid,
        handle: None,
        exec_group: true,
        code: None,
        start: Instant::now(),
        group: None,
        volumes: Vec::new(),
        scratch: None,
        out_of_memory: false,
    };
    let result = finish(&mut child, deadline);
    drop(child);
    reap_descendants()?;
    result
}

pub(super) fn finish(child: &mut Child, deadline: Instant) -> Result<i32> {
    let handle = child.pidfd()?;
    let mut event = libc::pollfd {
        fd: handle.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = left.as_nanos().div_ceil(1_000_000);
        let ms = i32::try_from(ms).unwrap_or(i32::MAX);
        // SAFETY: the pidfd stays open until the command has been reaped.
        if unsafe { libc::poll(&mut event, 1, ms) } >= 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err.into());
        }
    }
    // The PID is pinned even on a successful exit. Stop any remaining
    // group members before waitpid releases it, preserving the exit code.
    child.stop()
}

fn reap_descendants() -> Result<()> {
    let until = Instant::now() + Duration::from_millis(100);
    loop {
        // SAFETY: this private reaper has no children from other commands.
        let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        if pid < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ECHILD) => return Ok(()),
                Some(libc::EINTR) => (),
                _ => return Err(err.into()),
            }
        }
        // A program that created a new session must not stall future checks.
        ensure!(Instant::now() < until, "probe descendants still running");
        if pid == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
