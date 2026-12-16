//! Open paths of an image. The kernel resolves them inside the image root.
use std::{
    ffi::CStr,
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
};

const ATTEMPTS: usize = 1000;

/// `openat2` with the given `RESOLVE_` flags. The kernel gives up on `..` while
/// anything on the host is mounted or renamed, which other starting containers
/// do all the time. One more attempt nearly always succeeds.
pub(super) fn open_at(root: &File, path: &CStr, flags: i32, resolve: u64) -> io::Result<File> {
    repeat(|| try_open_at(root, path, flags, resolve))
}

fn repeat<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..ATTEMPTS {
        match open() {
            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => {}
            result => return result,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "files on this host were mounted or renamed during every attempt to open it, try again",
    ))
}

fn try_open_at(root: &File, path: &CStr, flags: i32, resolve: u64) -> io::Result<File> {
    // SAFETY: initialized open_how, a live directory and a terminated path.
    unsafe {
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = (flags | libc::O_CLOEXEC) as u64;
        how.resolve = resolve;
        let fd = libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        ) as i32;
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_busy_kernel_is_asked_again_and_not_forever() {
        let run = |busy: usize, last: i32| {
            let mut calls = 0;
            let result = repeat(|| {
                calls += 1;
                let code = if calls <= busy { libc::EAGAIN } else { last };
                if code == 0 {
                    return Ok(());
                }
                Err(io::Error::from_raw_os_error(code))
            });
            (calls, result)
        };
        assert!(matches!(run(0, 0), (1, Ok(()))));
        assert!(matches!(run(3, 0), (4, Ok(()))));
        let (calls, error) = run(0, libc::ENOENT);
        assert_eq!(
            (calls, error.unwrap_err().raw_os_error()),
            (1, Some(libc::ENOENT))
        );
        let (calls, error) = run(usize::MAX, 0);
        assert_eq!(calls, ATTEMPTS);
        assert!(error.unwrap_err().to_string().contains("try again"));
    }
}
