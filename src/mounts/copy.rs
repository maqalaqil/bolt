//! Copy a directory of an image. Other containers may already use the
//! destination and change it at any time, so every step works on pinned
//! directories and single names and never follows a symlink.
use super::attach::open_child;
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::FileTypeExt, fs::MetadataExt, fs::PermissionsExt},
    },
    path::{Path, PathBuf},
};

pub(super) const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
const NEW_FILE: i32 = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;

pub(super) fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn name(name: &OsStr) -> Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

/// List a directory through its descriptor, also one opened with O_PATH.
pub(super) fn entries(dir: &File) -> io::Result<fs::ReadDir> {
    fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

/// Create a directory, or open the one already there.
pub(super) fn directory(parent: &File, path: &OsStr) -> Result<File> {
    let text = name(path)?;
    // SAFETY: a pinned directory and a single terminated name.
    match check(unsafe { libc::mkdirat(parent.as_raw_fd(), text.as_ptr(), 0o700) }) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => open_child(parent, path, DIRECTORY),
    }
}

#[derive(Default)]
pub(super) struct Copier {
    root: Option<File>,
    path: PathBuf,
    // The first copy of every file that has several names.
    links: HashMap<(u64, u64), (PathBuf, (u64, u64))>,
}

impl Copier {
    pub(super) fn run(source: &File, target: File) -> Result<()> {
        let mut copier = Self {
            root: Some(target.try_clone()?),
            ..Self::default()
        };
        copier.directory(source, &target)
    }

    fn directory(&mut self, source: &File, target: &File) -> Result<()> {
        for entry in entries(source)? {
            let name = entry?.file_name();
            self.path.push(&name);
            self.entry(source, target, &name)
                .with_context(|| format!("copying {:?}", self.path))?;
            self.path.pop();
        }
        // Last, because adding entries changes the time.
        attributes(source, target)
    }

    fn entry(&mut self, source: &File, target: &File, name: &OsStr) -> Result<()> {
        let original = open_child(source, name, libc::O_PATH)?;
        let info = original.metadata()?;
        let kind = info.file_type();
        if kind.is_dir() {
            let copy = directory(target, name)?;
            return self.directory(&open_child(source, name, DIRECTORY)?, &copy);
        }
        if kind.is_symlink() {
            return symlink(&original, &info, target, name);
        }
        if kind.is_file() {
            return self.file(source, &info, target, name);
        }
        if kind.is_fifo() {
            let text = self::name(name)?;
            // SAFETY: a pinned directory and a single terminated name.
            check(unsafe { libc::mkfifoat(target.as_raw_fd(), text.as_ptr(), 0o600) })?;
            let copy = open_child(target, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
            ensure!(copy.metadata()?.file_type().is_fifo(), "entry was replaced");
            let original = open_child(source, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
            return attributes(&original, &copy);
        }
        if kind.is_socket() {
            // It has no meaning without the process that created it.
            return Ok(());
        }
        bail!("device nodes cannot be copied into a volume")
    }

    fn file(&mut self, source: &File, info: &Metadata, target: &File, name: &OsStr) -> Result<()> {
        let key = (info.dev(), info.ino());
        if info.nlink() > 1 {
            if let Some((first, copied)) = self.links.get(&key) {
                return self.link(first, *copied, target, name);
            }
        }
        let mut input = open_child(source, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
        let mut output = open_child(target, name, NEW_FILE)?;
        io::copy(&mut input, &mut output)?;
        attributes(&input, &output)?;
        if info.nlink() > 1 {
            let copy = output.metadata()?;
            self.links
                .insert(key, (self.path.clone(), (copy.dev(), copy.ino())));
        }
        Ok(())
    }

    /// Link only to the very file that was written before.
    fn link(&self, first: &Path, id: (u64, u64), target: &File, name: &OsStr) -> Result<()> {
        let mut file = self
            .root
            .as_ref()
            .context("missing copy root")?
            .try_clone()?;
        for part in first.iter() {
            file = open_child(&file, part, libc::O_PATH)?;
        }
        let info = file.metadata()?;
        ensure!((info.dev(), info.ino()) == id, "entry was replaced");
        let from = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let name = self::name(name)?;
        // SAFETY: the descriptor's own link names the checked file.
        check(unsafe {
            libc::linkat(
                libc::AT_FDCWD,
                from.as_ptr(),
                target.as_raw_fd(),
                name.as_ptr(),
                libc::AT_SYMLINK_FOLLOW,
            )
        })?;
        Ok(())
    }
}

fn symlink(original: &File, info: &Metadata, target: &File, name: &OsStr) -> Result<()> {
    let mut text = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: an empty path reads the pinned link itself into our buffer.
    let length = unsafe {
        libc::readlinkat(
            original.as_raw_fd(),
            c"".as_ptr(),
            text.as_mut_ptr().cast(),
            text.len(),
        )
    };
    let length = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
    text.truncate(length);
    let (text, name) = (CString::new(text)?, self::name(name)?);
    let times = times(info);
    // SAFETY: a pinned directory, single terminated names and live buffers.
    unsafe {
        check(libc::symlinkat(
            text.as_ptr(),
            target.as_raw_fd(),
            name.as_ptr(),
        ))?;
        if (info.uid(), info.gid()) != (0, 0) {
            check(libc::fchownat(
                target.as_raw_fd(),
                name.as_ptr(),
                info.uid(),
                info.gid(),
                libc::AT_SYMLINK_NOFOLLOW,
            ))?;
        }
        check(libc::utimensat(
            target.as_raw_fd(),
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ))?;
    }
    Ok(())
}

fn times(info: &Metadata) -> [libc::timespec; 2] {
    let time = |sec, nsec| libc::timespec {
        tv_sec: sec,
        tv_nsec: nsec,
    };
    [
        time(info.atime(), info.atime_nsec()),
        time(info.mtime(), info.mtime_nsec()),
    ]
}

/// Copy the owner, mode, extended attributes and times, in an order in which
/// no step removes what an earlier one has set.
pub(super) fn attributes(source: &File, target: &File) -> Result<()> {
    let (info, current) = (source.metadata()?, target.metadata()?);
    if (info.uid(), info.gid()) != (current.uid(), current.gid()) {
        // SAFETY: a live descriptor and numeric IDs.
        check(unsafe { libc::fchown(target.as_raw_fd(), info.uid(), info.gid()) })
            .context("setting the owner")?;
    }
    extended(source, target).context("copying extended attributes")?;
    target.set_permissions(fs::Permissions::from_mode(info.mode() & 0o7777))?;
    // SAFETY: a live descriptor and two initialized times.
    check(unsafe { libc::futimens(target.as_raw_fd(), times(&info).as_ptr()) })?;
    Ok(())
}

fn extended(source: &File, target: &File) -> Result<()> {
    let names = read(|buffer, size| {
        // SAFETY: a live descriptor and a buffer of the given size.
        unsafe { libc::flistxattr(source.as_raw_fd(), buffer.cast(), size) }
    })?;
    for name in names.split_inclusive(|byte| *byte == 0) {
        let name = CStr::from_bytes_with_nul(name)?;
        let text = name.to_bytes();
        let wanted = text == b"security.capability"
            || text.starts_with(b"user.") && !text.starts_with(b"user.overlay.");
        if !wanted {
            continue;
        }
        let value = read(|buffer, size| {
            // SAFETY: as above, with a terminated attribute name.
            unsafe { libc::fgetxattr(source.as_raw_fd(), name.as_ptr(), buffer, size) }
        })?;
        // SAFETY: the value is live and passed with its length.
        check(unsafe {
            libc::fsetxattr(
                target.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        })?;
    }
    Ok(())
}

/// Ask for the size first. Most files have no attributes and need one call.
fn read(call: impl Fn(*mut libc::c_void, usize) -> isize) -> io::Result<Vec<u8>> {
    let size = call(std::ptr::null_mut(), 0);
    if size < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EOPNOTSUPP) => Ok(Vec::new()),
            _ => Err(error),
        };
    }
    let mut value = vec![0u8; size as usize];
    if size > 0 {
        let length = call(value.as_mut_ptr().cast(), value.len());
        value.truncate(usize::try_from(length).map_err(|_| io::Error::last_os_error())?);
    }
    Ok(value)
}

/// Move an entry without replacing anything at the destination.
pub(super) fn rename(from: &File, name: &OsStr, to: &File, new: &OsStr) -> Result<()> {
    let (name, new) = (self::name(name)?, self::name(new)?);
    // SAFETY: two pinned directories and single terminated names.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from.as_raw_fd(),
            name.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    check(result as i32)?;
    Ok(())
}

/// Reopen a pinned directory for calls that O_PATH does not allow.
pub(super) fn reopen(dir: &File) -> Result<File> {
    // SAFETY: a live directory and a constant name.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), c".".as_ptr(), DIRECTORY | libc::O_CLOEXEC) };
    check(fd)?;
    // SAFETY: openat returned a fresh descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("bolt-copy-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn attributes_pipes_and_names_are_copied_but_sockets_are_not() -> Result<()> {
        let base = folder("kinds");
        let (from, to) = (base.join("from"), base.join("to"));
        fs::create_dir_all(from.join("a b/c"))?;
        fs::create_dir(&to)?;
        fs::write(from.join("a b/c/file"), b"text")?;
        fs::set_permissions(from.join("a b/c/file"), fs::Permissions::from_mode(0o401))?;
        let pipe = name(from.join("pipe").as_os_str())?;
        // SAFETY: a terminated path in our own folder.
        check(unsafe { libc::mkfifo(pipe.as_ptr(), 0o620) })?;
        let _listener = std::os::unix::net::UnixListener::bind(from.join("socket"))?;
        let file = File::open(from.join("a b/c/file"))?;
        // SAFETY: a live descriptor, a terminated name and a live value.
        let stored = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.note".as_ptr(),
                b"kept".as_ptr().cast(),
                4,
                0,
            )
        };
        Copier::run(&File::open(&from)?, File::open(&to)?)?;
        assert!(to.join("pipe").metadata()?.file_type().is_fifo());
        assert!(!to.join("socket").exists());
        let copy = File::open(to.join("a b/c/file"))?;
        assert_eq!(copy.metadata()?.mode() & 0o7777, 0o401);
        assert_eq!(copy.metadata()?.mtime_nsec(), file.metadata()?.mtime_nsec());
        // Some filesystems have no such attributes.
        if stored == 0 {
            let mut value = [0u8; 8];
            // SAFETY: as above, with a buffer of the given size.
            let length = unsafe {
                libc::fgetxattr(
                    copy.as_raw_fd(),
                    c"user.note".as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                )
            };
            assert_eq!((length, &value[..4]), (4, &b"kept"[..]));
        }
        fs::remove_dir_all(base)?;
        Ok(())
    }

    #[test]
    fn a_link_in_the_destination_is_never_followed() -> Result<()> {
        let base = folder("links");
        let (from, outside) = (base.join("from"), base.join("outside"));
        let (one, two) = (base.join("one"), base.join("two"));
        for path in [&from, &one, &two, &outside] {
            fs::create_dir(path)?;
        }
        fs::create_dir(from.join("folder"))?;
        fs::write(from.join("folder/file"), b"new")?;
        fs::write(from.join("other"), b"new")?;
        fs::write(outside.join("other"), b"old")?;
        symlink(&outside, one.join("folder"))?;
        symlink(outside.join("other"), two.join("other"))?;
        for to in [&one, &two] {
            assert!(Copier::run(&File::open(&from)?, File::open(to)?).is_err());
        }
        assert_eq!(fs::read(outside.join("other"))?, b"old");
        assert_eq!(fs::read_dir(&outside)?.count(), 1);
        fs::remove_dir_all(base)?;
        Ok(())
    }
}
