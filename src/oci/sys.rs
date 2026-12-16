//! Small wrappers around system calls that the standard library lacks.
pub(super) use crate::runtime::check;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    time::SystemTime,
};

pub(super) fn timestamp(at: SystemTime) -> String {
    crate::api::monitor::timestamp(Some(at))
}

/// A signal by name or number, including real-time signals. Number 0 only
/// checks that the process exists.
pub(super) fn signal(text: &str) -> Result<i32> {
    let upper = text.to_ascii_uppercase();
    // As counted by glibc, which keeps the first two. musl keeps three.
    let (min, max) = (34, 64);
    if let Ok(number) = upper.parse() {
        ensure!((0..=max).contains(&number), "unknown signal {text:?}");
        return Ok(number);
    }
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    let (base, offset) = if let Some(offset) = name.strip_prefix("RTMIN") {
        (min, offset)
    } else if let Some(offset) = name.strip_prefix("RTMAX") {
        (max, offset)
    } else {
        return crate::api::signals::signal(text);
    };
    offset_from(offset)
        .and_then(|offset| offset.checked_add(base))
        .filter(|number| (min..=max).contains(number))
        .with_context(|| format!("unknown signal {text:?}"))
}

/// Nothing, or an explicitly signed number.
fn offset_from(text: &str) -> Option<i32> {
    match text.as_bytes().first() {
        None => Some(0),
        Some(b'+' | b'-') => text.parse().ok(),
        Some(_) => None,
    }
}

pub(super) fn c(path: impl AsRef<Path>) -> Result<CString> {
    let path = path.as_ref().as_os_str();
    CString::new(path.as_bytes()).with_context(|| format!("invalid path {path:?}"))
}

pub(super) fn owned(fd: libc::c_long) -> io::Result<File> {
    check(fd as i32)?;
    // SAFETY: callers pass the result of a call that returns a new descriptor.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

/// Open a path inside a directory as if that directory were the root, so
/// that no symbolic link leads out of it.
pub(super) fn open_in(root: &File, path: &Path, flags: i32) -> io::Result<File> {
    let path = path.strip_prefix("/").unwrap_or(path);
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: open_how consists of integers.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
    loop {
        // SAFETY: an initialized open_how, a live directory and path.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                path.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            )
        };
        match owned(fd) {
            // Something on the host was renamed during the lookup.
            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => {}
            result => return result,
        }
    }
}

pub(super) fn enter(dir: &File) -> io::Result<()> {
    // SAFETY: changes the working directory of this process only.
    check(unsafe { libc::fchdir(dir.as_raw_fd()) })
}

pub(super) fn mount(
    source: &CStr,
    target: &CStr,
    kind: &CStr,
    flags: libc::c_ulong,
    data: Option<&CStr>,
) -> io::Result<()> {
    let data = data.map_or(std::ptr::null(), |data| data.as_ptr().cast());
    // SAFETY: all strings stay live and terminated during the call.
    check(unsafe { libc::mount(source.as_ptr(), target.as_ptr(), kind.as_ptr(), flags, data) })
}

/// A detached copy of the mount at an open path.
pub(super) fn copy_mount(source: &File, recursive: bool) -> io::Result<File> {
    let mut flags =
        libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as libc::c_uint;
    if recursive {
        flags |= libc::AT_RECURSIVE as libc::c_uint;
    }
    let empty = c"".as_ptr();
    // SAFETY: the descriptor is live and the path is empty.
    owned(unsafe { libc::syscall(libc::SYS_open_tree, source.as_raw_fd(), empty, flags) })
}

pub(super) fn attach_mount(tree: &File, target: &File) -> io::Result<()> {
    // SAFETY: both descriptors are live and both paths are empty.
    check(unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            target.as_raw_fd(),
            c"".as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
        )
    } as i32)
}

/// Change only the named attributes of a mount. Others keep their value.
pub(super) fn set_attributes(
    mount: &File,
    set: u64,
    clear: u64,
    propagation: u64,
    recursive: bool,
) -> io::Result<()> {
    if set | clear | propagation == 0 {
        return Ok(());
    }
    let attr = libc::mount_attr {
        attr_set: set,
        attr_clr: clear,
        propagation,
        userns_fd: 0,
    };
    let depth = if recursive { libc::AT_RECURSIVE } else { 0 };
    // SAFETY: attr is initialized and passed with its own size.
    check(unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            mount.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | depth,
            &attr,
            std::mem::size_of_val(&attr),
        )
    } as i32)
}

/// When a process started, in clock ticks since boot. Together with its PID
/// this identifies a process even after the PID is used again. Nothing for a
/// process that has ended, including one that nobody has waited for.
pub(super) fn started(pid: libc::pid_t) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The second field is a name in parentheses that can contain anything.
    let mut fields = stat[stat.rfind(')')? + 1..].split_ascii_whitespace();
    let state = fields.next()?;
    (!matches!(state, "Z" | "X")).then(|| fields.nth(18)?.parse().ok())?
}

pub(super) fn pidfd(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: integer arguments. The kernel returns a new descriptor.
    owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) }).map(OwnedFd::from)
}

/// Wait until one of the descriptors has an event. `false` after a timeout
/// in milliseconds, where -1 waits forever.
pub(super) fn wait_for(events: &mut [libc::pollfd], timeout: i32) -> io::Result<bool> {
    loop {
        // SAFETY: a live, initialized array with its own length.
        let count = unsafe { libc::poll(events.as_mut_ptr(), events.len() as _, timeout) };
        match check(count) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => return result.map(|()| count > 0),
        }
    }
}

pub(super) fn interest(fd: &impl AsRawFd, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}

pub(super) fn reap(pid: libc::pid_t) -> Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: waits for one child of this process.
        let got = unsafe { libc::waitpid(pid, &mut status, 0) };
        match check(got) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => break result.context("waiting for the container")?,
        }
    }
    ensure!(
        libc::WIFEXITED(status) || libc::WIFSIGNALED(status),
        "unexpected status {status:#x} of the container"
    );
    Ok(if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_have_names_numbers_and_real_time_offsets() {
        for (text, number) in [
            ("KILL", 9),
            ("SIGTERM", 15),
            ("sigusr1", 10),
            ("0", 0),
            ("9", 9),
            ("37", 37),
            ("SIGRTMIN", 34),
            ("RTMIN+3", 37),
            ("SIGRTMAX-1", 63),
        ] {
            assert_eq!(signal(text).unwrap(), number, "{text}");
        }
        for text in [
            "", "SIG0", "RTMIN-34", "65", "-9", "NOPE", "RTMIN3", "RTMIN-9", "RTMAX+1",
        ] {
            assert!(signal(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_process_is_known_until_it_ends() {
        let own = std::process::id() as libc::pid_t;
        assert!(started(own).is_some_and(|ticks| ticks > 0));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let handle = pidfd(pid).unwrap();
        assert!(wait_for(&mut [interest(&handle, libc::POLLIN)], 5000).unwrap());
        assert_eq!(started(pid), None);
        child.wait().unwrap();
    }
}
