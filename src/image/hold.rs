//! Keep images that something uses. Everybody who resolves an image shares a
//! lock for as long as the result lives. Whoever removes files needs that
//! lock alone, so no list of users can be wrong or out of date.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File},
    io,
    ops::Deref,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a removal waits for processes that are about to exit.
const EXIT: Duration = Duration::from_millis(250);

/// The path of an image's files. They stay while a copy of this exists in any
/// process, including children that inherited the descriptor.
#[derive(Clone, Debug)]
pub struct Root {
    /// What a container mounts.
    path: PathBuf,
    /// The layer list, where `path` is its flat tree.
    list: Option<PathBuf>,
    lock: Arc<File>,
}

impl Root {
    pub(super) fn open(base: &Path, name: &str) -> Result<Self> {
        let file = loop {
            let file = open(base, name)?;
            lock(&file, libc::LOCK_SH)?;
            // A removal in between has replaced the lock.
            if file.metadata()?.nlink() > 0 {
                break file;
            }
        };
        let path = base.join("images").join(name);
        let lock = Arc::new(file);
        if super::layers::is_stack(&path) {
            // One read finds the layers and, once it exists, their flat tree.
            let view = super::layers::view(&path).context("the image was removed")?;
            return Ok(match view {
                Some(view) => Self {
                    path: view,
                    list: Some(path),
                    lock,
                },
                None => Self {
                    path,
                    list: None,
                    lock,
                },
            });
        }
        let kind = path.symlink_metadata().context("the image was removed")?;
        ensure!(kind.is_dir(), "invalid image directory");
        Ok(Self {
            path,
            list: None,
            lock,
        })
    }

    /// The layer list or tree that names all layers of the image.
    pub fn layers_path(&self) -> &Path {
        self.list.as_deref().unwrap_or(&self.path)
    }

    /// Whoever closes inherited descriptors has to leave this one open.
    pub fn descriptor(&self) -> RawFd {
        self.lock.as_raw_fd()
    }
}

impl Deref for Root {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Root {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl PartialEq for Root {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Eq for Root {}

/// The root directory of an image can belong to another user of a container,
/// so the lock is a file of its own.
pub(super) fn path(base: &Path, name: &str) -> PathBuf {
    base.join("holds").join(name)
}

fn open(base: &Path, name: &str) -> Result<File> {
    let path = path(base, name);
    for _ in 0..2 {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path);
        match file {
            Err(e) if e.kind() == io::ErrorKind::NotFound => DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(base.join("holds"))?,
            file => return file.with_context(|| format!("protecting image {name}")),
        }
    }
    bail!("could not protect image {name}")
}

fn lock(file: &File, kind: i32) -> io::Result<()> {
    // SAFETY: a live descriptor and integer flags.
    match unsafe { libc::flock(file.as_raw_fd(), kind) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// None if anybody uses the image.
pub(super) fn exclusive(base: &Path, name: &str) -> Result<Option<Unused>> {
    let file = open(base, name)?;
    match lock(&file, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => Ok(Some(Unused(file))),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// True if a container uses the image. A container that was just stopped, or a
/// worker that the server prepared, keeps its lock until its process is gone,
/// so wait a moment for that.
pub(super) fn busy(base: &Path, name: &str) -> Result<bool> {
    let end = Instant::now() + EXIT;
    while exclusive(base, name)?.is_none() {
        if Instant::now() >= end {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(mounted().contains(name))
}

/// Images below running containers. Those that Bolt 0.3.0-dev.19 or earlier
/// started hold no lock, so an upgrade must find them by their mounts. Their
/// images have one directory, which the mount names by its path.
pub(super) fn mounted() -> HashSet<String> {
    let mut found = HashSet::new();
    let mut namespaces = HashSet::new();
    let Ok(processes) = fs::read_dir("/proc") else {
        return found;
    };
    for process in processes.flatten() {
        let path = process.path();
        // Processes of other accounts cannot use this store.
        let Ok(namespace) = fs::read_link(path.join("ns/mnt")) else {
            continue;
        };
        if namespaces.insert(namespace) {
            let mounts = fs::read(path.join("mountinfo")).unwrap_or_default();
            found.extend(images(&String::from_utf8_lossy(&mounts)));
        }
    }
    found
}

fn images(mounts: &str) -> impl Iterator<Item = String> + '_ {
    mounts
        .lines()
        .filter_map(|line| line.split_once(" - overlay ")?.1.split_once("lowerdir="))
        .flat_map(|(_, options)| options.split(',').next().unwrap_or_default().split(':'))
        .filter_map(|path| Path::new(path).file_name()?.to_str())
        .filter(|name| super::valid_digest(name))
        .map(str::to_owned)
}

/// Nobody can start to use the image while this exists.
pub(super) struct Unused(#[allow(dead_code)] File);

impl Unused {
    /// After the image itself.
    pub fn remove(self, base: &Path, name: &str) -> io::Result<()> {
        fs::remove_file(path(base, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_waits_for_an_exiting_user_only() {
        let base = std::env::temp_dir().join(format!("bolt-hold-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let name = "a".repeat(64);
        let user = open(&base, &name).unwrap();
        lock(&user, libc::LOCK_SH).unwrap();
        assert!(busy(&base, &name).unwrap());
        let exit = std::thread::spawn(move || {
            std::thread::sleep(EXIT / 10);
            drop(user);
        });
        assert!(!busy(&base, &name).unwrap());
        exit.join().unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn images_of_older_containers_are_found_in_their_mounts() {
        let (one, two) = ("a".repeat(64), "b".repeat(64));
        let text = format!(
            "20 1 0:5 / /proc rw - proc proc rw\n\
             31 30 0:60 / / rw,nosuid - overlay overlay rw,lowerdir=images/{one},upperdir=launch/upper,userxattr\n\
             32 30 0:61 / /x rw shared:1 - overlay none ro,lowerdir=/store/images/{two}:/var/lib/other,xino=off\n"
        );
        assert_eq!(images(&text).collect::<Vec<_>>(), [one, two]);
    }
}
