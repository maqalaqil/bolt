//! Attach directories and single files inside the job's private mount
//! namespace. Every path is pinned by a descriptor before it is used.
use super::{bind, driver, Mount};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
};

// Pin each component without ever following a symlink. A missing directory
// may be created only beneath a writable overlay, never on a bind source.
pub(crate) fn walk(mut dir: File, path: &Path, create: bool) -> Result<File> {
    for part in path.strip_prefix("/")?.iter() {
        let name = CString::new(part.as_encoded_bytes())?;
        let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: name is a single validated component, dir remains open.
        let open = || unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        let mut fd = open();
        if fd < 0 && create && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            // SAFETY: the parent fd is pinned and the name contains no slash.
            if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } < 0 {
                return Err(io::Error::last_os_error().into());
            }
            fd = open();
        }
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: ownership of the fresh descriptor transfers to File exactly once.
        dir = unsafe { File::from_raw_fd(fd) };
    }
    Ok(dir)
}

/// Attach one mount read-only or writable, without the mounts inside it.
pub(crate) fn attach(source: File, target: File, read_only: bool) -> Result<()> {
    let tree = clone_tree(&source, false).context("open_tree")?;
    restrict(&tree, read_only, false, false)?;
    move_tree(&tree, &target)
}

/// Make a detached copy of the mount at `source`.
pub(super) fn clone_tree(source: &File, recursive: bool) -> io::Result<File> {
    let mut flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as u32;
    if recursive {
        flags |= libc::AT_RECURSIVE as u32;
    }
    // SAFETY: a pinned descriptor with an empty C pathname.
    let fd = unsafe { libc::syscall(libc::SYS_open_tree, source.as_raw_fd(), c"".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: open_tree returned a fresh descriptor.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

/// Only add flags, preserving any stricter restrictions on the host.
pub(super) fn restrict(tree: &File, read_only: bool, recursive: bool, private: bool) -> Result<()> {
    let mut attr = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_NODEV | libc::MOUNT_ATTR_NOSUID,
        attr_clr: 0,
        propagation: if private { libc::MS_PRIVATE } else { 0 },
        userns_fd: 0,
    };
    if read_only {
        attr.attr_set |= libc::MOUNT_ATTR_RDONLY;
    }
    let flags = libc::AT_EMPTY_PATH | if recursive { libc::AT_RECURSIVE } else { 0 };
    // SAFETY: attr is initialized and sized according to the Linux UAPI.
    if unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            c"".as_ptr(),
            flags,
            &attr,
            std::mem::size_of_val(&attr),
        )
    } < 0
    {
        return Err(io::Error::last_os_error()).context("mount_setattr (Linux 5.12+ required)");
    }
    Ok(())
}

pub(super) fn move_tree(tree: &File, target: &File) -> Result<()> {
    // SAFETY: both file descriptors stay open until attachment completes.
    if unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            target.as_raw_fd(),
            c"".as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
        )
    } < 0
    {
        return Err(io::Error::last_os_error()).context("move_mount");
    }
    Ok(())
}

pub(super) fn open_child(dir: &File, name: &OsStr, flags: i32) -> Result<File> {
    let name = CString::new(name.as_bytes())?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: the parent is pinned and the name is a single component.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o644) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: ownership of the fresh descriptor transfers to File exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Images use symlinks such as /var/run. Follow them as the container would,
/// so that neither an absolute link nor `..` can lead out of its root.
pub(super) fn open_in_root(root: &File, path: &CStr) -> io::Result<File> {
    // The kernel gives up on `..` while anything on the host is mounted or
    // renamed, which other starting containers do all the time.
    const ATTEMPTS: usize = 1000;
    let mut result = try_open_in_root(root, path);
    for _ in 1..ATTEMPTS {
        match &result {
            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => {
                result = try_open_in_root(root, path);
            }
            _ => break,
        }
    }
    result
}

fn try_open_in_root(root: &File, path: &CStr) -> io::Result<File> {
    // SAFETY: initialized open_how, a live directory and a terminated path.
    unsafe {
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
        how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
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

/// Open the place to mount on. Missing parts are created, below the deepest
/// path that exists, as directories or as one empty file.
fn open_target(root: &File, target: &Path, directory: bool) -> Result<(File, bool)> {
    let parts: Vec<&OsStr> = target.strip_prefix("/")?.iter().collect();
    let mut existing = parts.len();
    let mut current = loop {
        let path = Path::new(".").join(parts[..existing].iter().collect::<PathBuf>());
        match open_in_root(root, &CString::new(path.as_os_str().as_bytes())?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && existing > 0 => existing -= 1,
            result => break result?,
        }
    };
    for (index, name) in parts.iter().enumerate().skip(existing) {
        current = if directory || index + 1 < parts.len() {
            make_directory(&current, name)?
        } else {
            make_file(&current, name)?
        };
    }
    ensure!(
        current.metadata()?.is_dir() == directory,
        if directory {
            "cannot mount a directory onto a file"
        } else {
            "cannot mount a file onto a directory"
        }
    );
    ensure!(
        !reserved(root, &current)?,
        "the target resolves into /proc, /sys or /dev"
    );
    ensure!(
        !is_root(root, &current)?,
        "the target resolves to the container's root, as Docker refuses /"
    );
    Ok((current, existing < parts.len()))
}

/// Whether the image has every target, so that no writable layer is needed
/// to create one. A target inside another mount does not count as missing.
pub fn present(image: &Path, mounts: &[Mount]) -> bool {
    let Ok(root) = File::open(image) else {
        return false;
    };
    mounts.iter().all(|m| {
        let found = CString::new(m.target.as_os_str().as_bytes())
            .is_ok_and(|path| open_in_root(&root, &path).is_ok());
        found
            || mounts
                .iter()
                .any(|outer| outer.target != m.target && m.target.starts_with(&outer.target))
    })
}

// Another container can create the same entry in a shared volume. A symlink
// in that place is refused when the entry is opened.
fn make_directory(dir: &File, name: &OsStr) -> Result<File> {
    let path = CString::new(name.as_bytes())?;
    // SAFETY: the parent fd is pinned and the name contains no slash.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), path.as_ptr(), 0o755) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
    }
    open_child(dir, name, libc::O_PATH | libc::O_DIRECTORY)
}

fn make_file(dir: &File, name: &OsStr) -> Result<File> {
    let create = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
    match open_child(dir, name, create) {
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) =>
        {
            let file = open_child(dir, name, libc::O_PATH)?;
            ensure!(!file.metadata()?.is_symlink(), "the target is a symlink");
            Ok(file)
        }
        result => result,
    }
}

/// A link in the image can name the root itself, for example `VOLUME /data`
/// with `/data -> /`.
fn is_root(root: &File, target: &File) -> Result<bool> {
    let (root, target) = (root.metadata()?, target.metadata()?);
    Ok(root.dev() == target.dev() && root.ino() == target.ino())
}

/// The runtime mounts these over the image later and would hide the mount.
fn reserved(root: &File, target: &File) -> Result<bool> {
    let location = |file: &File| fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let (root, target) = (location(root)?, location(target)?);
    Ok(target.strip_prefix(&root).is_ok_and(|path| {
        ["proc", "sys", "dev"]
            .iter()
            .any(|dir| path.starts_with(dir))
    }))
}

/// Fill empty volumes while the image is still visible at every target.
/// `root` has the files of the image.
pub(crate) fn fill_volumes(store: &Path, root: &File, mounts: &[Mount]) -> Result<()> {
    for m in mounts.iter().filter(|m| m.copy) {
        let Some(name) = m.volume_name() else {
            continue;
        };
        let target = CString::new(m.target.as_os_str().as_bytes())?;
        let image = match open_in_root(root, &target) {
            // Never copy the whole root into a volume; mounting there is refused.
            Ok(image) => Some(image).filter(|f| {
                f.metadata().is_ok_and(|info| info.is_dir()) && !is_root(root, f).unwrap_or(true)
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("opening {:?}", m.target)),
        };
        let volume = match driver::open(store, m)? {
            // A folder that the container may not change stays as it is.
            Some((_, _, folder)) if folder.read_only => continue,
            Some((source, _, _)) => source,
            None => walk(File::open(store)?, &Path::new("/volumes").join(name), false)?,
        };
        super::fill::populate(&volume, image.as_ref())
            .with_context(|| format!("preparing volume {name:?}"))?;
    }
    Ok(())
}

/// The volume's directory, or the folder of the host behind it.
pub(super) fn open_volume(store: &Path, m: &Mount) -> Result<(File, Option<(PathBuf, Mount)>)> {
    let (volume, folder) = match driver::open(store, m)? {
        Some((source, path, folder)) => (source, Some((path, folder))),
        None => {
            let path = Path::new("/volumes").join(&m.source);
            (walk(File::open(store)?, &path, false)?, None)
        }
    };
    let Some(path) = &m.subpath else {
        return Ok((volume, folder));
    };
    // Containers write to the volume, so its links must not lead outside.
    let part = open_in_root(&volume, &CString::new(path.as_os_str().as_bytes())?)
        .with_context(|| format!("opening {path:?} in volume {:?}", m.source))?;
    Ok((part, folder))
}

/// `fresh` is false when a container continues with its own files.
pub fn install(store: &Path, mounts: &[Mount], fresh: bool) -> Result<()> {
    if mounts.is_empty() {
        return Ok(());
    }
    let store = store.canonicalize()?;
    if fresh {
        fill_volumes(&store, &File::open(".")?, mounts)?;
    }
    // A mount inside another one has to follow it, or it would be hidden.
    let mut ordered: Vec<&Mount> = mounts.iter().collect();
    ordered.sort_by_key(|m| m.target.components().count());
    for m in ordered {
        let target = |directory| {
            // Reopen the root each time to see the mounts already in place.
            open_target(&File::open(".")?, &m.target, directory)
                .with_context(|| format!("opening mount target {:?}", m.target))
        };
        if let Some(tmpfs) = m.tmpfs() {
            let (target, created) = target(true)?;
            tmpfs
                .mount(&target, created)
                .with_context(|| format!("mounting at {:?}", m.target))?;
            continue;
        }
        if m.bind().is_some() {
            let (source, path) = bind::open(m, &store)?;
            let (target, _) = target(source.metadata()?.is_dir())?;
            bind::attach(&source, &target, m, &path, &store)
        } else {
            let (source, folder) = open_volume(&store, m)?;
            let (target, _) = target(source.metadata()?.is_dir())?;
            match folder {
                Some((path, folder)) => bind::attach(&source, &target, &folder, &path, &store),
                None => attach(source, target, m.read_only),
            }
        }
        .with_context(|| format!("mounting {:?} at {:?}", m.source, m.target))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn links_with_parents_resolve_while_the_host_renames_files() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-in-root-{}", std::process::id()));
        fs::create_dir_all(base.join("var"))?;
        fs::create_dir_all(base.join("run"))?;
        std::os::unix::fs::symlink("../run", base.join("var/run"))?;
        let root = File::open(&base)?;
        let wanted = fs::metadata(base.join("run"))?.ino();
        let done = AtomicBool::new(false);
        let failed = std::thread::scope(|scope| {
            for name in ["one", "two"] {
                let (base, done) = (&base, &done);
                scope.spawn(move || {
                    let (from, to) = (base.join(name), base.join(format!("{name}-moved")));
                    fs::write(&from, "").unwrap();
                    while !done.load(Ordering::Relaxed) {
                        fs::rename(&from, &to).unwrap();
                        fs::rename(&to, &from).unwrap();
                    }
                });
            }
            let failed = (0..20_000)
                .filter(|_| {
                    let found = open_in_root(&root, c"./var/run").and_then(|f| f.metadata());
                    !found.is_ok_and(|m| m.ino() == wanted)
                })
                .count();
            done.store(true, Ordering::Relaxed);
            failed
        });
        fs::remove_dir_all(&base)?;
        assert_eq!(failed, 0);
        Ok(())
    }

    #[test]
    fn a_target_that_names_the_root_is_refused() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-root-target-{}", std::process::id()));
        fs::create_dir_all(base.join("etc"))?;
        std::os::unix::fs::symlink("/", base.join("data"))?;
        std::os::unix::fs::symlink("..", base.join("etc/up"))?;
        let root = File::open(&base)?;
        let refused = [
            Path::new("/data"),
            Path::new("/etc/up"),
            Path::new("/data/etc/.."),
        ]
        .map(|target| open_target(&root, target, true).is_err());
        let allowed = open_target(&root, Path::new("/etc"), true).is_ok();
        fs::remove_dir_all(&base)?;
        assert_eq!(refused, [true; 3]);
        assert!(allowed);
        Ok(())
    }
}
