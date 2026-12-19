//! Host files and directories. The host's own symlinks are resolved once, and
//! the result is opened without following any.
use super::{
    attach::{clone_tree, move_tree, open_child, restrict, walk},
    overlap,
    spec::clean_path,
    Mount,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

/// What happens to mounts that the host has inside the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Inner {
    /// They come along, and a read-only mount covers them too.
    #[default]
    Follow,
    /// They come along and stay writable.
    Writable,
    /// The container sees the directories beneath them.
    Skip,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Options {
    pub(crate) inner: Inner,
    /// Show what the host mounts inside the source later.
    pub(crate) slave: bool,
    /// Make a directory if the source is missing.
    pub(crate) create: bool,
    /// The source is a checked path without symlinks. Never resolve it again.
    pub(crate) pinned: bool,
    /// The source may be a socket of the Bolt API, which lies in the store.
    pub(crate) engine: bool,
}

impl Options {
    /// A propagation mode of Docker.
    pub(crate) fn propagation(&mut self, mode: &str) -> Result<()> {
        self.slave = match mode {
            "" | "private" | "rprivate" => false,
            "slave" | "rslave" => true,
            "shared" | "rshared" => bail!(
                "propagation {mode:?} would mount on the host, which needs a host administrator. Use rslave to see the host's mounts"
            ),
            _ => bail!("unknown propagation {mode:?}"),
        };
        Ok(())
    }

    /// A value of Docker's `bind-recursive`.
    pub(crate) fn recursion(&mut self, mode: &str, read_only: bool) -> Result<()> {
        self.inner = match mode {
            "enabled" => Inner::Follow,
            "disabled" => Inner::Skip,
            "writable" => Inner::Writable,
            "readonly" => {
                ensure!(
                    read_only && !self.slave,
                    "bind-recursive=readonly requires readonly and private propagation"
                );
                Inner::Follow
            }
            _ => bail!("unknown bind-recursive value {mode:?}"),
        };
        Ok(())
    }
}

/// The real path of a source, with the same limits as one written directly.
fn resolve(source: &Path) -> io::Result<PathBuf> {
    allowed(fs::canonicalize(source)?)
}

fn allowed(real: PathBuf) -> io::Result<PathBuf> {
    let valid = real
        .to_str()
        .is_some_and(|path| clean_path(path).is_ok_and(|clean| clean == path));
    if !valid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("bind source leads to the reserved path {real:?}"),
        ));
    }
    Ok(real)
}

/// The real path of a source, and whether it exists. Only the missing end of
/// it is taken as written.
pub(crate) fn locate(source: &Path) -> Result<(PathBuf, bool)> {
    let mut existing = source;
    let real = loop {
        match fs::canonicalize(existing) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                ensure!(
                    existing.symlink_metadata().is_err(),
                    "bind source {source:?} contains a symlink to a missing path"
                );
                existing = existing.parent().context("expected an absolute path")?;
            }
            real => break real.with_context(|| format!("opening bind source {source:?}"))?,
        }
    };
    let rest = source.strip_prefix(existing)?;
    let complete = rest.as_os_str().is_empty();
    // Joining an empty path would add a slash.
    let path = if complete { real } else { real.join(rest) };
    Ok((allowed(path)?, complete))
}

/// Like Docker's `--volume`, make a directory for a missing source.
pub(super) fn create(m: &Mount, store: &Path) -> Result<()> {
    if !m.bind.create || m.bind.pinned || fs::metadata(&m.source).is_ok() {
        return Ok(());
    }
    let (path, exists) = locate(Path::new(&m.source))?;
    ensure!(
        !overlap(&path, &store.canonicalize()?),
        "bind source overlaps the Bolt store"
    );
    if !exists {
        walk(File::open("/")?, &path, true)
            .with_context(|| format!("creating bind source {path:?}"))?;
    }
    Ok(())
}

/// Open the source and return its path.
pub(super) fn open(m: &Mount, store: &Path) -> Result<(File, PathBuf)> {
    let path = if m.bind.pinned {
        PathBuf::from(&m.source)
    } else {
        resolve(Path::new(&m.source))
            .with_context(|| format!("opening bind source {:?}", m.source))?
    };
    // Whoever starts a native job owns the store and needs no grant.
    if m.bind.engine || (!m.bind.pinned && path.starts_with(store.join("run"))) {
        let socket = pin(&path)?;
        ensure!(
            socket.metadata()?.file_type().is_socket(),
            "bind source overlaps the Bolt store"
        );
        return Ok((socket, path));
    }
    Ok((source(&path, store)?, path))
}

/// Open a path that contains no symlinks and cannot reach the Bolt store.
pub(crate) fn source(path: &Path, store: &Path) -> Result<File> {
    ensure!(!overlap(path, store), "bind source overlaps the Bolt store");
    let source =
        pin(path).with_context(|| format!("opening bind source {path:?} without symlinks"))?;
    let root = File::open(store)?;
    // Two paths on the same filesystem under different mount IDs can alias
    // through a bind mount even when neither path contains a symlink.
    if source.metadata()?.dev() == root.metadata()?.dev() && mount_id(&source)? != mount_id(&root)?
    {
        ensure!(
            !reaches(&mount_table()?, path, store)?,
            "bind source shows the Bolt store under another path"
        );
    }
    Ok(source)
}

/// O_PATH neither reads a file nor connects to a socket or a FIFO.
fn pin(path: &Path) -> Result<File> {
    let parent = path.parent().context("expected a path below the root")?;
    let name = path.file_name().context("expected a file name")?;
    let source = open_child(&walk(File::open("/")?, parent, false)?, name, libc::O_PATH)?;
    let kind = source.metadata()?.file_type();
    ensure!(!kind.is_symlink(), "the path is a symlink");
    ensure!(
        !kind.is_char_device() && !kind.is_block_device(),
        "device nodes cannot be used through a bind mount"
    );
    Ok(source)
}

fn mount_id(file: &File) -> Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let value = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .context("missing mount ID")?;
    Ok(value.trim().parse()?)
}

pub(super) fn attach(
    source: &File,
    target: &File,
    m: &Mount,
    path: &Path,
    store: &Path,
) -> Result<()> {
    // Linux refuses a copy without the inner mounts if a more privileged
    // user made them, because it would uncover the files beneath. Only then
    // is there a mount table to check.
    let (tree, inner) = match clone_tree(source, false) {
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
            ensure!(
                m.bind.inner != Inner::Skip,
                "the host has mounts inside the source. Leaving them out needs a host administrator"
            );
            ensure!(
                !reaches(&mount_table()?, path, store)?,
                "a mount inside the bind source shows the Bolt store"
            );
            (clone_tree(source, true).context("open_tree")?, true)
        }
        tree => (tree.context("open_tree")?, false),
    };
    if m.bind.slave {
        ensure!(
            follows_host(&mount_table()?, mount_id(source)?),
            "the host does not share mounts below this source, so rslave would show none"
        );
    }
    let writable = inner && m.bind.inner == Inner::Writable;
    restrict(&tree, m.read_only && !writable, inner, !m.bind.slave)?;
    if m.read_only && writable {
        restrict(&tree, true, false, false)?;
    }
    move_tree(&tree, target)
}

pub(super) fn mount_table() -> Result<String> {
    fs::read_to_string("/proc/self/mountinfo").context("reading the mount table")
}

/// ID, filesystem, directory of that filesystem and place of each mount.
fn mounts(table: &str) -> impl Iterator<Item = (&str, &str, PathBuf, PathBuf)> {
    table.lines().filter_map(|line| {
        let mut fields = line.split(' ');
        let id = fields.next()?;
        let device = fields.nth(1)?;
        Some((
            id,
            device,
            unescape(fields.next()?),
            unescape(fields.next()?),
        ))
    })
}

/// A mount with the details of its filesystem.
pub(super) struct Filesystem<'a> {
    pub(super) root: PathBuf,
    pub(super) place: PathBuf,
    pub(super) kind: &'a str,
    pub(super) device: PathBuf,
    pub(super) options: &'a str,
}

pub(super) fn filesystems(table: &str) -> impl Iterator<Item = Filesystem<'_>> {
    table.lines().filter_map(|line| {
        let (place, filesystem) = line.split_once(" - ")?;
        let mut place = place.split(' ').skip(3);
        let mut filesystem = filesystem.split(' ');
        Some(Filesystem {
            root: unescape(place.next()?),
            place: unescape(place.next()?),
            kind: filesystem.next()?,
            device: unescape(filesystem.next()?),
            options: filesystem.next()?,
        })
    })
}

/// The kernel writes whitespace and backslashes as three octal digits.
fn unescape(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let (bytes, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < bytes.len() {
        let code = bytes
            .get(i + 1..i + 4)
            .filter(|_| bytes[i] == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

/// Whether `source`, or a mount inside it, shows any part of the store under
/// another name. Paths are compared within the store's own filesystem.
fn reaches(table: &str, source: &Path, store: &Path) -> Result<bool> {
    let holder = |path: &Path| {
        mounts(table)
            .filter(|(_, _, _, place)| path.starts_with(place))
            // The last of several mounts at one place is the visible one.
            .max_by_key(|(_, _, _, place)| place.components().count())
            .and_then(|(_, device, root, place)| {
                Some((device, root.join(path.strip_prefix(place).ok()?)))
            })
            .with_context(|| format!("finding the filesystem of {path:?}"))
    };
    let (device, inner) = holder(store)?;
    let (source_device, source_inner) = holder(source)?;
    Ok((source_device == device && overlap(&source_inner, &inner))
        || mounts(table).any(|(_, other, root, place)| {
            other == device && place.starts_with(source) && overlap(&root, &inner)
        }))
}

/// Whether new mounts of the host arrive at the mount with this ID.
fn follows_host(table: &str, id: u64) -> bool {
    let id = id.to_string();
    table.lines().any(|line| {
        line.split(' ').next() == Some(id.as_str())
            && line
                .split(" - ")
                .next()
                .is_some_and(|fields| fields.contains(" master:"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
21 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
30 21 8:2 / /home rw,relatime master:2 - ext4 /dev/sda2 rw
31 21 8:2 /anna/store /srv/alias rw,relatime - ext4 /dev/sda2 rw
32 21 8:2 /anna /srv/with\\040space rw,relatime - ext4 /dev/sda2 rw
33 21 8:2 /ben /srv/ben rw,relatime - ext4 /dev/sda2 rw
34 30 0:40 / /home/ben/memory rw,relatime - tmpfs tmpfs rw
35 21 8:3 / /mnt/a rw,relatime - ext4 /dev/sdb1 rw
36 35 8:2 /anna/store/volumes /mnt/a/deep rw,relatime - ext4 /dev/sda2 rw
";

    #[test]
    fn aliases_of_the_store_are_found_through_mounts() -> Result<()> {
        let store = Path::new("/home/anna/store");
        for (source, found) in [
            ("/srv/alias", true),
            ("/srv/alias/images", true),
            ("/srv/with space", true),
            ("/srv/with space/other", false),
            ("/srv/ben", false),
            ("/srv", true),
            ("/home/ben", false),
            ("/home/ben/memory", false),
            ("/mnt/a", true),
            ("/mnt/a/deep/x", true),
            ("/mnt/a/other", false),
            ("/etc", false),
        ] {
            assert_eq!(reaches(TABLE, Path::new(source), store)?, found, "{source}");
        }
        assert!(reaches("", Path::new("/a"), store).is_err());
        Ok(())
    }

    #[test]
    fn only_a_receiving_mount_follows_the_host() {
        assert!(follows_host(TABLE, 30));
        for id in [21, 31, 3, 0] {
            assert!(!follows_host(TABLE, id), "{id}");
        }
    }

    #[test]
    fn links_to_reserved_paths_are_refused() -> Result<()> {
        let base = std::env::temp_dir().canonicalize()?;
        let base = base.join(format!("bolt-bind-{}", std::process::id()));
        fs::create_dir(&base)?;
        for (name, target) in [("root", "/"), ("devices", "/dev"), ("fine", "folder")] {
            std::os::unix::fs::symlink(target, base.join(name))?;
        }
        fs::create_dir(base.join("folder"))?;
        assert_eq!(resolve(&base.join("fine"))?, base.join("folder"));
        for name in ["root", "devices"] {
            let error = resolve(&base.join(name)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
        }
        assert_eq!(locate(&base.join("fine"))?, (base.join("folder"), true));
        assert_eq!(
            locate(&base.join("fine/new/one"))?,
            (base.join("folder/new/one"), false)
        );
        std::os::unix::fs::symlink("nowhere", base.join("dangling"))?;
        for name in ["dangling", "dangling/x", "root/proc/none", "devices/x"] {
            assert!(locate(&base.join(name)).is_err(), "{name}");
        }
        fs::remove_dir_all(base)?;
        Ok(())
    }
}
