//! File operations inside one directory tree. Dockerfiles, contexts and image
//! content choose the paths, so the kernel resolves every symlink and `..` as
//! if the tree were the whole filesystem.
use anyhow::{Context, Result};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

const NO_MAGICLINKS: u64 = 0x02;
const IN_ROOT: u64 = 0x10;

pub fn check(result: i32) -> io::Result<i32> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub fn c_path(path: impl AsRef<OsStr>) -> Result<CString> {
    let bytes = path.as_ref().as_bytes();
    CString::new(if bytes.is_empty() { b"." } else { bytes }).context("NUL in a path")
}

/// Open `path` inside `root`, following symlinks that stay inside.
pub fn open(root: &File, path: impl AsRef<OsStr>, flags: i32) -> Result<io::Result<File>> {
    let path = c_path(path)?;
    let how = OpenHow {
        flags: (flags | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: NO_MAGICLINKS | IN_ROOT,
    };
    loop {
        // SAFETY: both pointers are live, and the size matches the struct.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                path.as_ptr(),
                &how,
                std::mem::size_of::<OpenHow>(),
            )
        } as i32;
        if fd >= 0 {
            // SAFETY: the kernel just returned this new descriptor.
            return Ok(Ok(unsafe { File::from_raw_fd(fd) }));
        }
        let error = io::Error::last_os_error();
        // A rename elsewhere on the machine can interrupt the resolution.
        if !matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EINTR)) {
            return Ok(Err(error));
        }
    }
}

/// Open one name in an open directory without following it.
pub fn open_at(parent: &File, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    // SAFETY: a live, NUL-terminated name and plain integers.
    let fd = check(unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )
    })?;
    // SAFETY: the kernel just returned this new descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub fn stat_at(parent: RawFd, name: &CStr) -> io::Result<libc::stat> {
    // SAFETY: zero is valid for this plain output structure.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: all pointers are live for the call.
    check(unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_EMPTY_PATH,
        )
    })?;
    Ok(stat)
}

pub fn read_link(parent: RawFd, name: &CStr) -> io::Result<Vec<u8>> {
    let mut target = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: the buffer is writable for its full length.
    let length = unsafe {
        libc::readlinkat(
            parent,
            name.as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    target.truncate(length as usize);
    Ok(target)
}

/// A path that reaches an open descriptor, for calls that only take paths.
pub fn proc_path(file: &File) -> String {
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

/// Names in an open directory, sorted so that results do not depend on the
/// filesystem.
pub fn names(directory: &File) -> Result<Vec<CString>> {
    let mut names = std::fs::read_dir(proc_path(directory))?
        .map(|entry| Ok(CString::new(entry?.file_name().as_bytes())?))
        .collect::<Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// Where an open file is below `root`, or None if it is elsewhere.
pub fn location(root: &File, file: &File) -> Result<Option<std::path::PathBuf>> {
    let root = std::fs::read_link(proc_path(root))?;
    let path = std::fs::read_link(proc_path(file))?;
    Ok(path.strip_prefix(root).ok().map(Path::to_path_buf))
}
