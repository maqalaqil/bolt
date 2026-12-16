//! Extract a tar stream below one directory of a container.
use super::tree::{self, Tree};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{CStr, CString, OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, Read},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
    rc::Rc,
};
use tar::{Archive, Entry, EntryType};

const ATTRIBUTES: &str = "SCHILY.xattr.";

#[derive(Default)]
pub(super) struct Options {
    /// Refuse to replace a directory with another kind of file, and back.
    pub(super) keep_kinds: bool,
    /// Give every file to this user instead of the one in the archive.
    pub(super) owner: Option<(u32, u32)>,
    /// Unpack outside a container, without rights over other users' files or
    /// extended attributes.
    pub(super) host: bool,
    /// Use this name in place of the first part of every name.
    pub(super) rename: Option<OsString>,
}

pub(super) fn unpack(
    input: impl Read,
    tree: &Tree,
    destination: &Path,
    options: &Options,
) -> Result<()> {
    let mut input = BufReader::with_capacity(64 << 10, input);
    let start = input.fill_buf()?;
    if start.is_empty() {
        return Ok(());
    }
    let input: Box<dyn Read> = if start.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::bufread::MultiGzDecoder::new(input))
    } else {
        Box::new(input)
    };
    let mut archive = Archive::new(input);
    let mut state = Progress::default();
    for entry in archive.entries()? {
        let mut entry = entry.context("invalid archive")?;
        let name = entry.path().context("invalid archive")?;
        let name = renamed(&name, options);
        extract(&mut entry, &name, tree, destination, options, &mut state)
            .with_context(|| format!("extracting {name:?}"))?;
    }
    while let Some((dir, times, mode)) = state.directories.pop() {
        if let Some(mode) = mode {
            set_mode(&dir, mode)?;
        }
        set_times(&dir, &times)?;
    }
    Ok(())
}

fn renamed(name: &Path, options: &Options) -> PathBuf {
    let Some(first) = &options.rename else {
        return name.to_owned();
    };
    let mut parts = name.components();
    parts.next();
    let rest = parts.as_path();
    if rest.as_os_str().is_empty() {
        first.into()
    } else {
        Path::new(first).join(rest)
    }
}

type Times = [libc::timespec; 2];

/// An open directory and its path without any links.
type Directory = (Rc<File>, PathBuf);

#[derive(Default)]
struct Progress {
    /// Every extracted entry changes the time of its directory again, and a
    /// read-only one accepts entries only before it gets its final mode.
    directories: Vec<(Rc<File>, Times, Option<u32>)>,
    /// Most entries lie next to the one before them.
    parent: Option<(PathBuf, Directory)>,
}

impl Progress {
    fn parent(&mut self, tree: &Tree, path: &Path) -> Result<Directory> {
        match &self.parent {
            Some((at, dir)) if at == path => Ok(dir.clone()),
            _ => {
                let dir = parents(tree, path)?;
                self.parent = Some((path.to_owned(), dir.clone()));
                Ok(dir)
            }
        }
    }

    /// The remembered directory can be inside the one that is removed.
    fn remove(&mut self, dir: &File, name: &OsStr) -> Result<()> {
        self.parent = None;
        remove(dir, name)
    }
}

fn extract(
    entry: &mut Entry<'_, impl Read>,
    name: &Path,
    tree: &Tree,
    destination: &Path,
    options: &Options,
    state: &mut Progress,
) -> Result<()> {
    let kind = entry.header().entry_type();
    if matches!(kind, EntryType::XGlobalHeader) {
        return Ok(());
    }
    let target = inside(destination, name)?;
    let times = times(entry)?;
    let uid = u32::try_from(entry.header().uid()?)?;
    let gid = u32::try_from(entry.header().gid()?)?;
    let owner = options.owner.unwrap_or((uid, gid));
    let mode = entry.header().mode()? & 0o7777;
    let Some(last) = target.file_name().map(OsStr::to_owned) else {
        // The archive may describe the directory itself.
        return Ok(());
    };
    let (parent, at) = state.parent(tree, target.parent().context("invalid name")?)?;
    let target = at.join(&last);
    ensure!(
        !tree.read_only(&target),
        "{target:?} is on a read-only mount"
    );
    let existing = match tree.child(&parent, &target, &last) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        result => Some(result?),
    };
    let was_dir = match &existing {
        Some(file) => Some(file.metadata()?.is_dir()),
        None => None,
    };
    if let (true, Some(was_dir)) = (options.keep_kinds, was_dir) {
        ensure!(
            !was_dir || kind.is_dir(),
            "cannot overwrite directory {last:?} with non-directory"
        );
        ensure!(
            was_dir || !kind.is_dir(),
            "cannot overwrite non-directory {last:?} with directory"
        );
    }
    let file = if kind.is_dir() {
        match existing {
            Some(dir) if was_dir == Some(true) => dir,
            other => {
                if other.is_some() {
                    state.remove(&parent, &last)?;
                }
                make(&parent, &last, libc::S_IFDIR, 0)?;
                tree.child(&parent, &target, &last)?
            }
        }
    } else {
        if existing.is_some() {
            state.remove(&parent, &last)?;
        }
        let link = || -> Result<PathBuf> {
            let link = entry.link_name()?.context("missing link target")?;
            Ok(link.into_owned())
        };
        match kind {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
                let mut output = tree::open_at(&parent, &last, flags)?;
                io::copy(entry, &mut output)?;
                Rc::new(output)
            }
            EntryType::Link => {
                let source = inside(destination, &renamed(&link()?, options))?;
                let place = tree.find(&source, false)?;
                let from = place.parent.context("invalid link target")?;
                let name = tree::c_name(source.file_name().context("invalid link target")?)?;
                let last = tree::c_name(&last)?;
                // SAFETY: live directories and terminated names.
                check(unsafe {
                    libc::linkat(
                        from.as_raw_fd(),
                        name.as_ptr(),
                        parent.as_raw_fd(),
                        last.as_ptr(),
                        0,
                    )
                })?;
                // It shares the attributes of the file that it links to.
                return Ok(());
            }
            EntryType::Symlink => {
                let text = CString::new(link()?.as_os_str().as_bytes())?;
                let name = tree::c_name(&last)?;
                // SAFETY: a live directory and terminated strings.
                check(unsafe {
                    libc::symlinkat(text.as_ptr(), parent.as_raw_fd(), name.as_ptr())
                })?;
                tree.child(&parent, &target, &last)?
            }
            EntryType::Fifo => {
                make(&parent, &last, libc::S_IFIFO, 0)?;
                tree.child(&parent, &target, &last)?
            }
            EntryType::Char | EntryType::Block => {
                bail!("a rootless container cannot have device files")
            }
            other => bail!("unsupported entry type {other:?}"),
        }
    };
    let late = options.host && kind.is_dir();
    let first = if late { mode | 0o700 } else { mode };
    attributes(entry, &file, owner, first, kind, !options.host)?;
    if kind.is_dir() {
        state.directories.push((file, times, late.then_some(mode)));
    } else {
        set_times(&file, &times)?;
    }
    Ok(())
}

fn attributes(
    entry: &mut Entry<'_, impl Read>,
    file: &File,
    (uid, gid): (u32, u32),
    mode: u32,
    kind: EntryType,
    extended: bool,
) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: a live descriptor. An empty name selects exactly this file.
    check(unsafe {
        libc::fchownat(
            fd,
            c"".as_ptr(),
            uid,
            gid,
            libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
        )
    })
    .with_context(|| format!("giving the file to user {uid}:{gid}"))?;
    if matches!(kind, EntryType::Symlink) {
        return Ok(());
    }
    // After chown, which clears the set-user-ID bit.
    set_mode(file, mode)?;
    if !extended {
        return Ok(());
    }
    let path = CString::new(tree::handle(file).as_os_str().as_bytes())?;
    let Some(extensions) = entry.pax_extensions()? else {
        return Ok(());
    };
    for extension in extensions {
        let extension = extension?;
        let Some(name) = extension
            .key()
            .ok()
            .and_then(|k| k.strip_prefix(ATTRIBUTES))
        else {
            continue;
        };
        // OverlayFS keeps its own notes under this prefix.
        if name.starts_with("user.overlay.") {
            continue;
        }
        let value = extension.value_bytes();
        let name = CString::new(name)?;
        // SAFETY: terminated names and a value of the stated length.
        let code = unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        check(code).with_context(|| format!("setting {name:?}"))?;
    }
    Ok(())
}

fn set_mode(file: &File, mode: u32) -> Result<()> {
    let path = CString::new(tree::handle(file).as_os_str().as_bytes())?;
    // SAFETY: the kernel's own name for this open file.
    check(unsafe { libc::chmod(path.as_ptr(), mode) })
}

/// The absolute path of an entry. It may not name anything above the target.
fn inside(destination: &Path, name: &Path) -> Result<PathBuf> {
    let mut path = destination.to_owned();
    let mut depth = 0;
    for part in name.components() {
        match part {
            Component::Normal(part) => {
                path.push(part);
                depth += 1;
            }
            Component::ParentDir => {
                ensure!(depth > 0, "invalid entry name {name:?}");
                path.pop();
                depth -= 1;
            }
            _ => {}
        }
    }
    Ok(path)
}

/// Open the directory of an entry and create what the archive left out.
fn parents(tree: &Tree, path: &Path) -> Result<Directory> {
    let mut dir = tree.root();
    let mut at = PathBuf::from("/");
    for name in path.iter().skip(1) {
        let mut place = tree.find(&at.join(name), true)?;
        if place.file.is_none() {
            let parent = place.parent.as_ref().context("missing directory")?;
            let name = place.path.file_name().context("missing directory")?;
            ensure!(
                !tree.read_only(&place.path),
                "{:?} is on a read-only mount",
                place.path
            );
            make(parent, name, libc::S_IFDIR, 0o755)?;
            place = tree.find(&place.path, true)?;
        }
        dir = place.file.context("missing directory")?;
        ensure!(
            dir.metadata()?.is_dir(),
            "{:?} is not a directory",
            place.path
        );
        at = place.path;
    }
    Ok((dir, at))
}

fn make(dir: &File, name: &OsStr, kind: u32, mode: u32) -> Result<()> {
    let name = tree::c_name(name)?;
    // SAFETY: a live directory and a terminated name.
    check(unsafe {
        if kind == libc::S_IFDIR {
            libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode)
        } else {
            libc::mknodat(dir.as_raw_fd(), name.as_ptr(), kind | mode, 0)
        }
    })
}

/// Remove an entry and everything in it, without following any link.
fn remove(dir: &File, name: &OsStr) -> Result<()> {
    let path = tree::handle(dir).join(name);
    if std::fs::symlink_metadata(&path)?.is_dir() {
        std::fs::remove_dir_all(&path)?;
    } else {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

fn times(entry: &mut Entry<'_, impl Read>) -> Result<Times> {
    let mut seconds = entry.header().mtime()? as i64;
    let mut nanos = 0;
    if let Some(extensions) = entry.pax_extensions()? {
        for extension in extensions.flatten() {
            if let (Ok("mtime"), Ok(value)) = (extension.key(), extension.value()) {
                let (whole, rest) = value.split_once('.').unwrap_or((value, ""));
                seconds = whole.parse()?;
                nanos = format!("{rest:0<9.9}").parse()?;
            }
        }
    }
    let time = libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanos,
    };
    Ok([time, time])
}

fn set_times(file: &File, times: &Times) -> Result<()> {
    let empty: &CStr = c"";
    // SAFETY: a live descriptor, which the empty name selects, and two times.
    let direct = unsafe {
        libc::utimensat(
            file.as_raw_fd(),
            empty.as_ptr(),
            times.as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if direct == 0 || file.metadata()?.mode() & libc::S_IFMT == libc::S_IFLNK {
        // Before Linux 5.8 the time of a symlink cannot be set this way.
        return Ok(());
    }
    let path = CString::new(tree::handle(file).as_os_str().as_bytes())?;
    // SAFETY: the kernel's own name for this open file, and two times.
    check(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) })
}

fn check(code: i32) -> Result<()> {
    if code < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renaming_replaces_only_the_first_part() {
        let options = Options {
            rename: Some("new".into()),
            ..Options::default()
        };
        for (name, expected) in [
            ("a", "new"),
            ("a/", "new"),
            ("./b/c", "new/b/c"),
            (".", "new"),
        ] {
            assert_eq!(renamed(Path::new(name), &options), Path::new(expected));
        }
        assert_eq!(
            renamed(Path::new("a/b"), &Options::default()),
            Path::new("a/b")
        );
    }
}
