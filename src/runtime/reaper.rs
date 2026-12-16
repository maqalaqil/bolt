//! SIGKILL ends a process only once it leaves the kernel. A dead network
//! mount or a stuck disk can hold it there for as long as they like, and one
//! thread serves all clients and containers. It waits only briefly and looks
//! after the rest later, together with everything that the process still uses.
use super::{check, exec::Handoff, Child};
use anyhow::Result;
use std::{
    cell::RefCell,
    mem::ManuallyDrop,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

/// Far more than a killed process normally needs, and hardly noticeable for
/// the other clients.
pub(crate) const PATIENCE: Duration = Duration::from_millis(20);
const INTERVAL: Duration = Duration::from_millis(20);

struct Orphan {
    // Another drop would wait for the process again.
    child: ManuallyDrop<Child>,
    /// The process that a killed helper may have started at the last moment.
    started: Option<Handoff>,
}

thread_local! {
    static ORPHANS: RefCell<Option<Vec<Orphan>>> = const { RefCell::new(None) };
}

/// From now on this thread calls `collect` regularly. Without that, dropping
/// a child waits for its end.
pub(crate) fn enable() {
    ORPHANS.with_borrow_mut(|orphans| {
        orphans.get_or_insert_default();
    });
}

pub(super) fn enabled() -> bool {
    ORPHANS
        .try_with(|orphans| orphans.borrow().is_some())
        .unwrap_or(false)
}

/// Keep a killed child until it ends.
pub(super) fn adopt(child: Child, started: Option<Handoff>) {
    let child = ManuallyDrop::new(child);
    ORPHANS.with_borrow_mut(|orphans| {
        orphans
            .get_or_insert_default()
            .push(Orphan { child, started });
    });
}

/// Collect the processes that have ended, and shorten the next wait while
/// some have not.
pub(crate) fn collect(timeout: &mut i32) {
    let waiting = ORPHANS.with_borrow_mut(|orphans| orphans.as_mut().map(std::mem::take));
    let Some(waiting) = waiting.filter(|orphans| !orphans.is_empty()) else {
        return;
    };
    for mut orphan in waiting {
        if matches!(orphan.child.try_wait(), Ok(None)) {
            adopt(ManuallyDrop::into_inner(orphan.child), orphan.started);
            continue;
        }
        let pid = orphan.started.and_then(|started| started.result().ok());
        // Dropping it kills the process and waits briefly, as for any other.
        drop(pid.map(Child::bare));
        drop(ManuallyDrop::into_inner(orphan.child));
    }
    if ORPHANS.with_borrow(|orphans| orphans.as_ref().is_some_and(|o| !o.is_empty())) {
        *timeout = (*timeout).min(INTERVAL.as_millis() as i32);
    }
}

/// Give all remaining processes this time together before the server exits.
pub(crate) fn finish(limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        collect(&mut 0);
        let left = ORPHANS.with_borrow(|orphans| orphans.as_ref().map_or(0, Vec::len));
        if left == 0 {
            return;
        }
        if Instant::now() >= deadline {
            eprintln!("bolt: the kernel still holds {left} killed processes");
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Child {
    /// A process without anything of its own to release.
    pub(super) fn bare(pid: libc::pid_t) -> Self {
        Self {
            exec_group: false,
            handle: None,
            pid,
            code: None,
            group: None,
            volumes: Vec::new(),
            start: Instant::now(),
            scratch: None,
            out_of_memory: false,
        }
    }

    /// Kill this process. Returns nothing if it does not end in time. It is
    /// still a child then and can be asked again.
    pub(crate) fn stop_within(&mut self, limit: Duration) -> Result<Option<i32>> {
        self.kill()?;
        self.wait_within(limit)
    }

    pub(crate) fn wait_within(&mut self, limit: Duration) -> Result<Option<i32>> {
        let deadline = Instant::now() + limit;
        if let Some(code) = self.try_wait()? {
            return Ok(Some(code));
        }
        // SAFETY: the unreaped child owns its PID. The call returns a new
        // descriptor, which is closed when an exec happens.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0u32) } as i32;
        let handle = check(fd).ok().map(|_| unsafe { OwnedFd::from_raw_fd(fd) });
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match &handle {
                Some(handle) => {
                    let mut event = libc::pollfd {
                        fd: handle.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let ms = left.as_nanos().div_ceil(1_000_000) as i32;
                    // SAFETY: one valid entry. An interrupted call is repeated.
                    let ready = unsafe { libc::poll(&mut event, 1, ms) } > 0;
                    if ready {
                        // A debugger can still hold the result back.
                        return self.try_wait();
                    }
                }
                // Out of descriptors.
                None => std::thread::sleep(left.min(Duration::from_millis(1))),
            }
            let code = self.try_wait()?;
            if code.is_some() || Instant::now() >= deadline {
                return Ok(code);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Only a debugger that does not collect the result keeps a killed process
    /// from ending for its parent, without any special file system.
    struct Debugger(std::process::Child);
    impl Debugger {
        fn attach(pid: libc::pid_t) -> Self {
            use std::{io::Read, os::unix::process::CommandExt, process::Stdio};
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "echo; exec sleep 30"]);
            command.stdout(Stdio::piped());
            // SAFETY: one system call with plain arguments before exec.
            unsafe {
                command.pre_exec(move || {
                    check(libc::ptrace(libc::PTRACE_SEIZE, pid, 0, 0) as i32).map(drop)
                });
            }
            let mut debugger = command.spawn().unwrap();
            let mut line = [0];
            let output = debugger.stdout.as_mut().unwrap();
            output.read_exact(&mut line).unwrap();
            Self(debugger)
        }
    }
    impl Drop for Debugger {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sleeper() -> Child {
        // SAFETY: the child only calls functions that are safe after fork.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe {
                // Let any process of this user attach.
                libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0);
                libc::sleep(30);
                libc::_exit(0)
            }
        }
        assert!(pid > 0);
        std::thread::sleep(Duration::from_millis(50));
        Child::bare(pid)
    }

    fn waiting() -> usize {
        ORPHANS.with_borrow(|orphans| orphans.as_ref().map_or(0, Vec::len))
    }

    #[test]
    fn a_process_that_does_not_end_is_collected_later() {
        enable();
        let mut quick = sleeper();
        assert_eq!(
            quick.stop_within(Duration::from_secs(5)).unwrap(),
            Some(137)
        );

        let child = sleeper();
        let debugger = Debugger::attach(child.pid());
        let started = Instant::now();
        drop(child);
        assert!(started.elapsed() < Duration::from_secs(1));
        let mut timeout = 500;
        collect(&mut timeout);
        assert_eq!((waiting(), timeout), (1, 20));
        let started = Instant::now();
        finish(Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(waiting(), 1);

        drop(debugger);
        finish(Duration::from_secs(5));
        assert_eq!(waiting(), 0);
        let mut timeout = 500;
        collect(&mut timeout);
        assert_eq!(timeout, 500);
    }
}
