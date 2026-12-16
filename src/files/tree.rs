//! A container's files as seen from inside it, without entering it. Every
//! path component is opened by itself and symlinks are read as text, so a
//! name chosen by the container can never lead out of its root.
use std::{
    collections::VecDeque,
    ffi::{CString, OsStr, OsString},
    fs::{self, File, Metadata},
    io::{self, Error, ErrorKind},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::MetadataExt,
        },
    },
    path::{Component, Path, PathBuf},
    rc::Rc,
};

const MAX_LINKS: usize = 40;

pub(super) struct Tree {
    root: Rc<File>,
    read_only: bool,
    mounts: Vec<Mount>,
    /// The filesystems of the root and the mounts. Directories of any other
    /// one, such as /proc, count as empty.
    devices: Vec<u64>,
}

/// A file or directory mounted over the root, at exactly this path.
struct Mount {
    path: PathBuf,
    file: Rc<File>,
    read_only: bool,
}

/// The result of following a path. The last component may be missing.
pub(super) struct Place {
    pub(super) path: PathBuf,
    /// Not set for the root itself.
    pub(super) parent: Option<Rc<File>>,
    pub(super) file: Option<Rc<File>>,
}

impl Tree {
    pub(super) fn new(root: File, read_only: bool) -> io::Result<Self> {
        Ok(Self {
            devices: vec![root.metadata()?.dev()],
            root: Rc::new(root),
            read_only,
            mounts: Vec::new(),
        })
    }

    pub(super) fn mount(&mut self, path: &Path, file: File, read_only: bool) -> io::Result<()> {
        self.devices.push(file.metadata()?.dev());
        self.mounts.push(Mount {
            path: path.to_owned(),
            file: Rc::new(file),
            read_only,
        });
        Ok(())
    }

    /// Where a mount with this target appears, after the links of the image
    /// and the mounts so far. The start of a container creates missing parts.
    pub(super) fn target(&self, path: &Path) -> io::Result<PathBuf> {
        let mut missing: Vec<&OsStr> = Vec::new();
        for existing in path.ancestors() {
            match self.find(existing, true) {
                Err(e) if e.kind() == ErrorKind::NotFound => missing.extend(existing.file_name()),
                found => {
                    let mut target = found?.path;
                    target.extend(missing.iter().rev());
                    return Ok(target);
                }
            }
        }
        Ok(path.to_owned())
    }

    fn mount_of(&self, path: &Path) -> Option<&Mount> {
        let over = self.mounts.iter().filter(|m| path.starts_with(&m.path));
        over.max_by_key(|m| m.path.as_os_str().len())
    }

    pub(super) fn in_mount(&self, path: &Path) -> bool {
        self.mount_of(path).is_some()
    }

    /// Whether the container could write to this resolved path.
    pub(super) fn read_only(&self, path: &Path) -> bool {
        self.mount_of(path).map_or(self.read_only, |m| m.read_only)
    }

    /// The names in a directory that belong to the container.
    pub(super) fn list(&self, dir: &File) -> io::Result<Vec<OsString>> {
        if self.devices.contains(&dir.metadata()?.dev()) {
            names(dir)
        } else {
            Ok(Vec::new())
        }
    }

    pub(super) fn root(&self) -> Rc<File> {
        self.root.clone()
    }

    /// The entry that a process in the container would see under this name.
    pub(super) fn child(&self, dir: &File, path: &Path, name: &OsStr) -> io::Result<Rc<File>> {
        if let Some(mount) = self.mounts.iter().rev().find(|m| m.path == path) {
            return Ok(mount.file.clone());
        }
        open_at(dir, name, libc::O_PATH | libc::O_NOFOLLOW).map(Rc::new)
    }

    /// Follow every symlink on the way, and the last one only on request. A
    /// trailing slash or dot always means the directory behind it.
    pub(super) fn find(&self, path: &Path, follow: bool) -> io::Result<Place> {
        let bytes = path.as_os_str().as_bytes();
        let directory = bytes.ends_with(b"/") || bytes.ends_with(b"/.") || bytes == b".";
        let follow = follow || directory;
        let mut pending: VecDeque<OsString> = components(path);
        let mut place: Vec<(OsString, Rc<File>)> = Vec::new();
        let mut links = 0;
        while let Some(name) = pending.pop_front() {
            if name == ".." {
                place.pop();
                continue;
            }
            let dir = place.last().map_or(&self.root, |(_, dir)| dir).clone();
            let mut full: PathBuf = full_path(&place);
            full.push(&name);
            let file = match self.child(&dir, &full, &name) {
                Err(e) if e.kind() == ErrorKind::NotFound && pending.is_empty() => {
                    return Ok(Place {
                        path: full,
                        parent: Some(dir),
                        file: None,
                    });
                }
                result => result?,
            };
            let kind = file.metadata()?.file_type();
            if kind.is_symlink() && (follow || !pending.is_empty()) {
                links += 1;
                if links > MAX_LINKS {
                    return Err(Error::from_raw_os_error(libc::ELOOP));
                }
                let target = read_link(&file)?;
                if target.is_absolute() {
                    place.clear();
                }
                for part in components(&target).into_iter().rev() {
                    pending.push_front(part);
                }
                continue;
            }
            if !kind.is_dir() && (directory || !pending.is_empty()) {
                return Err(Error::from_raw_os_error(libc::ENOTDIR));
            }
            place.push((name, file));
        }
        let path = full_path(&place);
        let file = place.pop().map(|(_, file)| file);
        Ok(Place {
            path,
            parent: file
                .is_some()
                .then(|| place.last().map_or(&self.root, |(_, dir)| dir).clone()),
            file: Some(file.unwrap_or_else(|| self.root.clone())),
        })
    }
}

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

fn full_path(place: &[(OsString, Rc<File>)]) -> PathBuf {
    Path::new("/").join(place.iter().map(|(name, _)| name).collect::<PathBuf>())
}

pub(super) fn c_name(name: &OsStr) -> io::Result<CString> {
    let single = !name.as_bytes().contains(&b'/') && name != ".." && !name.is_empty();
    if !single {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid file name"));
    }
    Ok(CString::new(name.as_bytes())?)
}

/// Open one entry of a directory. Callers pass `O_NOFOLLOW` or `O_EXCL`.
pub(super) fn open_at(dir: &File, name: &OsStr, flags: i32) -> io::Result<File> {
    let name = c_name(name)?;
    // SAFETY: a live directory, a terminated name and a mode for O_CREAT.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The path under which the kernel gives out this exact file again.
pub(super) fn handle(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

pub(super) fn read_link(link: &File) -> io::Result<PathBuf> {
    let mut target = vec![0; libc::PATH_MAX as usize];
    // SAFETY: an empty name selects the O_PATH symlink itself, and the buffer
    // has the stated length.
    let size = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    if size < 0 {
        return Err(Error::last_os_error());
    }
    target.truncate(size as usize);
    Ok(OsString::from_vec(target).into())
}

pub(super) fn names(dir: &File) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(handle(dir))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// Whiteouts of OverlayFS are character devices with the number zero.
pub(super) fn is_whiteout(meta: &Metadata) -> bool {
    meta.mode() & libc::S_IFMT == libc::S_IFCHR && meta.rdev() == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture(name: &str) -> (Dir, Tree) {
        let path = std::env::temp_dir().join(format!("bolt-tree-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("root/a/b")).unwrap();
        fs::write(path.join("outside"), "secret").unwrap();
        fs::write(path.join("root/a/b/file"), "inside").unwrap();
        let tree = Tree::new(File::open(path.join("root")).unwrap(), false).unwrap();
        (Dir(path), tree)
    }

    fn text(place: &Place) -> String {
        fs::read_to_string(handle(place.file.as_ref().unwrap())).unwrap()
    }

    #[test]
    fn links_never_leave_the_root() {
        let (dir, tree) = fixture("links");
        let root = dir.0.join("root");
        symlink("/a/b", root.join("absolute")).unwrap();
        symlink("../../../../outside", root.join("escape")).unwrap();
        symlink("loop", root.join("loop")).unwrap();
        fs::write(root.join("outside"), "own").unwrap();
        let place = tree.find(Path::new("/absolute/file"), false).unwrap();
        assert_eq!(place.path, Path::new("/a/b/file"));
        assert_eq!(text(&place), "inside");
        let place = tree.find(Path::new("/escape"), true).unwrap();
        assert_eq!(
            (text(&place), place.path),
            ("own".into(), "/outside".into())
        );
        let place = tree.find(Path::new("/../../outside"), true).unwrap();
        assert_eq!(text(&place), "own");
        let error = tree.find(Path::new("/loop"), true).err().unwrap();
        assert_eq!(error.raw_os_error(), Some(libc::ELOOP));
        let place = tree.find(Path::new("/loop"), false).unwrap();
        assert!(place.file.unwrap().metadata().unwrap().is_symlink());
    }

    #[test]
    fn a_slash_requires_a_directory_and_only_the_last_name_may_be_missing() {
        let (_dir, tree) = fixture("missing");
        let code = |path: &str| {
            let error = tree.find(Path::new(path), false).err().unwrap();
            error.raw_os_error().unwrap()
        };
        assert_eq!(code("/a/b/file/"), libc::ENOTDIR);
        assert_eq!(code("/a/b/file/x"), libc::ENOTDIR);
        assert_eq!(code("/none/x"), libc::ENOENT);
        let place = tree.find(Path::new("/a/none"), false).unwrap();
        assert!(place.file.is_none() && place.parent.is_some());
        assert_eq!(place.path, Path::new("/a/none"));
    }

    #[test]
    fn mounts_replace_what_lies_under_them() {
        let (dir, mut tree) = fixture("mounts");
        fs::create_dir(dir.0.join("volume")).unwrap();
        fs::write(dir.0.join("volume/file"), "volume").unwrap();
        let volume = File::open(dir.0.join("volume")).unwrap();
        tree.mount(Path::new("/a/b"), volume, true).unwrap();
        assert!(tree.read_only(Path::new("/a/b/file")) && !tree.read_only(Path::new("/a/bc")));
        assert_eq!(
            text(&tree.find(Path::new("a/b/file"), false).unwrap()),
            "volume"
        );
        let place = tree.find(Path::new("/a/b/.."), false).unwrap();
        assert_eq!(place.path, Path::new("/a"));
        symlink("../a", dir.0.join("root/a/link")).unwrap();
        for (target, found) in [
            ("/a/link/b", "/a/b"),
            ("/a/link/new/file", "/a/new/file"),
            ("/new/file", "/new/file"),
        ] {
            assert_eq!(tree.target(Path::new(target)).unwrap(), Path::new(found));
        }
    }
}
