//! Extract image layers below a pinned directory. Every path is resolved
//! inside that directory by the kernel, so a hostile archive cannot leave it.
//! Owners, special mode bits and capabilities are recorded, not applied.
use super::{
    lookup::open_at,
    owners::{self, Owner},
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
};

const SPECIAL: u32 = 0o7000;

struct Directory {
    mode: u32,
    mtime: u64,
}

/// Where the runtime mounts something in every container.
const MOUNT_POINTS: [&str; 3] = ["proc", "dev", "sys"];

/// What a single extracted layer leaves open until the layers below it are
/// known.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Loose {
    /// Directories that the archive uses without describing them. They take
    /// their attributes from a lower layer.
    implied: BTreeSet<PathBuf>,
    /// The archive has an entry for the root. Without one the root is 0755.
    root: bool,
    /// It hides something in lower layers.
    hides: bool,
    /// It refers to files that only a lower layer can have.
    foreign: bool,
}

/// A tree under a separate layer.
pub(crate) struct Below {
    pub root: File,
    /// From its ownership record.
    pub mode: u32,
}

impl Loose {
    /// The tree lacks something, so it cannot become a layer.
    pub fn incomplete(&self) -> bool {
        self.foreign
    }

    /// True if OverlayFS shows the same files that extraction on top of these
    /// trees would give. Lowest tree first.
    pub fn fits(&self, below: &[Below]) -> Result<bool> {
        if below.is_empty() {
            // Nothing is below, so markers must not be there at all.
            return Ok(!self.hides && !self.foreign);
        }
        if self.foreign {
            return Ok(false);
        }
        for tree in below {
            for path in &self.implied {
                match open_below(&tree.root, path, libc::O_PATH | libc::O_NOFOLLOW) {
                    Ok(_) => return Ok(false),
                    Err(e) if is(&e, libc::ENOENT) || is(&e, libc::ENOTDIR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            if !self.root && tree.mode != 0o755 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Markers that OverlayFS understands instead of deleted files.
#[derive(Default)]
struct Markers {
    loose: Loose,
    whiteouts: HashSet<PathBuf>,
    opaque: BTreeSet<PathBuf>,
}

pub(crate) struct Tree {
    root: File,
    /// Set for a layer that stays apart from those below it.
    markers: Option<Markers>,
    /// The last parent directory. Archives list files directory by directory.
    parent: Option<(PathBuf, OwnedFd)>,
    directories: BTreeMap<PathBuf, Directory>,
    owners: BTreeMap<PathBuf, Owner>,
    root_mode: u32,
    /// Paths added by the current layer. Its whiteouts apply to older layers
    /// only. Unused in the first one.
    fresh: Option<HashSet<PathBuf>>,
    first: bool,
    buffer: Vec<u8>,
    skipped: u64,
    size: u64,
}

fn text(path: &Path) -> Result<CString> {
    let bytes = path.as_os_str().as_bytes();
    Ok(CString::new(if bytes.is_empty() { b"." } else { bytes })?)
}

fn cstring(name: &OsStr) -> Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

fn check(code: i32) -> io::Result<()> {
    if code < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn times(seconds: u64) -> [libc::timespec; 2] {
    let time = libc::timespec {
        tv_sec: i64::try_from(seconds).unwrap_or(i64::MAX) as _,
        tv_nsec: 0,
    };
    [time, time]
}

fn is(e: &io::Error, code: i32) -> bool {
    e.raw_os_error() == Some(code)
}

/// Normal components only. None for a path that tries to go up.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::ParentDir => return None,
            _ => {}
        }
    }
    Some(clean)
}

fn forget<T>(map: &mut BTreeMap<PathBuf, T>, path: &Path) {
    let below: Vec<_> = map
        .range(path.to_owned()..)
        .take_while(|(key, _)| key.starts_with(path))
        .map(|(key, _)| key.clone())
        .collect();
    for key in below {
        map.remove(&key);
    }
}

/// Open inside a tree. The kernel keeps every link inside it too.
fn open_below(root: &File, path: &Path, flags: i32) -> io::Result<OwnedFd> {
    let path = text(path).map_err(io::Error::other)?;
    // Links in the archive may name absolute paths of the image.
    let resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_MAGICLINKS;
    open_at(root, &path, flags, resolve).map(OwnedFd::from)
}

/// File systems store whole blocks of this size.
const BLOCK: u64 = 4096;

impl Tree {
    /// The directory must exist and be empty. Files get their exact mode, so
    /// the caller sets a zero umask meanwhile.
    pub fn new(root: &Path) -> Result<Self> {
        Ok(Self {
            root: File::open(root)?,
            parent: None,
            directories: BTreeMap::new(),
            owners: BTreeMap::new(),
            root_mode: 0o755,
            fresh: None,
            first: true,
            buffer: vec![0; 256 * 1024],
            skipped: 0,
            size: 0,
            markers: None,
        })
    }

    /// For one layer by itself, in the form of an OverlayFS lower directory.
    pub fn layer(root: &Path) -> Result<Self> {
        let mut tree = Self::new(root)?;
        tree.markers = Some(Markers::default());
        tree.first = false;
        Ok(tree)
    }

    fn open(&self, path: &Path) -> io::Result<OwnedFd> {
        open_below(&self.root, path, libc::O_PATH | libc::O_DIRECTORY)
    }

    /// Open a directory, creating missing ones as Docker does.
    fn ensure_directory(&mut self, path: &Path) -> Result<OwnedFd> {
        match self.open(path) {
            Ok(fd) => return Ok(fd),
            Err(e) if is(&e, libc::ENOENT) => {}
            // A file of an older layer stands where a directory belongs.
            Err(e) if is(&e, libc::ENOTDIR) && !path.as_os_str().is_empty() => {}
            Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
        }
        let (above, name) = split(path)?;
        let parent = self.ensure_directory(&above)?;
        let name = cstring(&name)?;
        let make = || {
            // SAFETY: a live directory and a terminated name.
            check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) })
        };
        if let Err(e) = make() {
            ensure!(is(&e, libc::EEXIST), e);
            self.remove(path)?;
            make()?;
            if let Some(markers) = &mut self.markers {
                // A whiteout, or a link to a directory of a lower layer.
                if markers.whiteouts.remove(path) {
                    markers.opaque.insert(path.to_owned());
                } else {
                    markers.loose.foreign = true;
                }
            }
        }
        if let Some(markers) = &mut self.markers {
            markers.loose.implied.insert(path.to_owned());
        }
        self.mark(path);
        self.open(path)
            .with_context(|| format!("creating {}", path.display()))
    }

    fn parent(&mut self, path: &Path) -> Result<i32> {
        if !matches!(&self.parent, Some((open, _)) if open == path) {
            let fd = self.ensure_directory(path)?;
            self.parent = Some((path.to_owned(), fd));
        }
        Ok(self.parent.as_ref().unwrap().1.as_raw_fd())
    }

    fn mark(&mut self, path: &Path) {
        if let Some(fresh) = &mut self.fresh {
            fresh.insert(path.to_owned());
        }
    }

    /// Delete an entry of any kind and everything recorded about it.
    fn remove(&mut self, path: &Path) -> Result<()> {
        self.parent = None;
        let (above, name) = split(path)?;
        let parent = match self.open(&above) {
            Ok(fd) => fd,
            Err(e) if is(&e, libc::ENOENT) || is(&e, libc::ENOTDIR) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        remove_at(parent.as_raw_fd(), &cstring(&name)?)
            .with_context(|| format!("removing {}", path.display()))?;
        forget(&mut self.owners, path);
        forget(&mut self.directories, path);
        if let Some(markers) = &mut self.markers {
            markers.loose.implied.retain(|p| !p.starts_with(path));
            markers.opaque.retain(|p| !p.starts_with(path));
        }
        Ok(())
    }

    /// Hide a path of lower layers. Creating this device needs no privilege.
    fn hide(&mut self, above: &Path, target: &Path) -> Result<()> {
        let fresh = self.fresh.as_ref().is_some_and(|f| f.contains(target));
        let markers = self.markers.as_mut().context("not a separate layer")?;
        markers.loose.hides = true;
        if fresh {
            // Replaced by this layer. A directory must not merge.
            markers.opaque.insert(target.to_owned());
            return Ok(());
        }
        if !markers.whiteouts.insert(target.to_owned()) {
            return Ok(());
        }
        let (_, name) = split(target)?;
        let name = cstring(&name)?;
        let parent = self.parent(above)?;
        // SAFETY: a live directory and a terminated name.
        check(unsafe { libc::mknodat(parent, name.as_ptr(), libc::S_IFCHR, 0) })
            .context("creating a whiteout")
    }

    /// Set the marks of directories that hide everything below them.
    fn seal(&mut self) -> Result<Loose> {
        let Some(mut markers) = self.markers.take() else {
            return Ok(Loose::default());
        };
        // A whiteout must not hide the mount points that every image has,
        // and a record of this layer needs readable names.
        markers.loose.foreign |= MOUNT_POINTS
            .iter()
            .any(|name| markers.whiteouts.contains(Path::new(name)))
            || markers.loose.implied.iter().any(|p| p.to_str().is_none());
        for path in &markers.opaque {
            let directory = match open_below(&self.root, path, libc::O_RDONLY | libc::O_DIRECTORY) {
                Ok(fd) => fd,
                // Replaced by something that never merges.
                Err(e) if is(&e, libc::ENOTDIR) || is(&e, libc::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            };
            // SAFETY: a live descriptor, a terminated name and one byte.
            check(unsafe {
                libc::fsetxattr(
                    directory.as_raw_fd(),
                    c"user.overlay.opaque".as_ptr(),
                    c"y".as_ptr().cast(),
                    1,
                    0,
                )
            })
            .context("marking an opaque directory")?;
        }
        Ok(markers.loose)
    }

    /// Hide everything that older layers put into a directory.
    fn clear(&mut self, path: &Path) -> Result<()> {
        let directory = match self.open(path) {
            Ok(fd) => fd,
            Err(e) if is(&e, libc::ENOENT) || is(&e, libc::ENOTDIR) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for name in names(directory.as_raw_fd())? {
            let child = path.join(OsStr::from_bytes(name.as_bytes()));
            if !self.fresh.as_ref().is_some_and(|f| f.contains(&child)) {
                self.remove(&child)?;
            }
        }
        Ok(())
    }

    /// Apply one uncompressed layer on top of the previous ones.
    pub fn apply(&mut self, reader: impl Read) -> Result<()> {
        if !self.first || self.markers.is_some() {
            self.fresh = Some(HashSet::new());
        }
        self.first = false;
        let mut archive = tar::Archive::new(reader);
        for entry in archive.entries()? {
            let mut entry = entry?;
            let raw = entry.path()?.into_owned();
            let Some(path) = normalize(&raw) else {
                continue;
            };
            self.entry(&mut entry, &path)
                .with_context(|| format!("extracting {}", path.display()))?;
        }
        // Anything after the end marker still counts for the digest.
        io::copy(&mut archive.into_inner(), &mut io::sink())?;
        self.parent = None;
        Ok(())
    }

    fn entry(&mut self, entry: &mut tar::Entry<impl Read>, path: &Path) -> Result<()> {
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            return Ok(());
        }
        let mode = entry.header().mode()?;
        let mtime = entry.header().mtime()?;
        if path.as_os_str().is_empty() {
            if kind.is_dir() {
                self.root_mode = mode & 0o777;
                if let Some(markers) = &mut self.markers {
                    markers.loose.root = true;
                }
                let owner = owners::of(entry, mode & SPECIAL)?;
                self.record(Path::new("."), owner);
            }
            return Ok(());
        }
        let (above, name) = split(path)?;
        if let Some(hidden) = name.as_bytes().strip_prefix(b".wh.") {
            return match hidden {
                b".wh..opq" if self.markers.is_some() => {
                    self.parent(&above)?;
                    let markers = self.markers.as_mut().unwrap();
                    markers.loose.hides = true;
                    // OverlayFS always merges the roots.
                    markers.loose.foreign |= above.as_os_str().is_empty();
                    markers.opaque.insert(above);
                    Ok(())
                }
                b".wh..opq" => self.clear(&above),
                // Bookkeeping of the retired aufs driver.
                _ if hidden.starts_with(b".wh.") => Ok(()),
                b"" | b"." | b".." => bail!("invalid whiteout"),
                _ => {
                    let target = above.join(OsStr::from_bytes(hidden));
                    if self.markers.is_some() {
                        return self.hide(&above, &target);
                    }
                    if self.fresh.as_ref().is_none_or(|f| f.contains(&target)) {
                        return Ok(());
                    }
                    self.remove(&target)
                }
            };
        }
        let parent = self.parent(&above)?;
        let target = cstring(&name)?;
        if kind.is_dir() {
            // Keep the launcher's access until all children are in place.
            let early = (mode & 0o777) | 0o700;
            // SAFETY: a live directory and a terminated name.
            let made = check(unsafe { libc::mkdirat(parent, target.as_ptr(), early) });
            if let Err(e) = made {
                ensure!(is(&e, libc::EEXIST), e);
                // Merge with a directory. Replace anything else.
                if lstat(parent, &target)? & libc::S_IFMT != libc::S_IFDIR {
                    self.remove(path)?;
                    if let Some(markers) = &mut self.markers {
                        if markers.whiteouts.remove(path) {
                            markers.opaque.insert(path.to_owned());
                        }
                    }
                    let parent = self.parent(&above)?;
                    // SAFETY: as above.
                    check(unsafe { libc::mkdirat(parent, target.as_ptr(), early) })?;
                } else {
                    chmod_directory(parent, &target, early)?;
                }
            }
            if let Some(markers) = &mut self.markers {
                markers.loose.implied.remove(path);
            }
            self.directories.insert(
                path.to_owned(),
                Directory {
                    mode: mode & 0o777,
                    mtime,
                },
            );
            let owner = owners::of(entry, mode & SPECIAL)?;
            self.record(path, owner);
            self.mark(path);
            return Ok(());
        }
        if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            let capability = owners::file_capability(entry)?;
            let file = self.create(path, &above, &target, |parent| {
                // SAFETY: a live directory and a terminated name.
                let fd = unsafe {
                    libc::openat(
                        parent,
                        target.as_ptr(),
                        libc::O_WRONLY
                            | libc::O_CREAT
                            | libc::O_EXCL
                            | libc::O_NOFOLLOW
                            | libc::O_CLOEXEC,
                        mode & 0o777,
                    )
                };
                check(fd)?;
                // SAFETY: openat returned a new descriptor.
                Ok(unsafe { File::from_raw_fd(fd) })
            })?;
            let mut left = entry.size();
            while left > 0 {
                let want = self
                    .buffer
                    .len()
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                let count = entry.read(&mut self.buffer[..want])?;
                ensure!(count > 0, "archive ends inside a file");
                (&file).write_all(&self.buffer[..count])?;
                left -= count as u64;
            }
            self.size += entry.size().next_multiple_of(BLOCK);
            // SAFETY: a live descriptor and two initialized times.
            check(unsafe { libc::futimens(file.as_raw_fd(), times(mtime).as_ptr()) })?;
            let mut owner = owners::of(entry, mode & SPECIAL)?;
            owner.3 = capability;
            self.record(path, owner);
        } else if kind.is_hard_link() {
            let source = entry.link_name()?.context("hard link without a target")?;
            let source = normalize(&source).context("hard link leaves the image")?;
            if let Some(markers) = &mut self.markers {
                if !self.fresh.as_ref().is_some_and(|f| f.contains(&source)) {
                    markers.loose.foreign = true;
                    return Ok(());
                }
            }
            let (from, from_name) = split(&source)?;
            let from = self
                .open(&from)
                .with_context(|| format!("hard link to missing {}", source.display()))?;
            let from_name = cstring(&from_name)?;
            self.create(path, &above, &target, |parent| {
                // SAFETY: live directories and terminated names.
                check(unsafe {
                    libc::linkat(
                        from.as_raw_fd(),
                        from_name.as_ptr(),
                        parent,
                        target.as_ptr(),
                        0,
                    )
                })
            })
            .with_context(|| format!("hard link to {}", source.display()))?;
            // All links share the owner recorded for the first name.
            self.owners.remove(path);
        } else if kind.is_symlink() {
            let link = entry.link_name_bytes().context("link without a target")?;
            let link = CString::new(link.into_owned())?;
            self.create(path, &above, &target, |parent| {
                // SAFETY: a live directory and terminated strings.
                unsafe {
                    check(libc::symlinkat(link.as_ptr(), parent, target.as_ptr()))?;
                    check(libc::utimensat(
                        parent,
                        target.as_ptr(),
                        times(mtime).as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    ))
                }
            })?;
            let owner = owners::of(entry, 0)?;
            self.record(path, owner);
        } else if kind.is_fifo() {
            self.create(path, &above, &target, |parent| {
                // SAFETY: a live directory and a terminated name.
                check(unsafe {
                    libc::mknodat(parent, target.as_ptr(), libc::S_IFIFO | (mode & 0o777), 0)
                })
            })?;
            let owner = owners::of(entry, mode & SPECIAL)?;
            self.record(path, owner);
        } else {
            // Device nodes need real root. Containers get their own /dev.
            self.skipped += 1;
            return Ok(());
        }
        self.mark(path);
        Ok(())
    }

    /// Create a non-directory, replacing whatever an older entry left there.
    fn create<T>(
        &mut self,
        path: &Path,
        above: &Path,
        _name: &CString,
        make: impl Fn(i32) -> io::Result<T>,
    ) -> Result<T> {
        let parent = self.parent(above)?;
        match make(parent) {
            Err(e) if is(&e, libc::EEXIST) => {
                self.remove(path)?;
                if let Some(markers) = &mut self.markers {
                    markers.whiteouts.remove(path);
                }
                let parent = self.parent(above)?;
                Ok(make(parent)?)
            }
            result => Ok(result?),
        }
    }

    fn record(&mut self, path: &Path, owner: Owner) {
        if owner.0 == 0 && owner.1 == 0 && owner.2 == 0 && owner.3.is_empty() {
            self.owners.remove(path);
        } else {
            self.owners.insert(path.to_owned(), owner);
        }
    }

    /// Mount points that every container needs. Images without a shell or
    /// an operating system often leave them out.
    pub fn complete(&mut self) -> Result<()> {
        for name in MOUNT_POINTS {
            let path = Path::new(name);
            match self.open(path) {
                Err(e) if is(&e, libc::ENOENT) => drop(self.ensure_directory(path)?),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return Err(e).with_context(|| format!("opening /{name}"));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// About how much disk space the content takes. Files that a later layer
    /// replaced still count.
    pub fn size(&self) -> u64 {
        self.size + self.directories.len() as u64 * BLOCK
    }

    /// Set directory modes and times, deepest first, and write the index.
    pub fn finish(mut self, index: &Path) -> Result<Loose> {
        self.parent = None;
        let loose = self.seal()?;
        for (path, directory) in std::mem::take(&mut self.directories).into_iter().rev() {
            let (above, name) = split(&path)?;
            let parent = self.parent(&above)?;
            let name = cstring(&name)?;
            // SAFETY: a live directory, a terminated name, initialized times.
            unsafe {
                check(libc::utimensat(
                    parent,
                    name.as_ptr(),
                    times(directory.mtime).as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                ))
                .with_context(|| format!("setting times of {}", path.display()))?;
                if directory.mode & 0o700 != 0o700 {
                    // A later entry may have put something else under this name.
                    match chmod_directory(parent, &name, directory.mode) {
                        Err(e) if is(&e, libc::ENOTDIR) || is(&e, libc::ENOENT) => {}
                        result => {
                            result.with_context(|| format!("setting mode of {}", path.display()))?
                        }
                    }
                }
            }
        }
        if self.skipped > 0 {
            eprintln!(
                "bolt: skipped {} device nodes that only root could create",
                self.skipped
            );
        }
        owners::write(index, self.root_mode, &self.owners)?;
        Ok(loose)
    }
}

fn split(path: &Path) -> Result<(PathBuf, std::ffi::OsString)> {
    let name = path.file_name().context("invalid path in archive")?;
    Ok((
        path.parent().unwrap_or(Path::new("")).to_owned(),
        name.to_owned(),
    ))
}

fn lstat(parent: i32, name: &CString) -> io::Result<u32> {
    // SAFETY: zeroed stat storage, a live directory and a terminated name.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        check(libc::fstatat(
            parent,
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        ))?;
        Ok(stat.st_mode)
    }
}

/// Change the mode of a directory. Never follows a link, so the change stays in the tree.
fn chmod_directory(parent: i32, name: &CString, mode: u32) -> io::Result<()> {
    // SAFETY: a live directory and a terminated name.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    check(fd)?;
    // SAFETY: a descriptor just opened and owned by nobody else.
    let directory = unsafe { OwnedFd::from_raw_fd(fd) };
    // An O_PATH descriptor refuses fchmod; its /proc entry names exactly this directory.
    let path = CString::new(format!("/proc/self/fd/{}", directory.as_raw_fd()))?;
    // SAFETY: a terminated name.
    check(unsafe { libc::fchmodat(libc::AT_FDCWD, path.as_ptr(), mode, 0) })
}

fn names(directory: i32) -> io::Result<Vec<CString>> {
    // Reopen the pinned O_PATH descriptor for reading.
    let mut result = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{directory}"))? {
        result.push(CString::new(entry?.file_name().as_bytes())?);
    }
    Ok(result)
}

/// Remove one entry. Never follows a link, also not below a directory.
fn remove_at(parent: i32, name: &CString) -> io::Result<()> {
    // SAFETY: a live directory and terminated names throughout.
    unsafe {
        match check(libc::unlinkat(parent, name.as_ptr(), 0)) {
            Err(e) if is(&e, libc::ENOENT) => return Ok(()),
            Err(e) if is(&e, libc::EISDIR) || is(&e, libc::EPERM) => {}
            result => return result,
        }
        let fd = libc::openat(
            parent,
            name.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        );
        check(fd)?;
        let directory = OwnedFd::from_raw_fd(fd);
        for child in names(directory.as_raw_fd())? {
            remove_at(directory.as_raw_fd(), &child)?;
        }
        check(libc::unlinkat(parent, name.as_ptr(), libc::AT_REMOVEDIR))
    }
}

/// Files get their archive mode without one extra call each.
pub(crate) struct Umask(libc::mode_t);

impl Umask {
    pub fn clear() -> Self {
        // SAFETY: process-wide. Pulls own their process.
        Self(unsafe { libc::umask(0) })
    }
}

impl Drop for Umask {
    fn drop(&mut self) {
        // SAFETY: restores the previous value.
        unsafe { libc::umask(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, MetadataExt},
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("bolt-unpack-{name}-{}", std::process::id()));
            fs::create_dir_all(path.join("root")).unwrap();
            Self(path)
        }
        fn root(&self, path: &str) -> PathBuf {
            self.0.join("root").join(path)
        }
        fn apply(&self, layers: &[Vec<u8>]) -> Result<()> {
            let mut tree = Tree::new(&self.root(""))?;
            for layer in layers {
                tree.apply(&layer[..])?;
            }
            tree.finish(&self.0.join("index")).map(drop)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    enum Item {
        Dir(u32),
        File(&'static str, u32),
        Link(&'static str),
        Hard(&'static str),
    }
    use Item::*;

    fn layer(items: &[(&str, Item)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, item) in items {
            let mut header = tar::Header::new_gnu();
            // The builder refuses some paths that a hostile archive can hold.
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_mtime(1_000_000_000);
            header.set_uid(0);
            header.set_gid(0);
            header.set_size(0);
            let mut data = "";
            match item {
                Dir(mode) => {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_mode(*mode);
                }
                File(text, mode) => {
                    data = text;
                    header.set_mode(*mode);
                    header.set_size(text.len() as u64);
                }
                Link(to) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_mode(0o777);
                    header.set_link_name(to).unwrap();
                }
                Hard(to) => {
                    header.set_entry_type(tar::EntryType::Link);
                    header.set_mode(0o644);
                    header.set_link_name(to).unwrap();
                }
            }
            header.set_cksum();
            tar.append(&header, data.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap()
    }

    #[test]
    fn directory_modes_stay_in_the_tree() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("modes");
        let outside = dir.0.join("outside");
        fs::write(&outside, "")?;
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600))?;
        // The same directory under two names, then replaced by a link.
        dir.apply(&[layer(&[
            ("c/", Dir(0o755)),
            ("a", Link("c")),
            ("a/b/", Dir(0o666)),
            ("c/b", Link("../../outside")),
        ])])?;
        assert_eq!(fs::metadata(&outside)?.mode() & 0o7777, 0o600);
        assert!(fs::symlink_metadata(dir.root("c/b"))?
            .file_type()
            .is_symlink());
        Ok(())
    }

    #[test]
    fn layers_merge_replace_and_hide_like_docker() -> Result<()> {
        let dir = Scratch::new("merge");
        dir.apply(&[
            layer(&[
                ("etc/", Dir(0o755)),
                ("etc/keep", File("one", 0o644)),
                ("etc/gone", File("x", 0o644)),
                ("opaque/", Dir(0o755)),
                ("opaque/old", File("x", 0o644)),
                ("swap/", Dir(0o755)),
                ("swap/child", File("x", 0o644)),
                ("file", File("was a file", 0o644)),
                ("lib", Link("usr/lib")),
                ("usr/lib/", Dir(0o755)),
            ]),
            layer(&[
                ("etc/.wh.gone", File("", 0o644)),
                ("etc/new", File("two", 0o600)),
                ("etc/hard", Hard("etc/keep")),
                // New content may come before the marker that clears.
                ("opaque/new", File("y", 0o644)),
                ("opaque/.wh..wh..opq", File("", 0o644)),
                ("swap", File("now a file", 0o644)),
                ("file/", Dir(0o500)),
                ("file/in", File("deep", 0o644)),
                ("lib/a.so", File("so", 0o755)),
                (".wh..wh.plnk", File("", 0o644)),
                ("a/b/c", File("implicit", 0o644)),
                // The last entry decides about the mode of a directory.
                ("a/b/", Dir(0o701)),
                ("etc/", Dir(0o711)),
            ]),
        ])?;
        let read = |path: &str| fs::read_to_string(dir.root(path)).unwrap_or_default();
        assert_eq!(read("etc/keep"), "one");
        assert_eq!(read("etc/new"), "two");
        assert!(!dir.root("etc/gone").exists());
        assert_eq!(
            dir.root("etc/hard").metadata()?.ino(),
            dir.root("etc/keep").metadata()?.ino()
        );
        assert_eq!(
            fs::read_dir(dir.root("opaque"))?
                .map(|e| e.unwrap().file_name())
                .collect::<Vec<_>>(),
            ["new"]
        );
        assert_eq!(read("swap"), "now a file");
        assert_eq!(read("file/in"), "deep");
        assert_eq!(dir.root("file").metadata()?.mode() & 0o777, 0o500);
        assert_eq!(dir.root("file").metadata()?.mtime(), 1_000_000_000);
        assert_eq!(read("usr/lib/a.so"), "so");
        assert_eq!(read("a/b/c"), "implicit");
        assert_eq!(dir.root("a/b").metadata()?.mode() & 0o777, 0o701);
        assert_eq!(dir.root("etc").metadata()?.mode() & 0o777, 0o711);
        assert_eq!(dir.root("etc/new").metadata()?.mtime(), 1_000_000_000);
        assert!(fs::read_dir(dir.root(""))?.all(|e| !e
            .unwrap()
            .file_name()
            .as_bytes()
            .starts_with(b".wh")));
        // Let the test directory be deleted.
        fs::set_permissions(
            dir.root("file"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        Ok(())
    }

    #[test]
    fn nothing_reaches_outside_the_tree() -> Result<()> {
        let dir = Scratch::new("escape");
        fs::write(dir.0.join("secret"), "untouched")?;
        fs::create_dir(dir.0.join("victim"))?;
        fs::write(dir.0.join("victim/file"), "untouched")?;
        let absolute = dir.0.join("victim");
        dir.apply(&[
            layer(&[
                ("../secret", File("bad", 0o644)),
                ("up", Link("..")),
                ("up/secret", File("inside", 0o644)),
                ("up/victim/file", File("inside", 0o644)),
                ("out", Link("../victim")),
                ("out/file", File("inside", 0o644)),
                ("leaf", Link("../../secret")),
                ("leaf", File("replaced", 0o644)),
            ]),
            layer(&[
                ("out/.wh.file", File("", 0o644)),
                ("up/.wh..wh..opq", File("", 0o644)),
            ]),
        ])?;
        assert_eq!(fs::read_to_string(dir.0.join("secret"))?, "untouched");
        assert_eq!(fs::read_to_string(absolute.join("file"))?, "untouched");
        for bad in [
            layer(&[("x", Hard("../secret"))]),
            layer(&[("x", Hard("missing"))]),
            layer(&[(".wh...", File("", 0o644))]),
        ] {
            let dir = Scratch::new("bad");
            assert!(dir.apply(&[layer(&[("y", File("", 0o644))]), bad]).is_err());
        }
        // Removing a link never removes what it points to.
        let dir = Scratch::new("link");
        fs::create_dir(dir.0.join("victim"))?;
        fs::write(dir.0.join("victim/file"), "untouched")?;
        symlink(dir.0.join("victim"), dir.root("link"))?;
        dir.apply(&[
            layer(&[("z", File("", 0o644))]),
            layer(&[(".wh.link", File("", 0o644))]),
        ])?;
        assert!(dir.root("link").symlink_metadata().is_err());
        assert!(dir.0.join("victim/file").exists());
        Ok(())
    }

    /// The kernel refuses `..` at such a moment, see `openat2` and EAGAIN.
    #[test]
    fn renames_elsewhere_on_the_host_disturb_no_lookup() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Relaxed);
            }
        }
        let dir = Scratch::new("busy");
        fs::create_dir_all(dir.root("usr/share"))?;
        fs::create_dir(dir.root("etc"))?;
        fs::write(dir.root("usr/share/passwd"), "root:x:0:0")?;
        symlink("../usr/share/passwd", dir.root("etc/passwd"))?;
        symlink("../usr/share", dir.root("etc/data"))?;
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let _stop = Stop(&stop);
            for number in 0..3 {
                let (a, b) = (
                    dir.0.join(format!("a{number}")),
                    dir.0.join(format!("b{number}")),
                );
                fs::write(&a, "")?;
                let stop = &stop;
                scope.spawn(move || {
                    while !stop.load(Relaxed) {
                        fs::rename(&a, &b).unwrap();
                        fs::rename(&b, &a).unwrap();
                    }
                });
            }
            let tree = Tree::new(&dir.root(""))?;
            for round in 0..20_000 {
                tree.open(Path::new("etc/data"))
                    .with_context(|| format!("directory in round {round}"))?;
                let text = owners::read_account_file(&tree.root, c"etc/passwd")?;
                assert_eq!(text, b"root:x:0:0");
            }
            Ok(())
        })
    }

    impl Scratch {
        fn below(&self) -> Result<Below> {
            Ok(Below {
                root: fs::File::open(self.root(""))?,
                mode: owners::root_mode(&self.0.join("index"))?,
            })
        }
    }

    fn opaque(path: &Path) -> bool {
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let mut value = [0u8; 4];
        // SAFETY: terminated names and a buffer with its size.
        let size = unsafe {
            libc::getxattr(
                path.as_ptr(),
                c"user.overlay.opaque".as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        size == 1 && value[0] == b'y'
    }

    fn alone(name: &str, items: &[(&str, Item)]) -> Result<(Scratch, Loose)> {
        let dir = Scratch::new(name);
        let mut tree = Tree::layer(&dir.root(""))?;
        tree.apply(&layer(items)[..])?;
        let loose = tree.finish(&dir.0.join("index"))?;
        Ok((dir, loose))
    }

    #[test]
    fn a_separate_layer_hides_files_with_overlay_markers() -> Result<()> {
        let empty = || File("", 0o644);
        let (dir, loose) = alone(
            "overlay",
            &[
                ("etc/", Dir(0o755)),
                ("etc/.wh.gone", empty()),
                ("opaque/", Dir(0o755)),
                ("opaque/new", File("y", 0o644)),
                ("opaque/.wh..wh..opq", empty()),
                // Removed and made again, in both orders.
                (".wh.first", empty()),
                ("first/", Dir(0o755)),
                ("second/", Dir(0o755)),
                (".wh.second", empty()),
                (".wh.file", empty()),
                ("file", File("again", 0o644)),
            ],
        )?;
        let gone = dir.root("etc/gone").symlink_metadata()?;
        assert_eq!(gone.mode() & libc::S_IFMT, libc::S_IFCHR);
        assert_eq!(gone.rdev(), 0);
        for (path, expected) in [
            ("opaque", true),
            ("first", true),
            ("second", true),
            ("etc", false),
        ] {
            assert_eq!(opaque(&dir.root(path)), expected, "{path}");
        }
        assert_eq!(fs::read_to_string(dir.root("file"))?, "again");
        let (lower, _) = alone("overlay-below", &[])?;
        assert!(loose.fits(&[lower.below()?])?);
        // As the lowest layer the markers would be visible.
        assert!(!loose.fits(&[])?);
        Ok(())
    }

    #[test]
    fn layers_that_depend_on_lower_ones_are_recognized() -> Result<()> {
        let (lower, loose) = alone(
            "below",
            &[
                ("etc/", Dir(0o700)),
                ("lib", Link("usr/lib")),
                ("usr/lib/", Dir(0o755)),
            ],
        )?;
        assert!(loose.fits(&[])?);
        for (number, (items, fits)) in [
            // The mode of etc would change from 0700 to 0755.
            (vec![("etc/new", File("x", 0o644))], false),
            (
                vec![("etc/", Dir(0o700)), ("etc/new", File("x", 0o644))],
                true,
            ),
            (
                vec![("etc/new", File("x", 0o644)), ("etc/", Dir(0o700))],
                true,
            ),
            (vec![("other/new", File("x", 0o644))], true),
            // A directory would hide the link.
            (vec![("lib/a.so", File("x", 0o644))], false),
            (vec![("hard", Hard("usr/lib/a.so"))], false),
            (vec![("a", File("x", 0o644)), ("b", Hard("a"))], true),
        ]
        .into_iter()
        .enumerate()
        {
            let (_dir, loose) = alone(&format!("above-{number}"), &items)?;
            assert_eq!(
                loose.fits(&[lower.below()?])?,
                fits,
                "case {number}: {loose:?}"
            );
        }
        let (private, _) = alone("private", &[("./", Dir(0o700))])?;
        for (items, fits) in [(vec![], false), (vec![("./", Dir(0o755))], true)] {
            let (_dir, loose) = alone("above-private", &items)?;
            assert_eq!(loose.fits(&[private.below()?])?, fits, "{loose:?}");
        }
        Ok(())
    }
}
