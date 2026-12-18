//! Pause or continue every process of a cgroup.
//!
//! The kernel visits each of them while the write to cgroup.freeze waits. For
//! hundreds that takes longer than a server may keep its other clients
//! waiting, so a helper process does the write.
use super::Group;
use anyhow::{Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    ptr,
};

/// Up to this many processes the write is about as fast as starting a helper.
const FEW: u64 = 32;
const STACK: usize = 64 << 10;

/// What the helper needs. It stays at one address until the helper has ended.
struct Task {
    file: File,
    value: u8,
}

/// A helper with a write in progress. It shares this process's memory, like a
/// thread, because copying the page tables would take as long as the write.
/// All it does is one system call.
pub(crate) struct Freezer {
    pid: libc::pid_t,
    handle: OwnedFd,
    stack: *mut libc::c_void,
    task: *mut Task,
    collected: bool,
}

/// The write without the C library, whose `errno` belongs to the server.
/// Returns the number of written bytes or a negative error number.
///
/// # Safety
/// `byte` must point to one readable byte.
unsafe fn write_byte(fd: RawFd, byte: *const u8) -> isize {
    let result: isize;
    #[cfg(target_arch = "x86_64")]
    std::arch::asm!(
        "syscall",
        inlateout("rax") libc::SYS_write as isize => result,
        in("rdi") fd as isize,
        in("rsi") byte,
        in("rdx") 1usize,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack, readonly),
    );
    #[cfg(target_arch = "aarch64")]
    std::arch::asm!(
        "svc 0",
        in("x8") libc::SYS_write,
        inlateout("x0") fd as isize => result,
        in("x1") byte,
        in("x2") 1usize,
        options(nostack, readonly),
    );
    result
}

/// The exit status is the error number, or zero.
extern "C" fn help(task: *mut libc::c_void) -> libc::c_int {
    // SAFETY: Freezer frees the task only after it has collected the helper.
    unsafe {
        let task = task.cast::<Task>();
        let fd = (*task).file.as_raw_fd();
        match write_byte(fd, ptr::addr_of!((*task).value)) {
            1 => 0,
            error => error.unsigned_abs() as libc::c_int,
        }
    }
}

impl Freezer {
    fn start(file: File, value: u8) -> io::Result<Self> {
        let mut handle: libc::c_int = -1;
        // SAFETY: a fresh private mapping with a guard page below the stack.
        // The helper shares the descriptor table, so it never keeps a client's
        // connection open, and touches only its stack and the task.
        unsafe {
            let stack = libc::mmap(
                ptr::null_mut(),
                STACK,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_STACK | libc::MAP_NORESERVE,
                -1,
                0,
            );
            if stack == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let task = Box::into_raw(Box::new(Task { file, value }));
            let pid = if libc::mprotect(stack, STACK / 4, libc::PROT_NONE) == 0 {
                libc::clone(
                    help,
                    stack.byte_add(STACK),
                    libc::CLONE_VM | libc::CLONE_FILES | libc::CLONE_PIDFD | libc::SIGCHLD,
                    task.cast(),
                    ptr::addr_of_mut!(handle),
                )
            } else {
                -1
            };
            if pid < 0 {
                let error = io::Error::last_os_error();
                drop(Box::from_raw(task));
                libc::munmap(stack, STACK);
                return Err(error);
            }
            Ok(Self {
                pid,
                handle: OwnedFd::from_raw_fd(handle),
                stack,
                task,
                collected: false,
            })
        }
    }

    /// Readable once the write has finished.
    pub(crate) fn descriptor(&self) -> RawFd {
        self.handle.as_raw_fd()
    }

    /// Nothing while the kernel is still at work, unless `wait` is set.
    pub(crate) fn outcome(&mut self, wait: bool) -> Option<io::Result<()>> {
        let mut status = 0;
        let flags = if wait { 0 } else { libc::WNOHANG };
        loop {
            // SAFETY: our own child, which nobody else waits for.
            let got = unsafe { libc::waitpid(self.pid, &mut status, flags) };
            if got == 0 {
                return None;
            }
            if got < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                self.collected = true;
                return Some(Err(error));
            }
            break;
        }
        self.collected = true;
        Some(if libc::WIFSIGNALED(status) {
            Err(io::Error::other("the helper was killed"))
        } else if libc::WEXITSTATUS(status) == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(libc::WEXITSTATUS(status)))
        })
    }
}

impl Drop for Freezer {
    fn drop(&mut self) {
        if !self.collected {
            self.outcome(true);
        }
        // SAFETY: the helper has ended and was the only other user of both.
        unsafe {
            drop(Box::from_raw(self.task));
            libc::munmap(self.stack, STACK);
        }
    }
}

impl Group {
    /// Pause or continue the container. Returns a helper if the change is
    /// still in progress. Paused processes stop a little later, see `frozen`.
    pub(crate) fn freeze(&self, frozen: bool) -> Result<Option<Freezer>> {
        let value = if frozen { b'1' } else { b'0' };
        let mut file = OpenOptions::new()
            .write(true)
            .open(self.path().join("cgroup.freeze"))
            .context("opening cgroup.freeze")?;
        // Privileged containers, which can divide their cgroup, get the pids
        // controller where the host delegates it.
        // Without it, the processes are in this cgroup itself.
        let count = |file| fs::read_to_string(self.path().join(file));
        let tasks = match count("pids.current") {
            Ok(text) => text.trim().parse().unwrap_or(u64::MAX),
            Err(_) => count("cgroup.threads").map_or(u64::MAX, |t| t.lines().count() as u64),
        };
        let few = tasks <= FEW;
        if !few {
            let copy = file.try_clone().context("copying a descriptor")?;
            // Without a helper, for example at a process limit, others wait.
            if let Ok(helper) = Freezer::start(copy, value) {
                return Ok(Some(helper));
            }
        }
        file.write_all(&[value])
            .context("changing the cgroup state")?;
        Ok(None)
    }

    /// Whether every process has stopped.
    pub(crate) fn frozen(&self) -> Result<bool> {
        // Tests imitate a process that waits for a device while this file
        // exists. Release builds do not look for it.
        if cfg!(debug_assertions)
            && std::env::var_os("BOLT_TEST_PAUSE_HELD")
                .is_some_and(|file| std::path::Path::new(&file).exists())
        {
            return Ok(false);
        }
        let events = self.read("cgroup.events")?;
        Ok(events.lines().any(|line| line == "frozen 1"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};

    fn file(name: &str) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        let mut options = OpenOptions::new();
        let options = options.read(true).write(true).create(true).truncate(true);
        let file = options.open(&path).unwrap();
        (path, file)
    }

    #[test]
    fn the_helper_writes_and_reports() {
        let (path, mut file) = file("freezer");
        for _ in 0..100 {
            let mut helper = Freezer::start(file.try_clone().unwrap(), b'1').unwrap();
            assert!(helper.descriptor() >= 0);
            helper.outcome(true).unwrap().unwrap();
        }
        // One that nobody asks is collected as well.
        drop(Freezer::start(file.try_clone().unwrap(), b'0').unwrap());
        let mut text = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "1".repeat(100) + "0");
        // A descriptor that refuses the write.
        let read_only = File::open(&path).unwrap();
        fs::remove_file(path).unwrap();
        let mut helper = Freezer::start(read_only, b'1').unwrap();
        let error = helper.outcome(true).unwrap().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EBADF));
    }
}
