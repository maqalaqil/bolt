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

/// Remove an empty file or directory that was made for a mount. A command
/// could have put a symlink in its way since then, so nothing else counts.
pub fn remove_empty(root: &File, path: &Path) -> Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(());
    };
    let Ok(directory) = open(root, parent, libc::O_PATH | libc::O_DIRECTORY)? else {
        return Ok(());
    };
    let name = c_path(name)?;
    let Ok(stat) = stat_at(directory.as_raw_fd(), &name) else {
        return Ok(());
    };
    let flags = match stat.st_mode & libc::S_IFMT {
        libc::S_IFDIR => libc::AT_REMOVEDIR,
        libc::S_IFREG if stat.st_size == 0 => 0,
        _ => return Ok(()),
    };
    if location(root, &directory)?.as_deref() != Some(parent) {
        return Ok(());
    }
    // SAFETY: a live descriptor and name, and no symlink is followed.
    match check(unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) }) {
        Err(error) if error.raw_os_error() != Some(libc::ENOTEMPTY) => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn only_empty_files_at_their_own_place_are_removed() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-beneath-{}", std::process::id()));
        for path in ["root/a/empty", "root/a/full", "root/b", "victim/empty"] {
            fs::create_dir_all(base.join(path))?;
        }
        for path in ["root/a/full/f", "root/a/file", "root/b/file", "victim/file"] {
            fs::write(base.join(path), "")?;
        }
        fs::write(base.join("root/a/text"), "text")?;
        symlink(base.join("victim"), base.join("root/out"))?;
        symlink("b", base.join("root/near"))?;
        let root = File::open(base.join("root"))?;
        for path in [
            "a/empty",
            "a/full",
            "a/file",
            "a/text",
            "out/empty",
            "out/file",
            "out",
            "near/file",
            "gone/x",
        ] {
            remove_empty(&root, Path::new(path))?;
        }
        for (path, kept) in [
            ("root/a/empty", false),
            ("root/a/full/f", true),
            ("root/a/file", false),
            ("root/a/text", true),
            ("root/b/file", true),
            ("root/out", true),
            ("victim/empty", true),
            ("victim/file", true),
        ] {
            let found = fs::symlink_metadata(base.join(path)).is_ok();
            assert_eq!(found, kept, "{path}");
        }
        Ok(fs::remove_dir_all(base)?)
    }
}
