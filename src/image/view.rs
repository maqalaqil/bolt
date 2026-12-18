//! A container start mounts one directory per image layer, and the kernel
//! pays for every one of them at each start and each path lookup. So after
//! an image with several layers is stored, a detached process links the
//! layers into one tree, as OverlayFS would show them, and records it in the
//! layer list. Starts then mount that tree exactly like an image of one layer.
//! File contents are shared through clones where the file system supports
//! them, or else through hard links (see `share`). Nothing is copied.
//!
//! The layers stay as they are: push, save, history and builds use them.
//! Until the tree is ready, or if it cannot be made, starts use the layers.
use super::{digest, owners, owners::Owner, store, valid_digest};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
};

/// Starts the first line of a layer list that has a flat tree.
pub(crate) const PREFIX: &str = "view ";
const OPAQUE: &CStr = c"user.overlay.opaque";

/// The name of the flat tree of a layer list. It differs from every layer
/// name, so removing one never touches the other.
fn key(list: &str) -> String {
    digest::of(format!("bolt-view-1\n{list}").as_bytes())
}

/// The flat tree that the first line of a layer list names, if any.
pub(crate) fn named(text: &str) -> Option<&str> {
    let line = text.lines().next()?.strip_prefix(PREFIX)?;
    valid_digest(line).then_some(line)
}

/// Make the flat tree in a detached process with low priority, so neither
/// the pull nor the next start waits for it. Never fails: without the tree,
/// starts use the layers.
pub(crate) fn schedule(base: &Path, list: &Path) {
    let (Ok(base), Ok(list)) = (
        CString::new(base.as_os_str().as_bytes()),
        CString::new(list.as_os_str().as_bytes()),
    ) else {
        return;
    };
    detach(&[c"bolt", c"__view", &base, &list]);
}

/// Run this program with these arguments in a detached process that
/// outlives the caller. Never fails and never waits for it.
pub(crate) fn detach(arguments: &[&CStr]) {
    if cfg!(test) {
        return;
    }
    let mut pointers: Vec<_> = arguments.iter().map(|a| a.as_ptr()).collect();
    pointers.push(std::ptr::null());
    // SAFETY: both children use only async-signal-safe calls before exec,
    // with memory prepared above. The intermediate child is reaped here, so
    // a long-lived server collects no zombies.
    unsafe {
        let child = libc::fork();
        if child == 0 {
            libc::setsid();
            if libc::fork() == 0 {
                let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                if null >= 0 {
                    for target in 0..3 {
                        libc::dup2(null, target);
                    }
                }
                libc::execv(c"/proc/self/exe".as_ptr(), pointers.as_ptr());
            }
            libc::_exit(0);
        }
        if child > 0 {
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
    }
}

/// Use only CPU time and disk access that nothing else wants, so pulls and
/// starts running at the same time do not slow down.
pub(crate) fn idle() {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    // SAFETY: both calls change only this process's own scheduling and take
    // plain values. A refusal leaves the normal priority, which still works.
    unsafe {
        // Priority 0, the only one this policy takes. musl has more fields.
        let parameters: libc::sched_param = std::mem::zeroed();
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &parameters);
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            0,
            IOPRIO_CLASS_IDLE << 13,
        );
    }
}

/// Entry point of `bolt __view STORE LIST`. Errors go to run/views.log.
pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<i32> {
    let (Some(base), Some(list), None) = (args.next(), args.next(), args.next()) else {
        bail!("usage: bolt __view STORE LIST");
    };
    idle();
    let base = PathBuf::from(base);
    let result =
        crate::runtime::identity::enter(&base).and_then(|()| build(&base, Path::new(&list)));
    if let Err(error) = &result {
        let log = base.join("run").join("views.log");
        if let Ok(mut file) = File::options().create(true).append(true).open(log) {
            let _ = writeln!(file, "{list}: {error:#}");
        }
    }
    result.map(|_| 0)
}

/// Link the mounted layers of a list into one tree and name it in the list.
/// Returns the tree's name. Another process may do the same at the same
/// time: the list's lock lets one of them work.
pub(crate) fn build(base: &Path, list: &Path) -> Result<String> {
    let images = base.join("images");
    let name = list.file_name().and_then(OsStr::to_str);
    let name = name.context("invalid layer list")?;
    ensure!(
        list.parent() == Some(&images) && super::layers::is_stack(list),
        "invalid layer list"
    );
    let file = File::open(list)?;
    // SAFETY: the file owns the descriptor while the lock is used.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!("another process makes this tree");
    }
    let text = fs::read_to_string(list)?;
    if let Some(done) = named(&text) {
        return Ok(done.to_owned());
    }
    // No lease: a prune must not wait for this. If it removes the layers
    // meanwhile, linking fails, and a tree without a list is pruned later.
    let lowers = super::layers::lowers(list)?;
    let key = key(super::layers::root_digest(name));
    let stage = store::stage(base)?;
    let tree = stage.0.join("tree");
    let mut merged = Merge {
        root: tree.clone(),
        sharing: share::Sharing::default(),
        owners: BTreeMap::new(),
        root_mode: 0o755,
    };
    DirBuilder::new().mode(0o755).create(&tree)?;
    let records = base.join("owners");
    for layer in lowers.iter().rev() {
        let layer_name = layer.file_name().and_then(OsStr::to_str);
        let record = records.join(layer_name.context("invalid layer name")?);
        ensure!(
            owners::current(&record),
            "a layer has no current owner record"
        );
        merged.layer(layer, &owners::read_index(&record)?)?;
    }
    let index = stage.0.join("index");
    owners::write(&index, merged.root_mode, &merged.owners)?;
    publish(base, &key, &tree, &index)?;
    // A list that changed meanwhile keeps its new content.
    let current = fs::read_to_string(list)?;
    ensure!(current == text, "the layer list changed");
    let staged = stage.0.join("list");
    fs::write(&staged, format!("{PREFIX}{key}\n{text}"))?;
    fs::rename(staged, list)?;
    Ok(key)
}

fn publish(base: &Path, key: &str, tree: &Path, index: &Path) -> Result<()> {
    let images = File::open(base.join("images"))?;
    // SAFETY: the file owns the descriptor until this function returns.
    if unsafe { libc::flock(images.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let destination = base.join("images").join(key);
    if destination.try_exists()? {
        // Left by an interrupted run, possibly without its records.
        fs::remove_dir_all(&destination)?;
    }
    let record = base.join("owners").join(key);
    fs::rename(index, &record)?;
    if let Err(e) = fs::remove_file(base.join("owners").join(format!("{key}.applied"))) {
        ensure!(e.kind() == io::ErrorKind::NotFound, e);
    }
    fs::rename(tree, destination)?;
    Ok(())
}

struct Merge {
    root: PathBuf,
    sharing: share::Sharing,
    owners: BTreeMap<PathBuf, Owner>,
    root_mode: u32,
}

impl Merge {
    /// Apply one layer above the ones before, as OverlayFS shows them.
    fn layer(
        &mut self,
        layer: &Path,
        (root_mode, owners): &(u32, BTreeMap<PathBuf, Owner>),
    ) -> Result<()> {
        self.directory(layer, Path::new(""))?;
        self.root_mode = *root_mode;
        self.owners.remove(Path::new("."));
        for (path, owner) in owners {
            self.owners.insert(path.clone(), owner.clone());
        }
        Ok(())
    }

    /// Forget the owners of a path and of everything below it.
    fn forget(&mut self, path: &Path) {
        let below: Vec<PathBuf> = self
            .owners
            .range(path.to_path_buf()..)
            .map(|(key, _)| key)
            .take_while(|key| key.starts_with(path))
            .cloned()
            .collect();
        for key in below {
            self.owners.remove(&key);
        }
    }

    fn remove(&mut self, relative: &Path) -> Result<()> {
        let target = self.root.join(relative);
        match target.symlink_metadata() {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&target)?,
            Ok(_) => fs::remove_file(&target)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        self.forget(relative);
        Ok(())
    }

    fn directory(&mut self, layer: &Path, relative: &Path) -> Result<()> {
        let source = layer.join(relative);
        let mut entries = fs::read_dir(&source)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = relative.join(entry.file_name());
            let meta = entry.path().symlink_metadata()?;
            let kind = meta.file_type();
            let target = self.root.join(&path);
            if kind.is_char_device() && meta.rdev() == 0 {
                self.remove(&path)?;
            } else if kind.is_dir() {
                let existing = target.symlink_metadata();
                let keep = existing.as_ref().is_ok_and(|m| m.is_dir()) && !opaque(&entry.path())?;
                if !keep {
                    self.remove(&path)?;
                    DirBuilder::new().mode(0o700).create(&target)?;
                }
                self.owners.remove(&path);
                self.directory(layer, &path)?;
                copy_metadata(&entry.path(), &target, &meta)?;
            } else {
                self.remove(&path)?;
                self.sharing
                    .place(&entry.path(), &meta, &target)
                    .with_context(|| format!("linking {path:?}"))?;
            }
        }
        Ok(())
    }
}

fn opaque(path: &Path) -> Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut value = [0u8; 2];
    // SAFETY: a live path and a buffer of the given size.
    let size = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            OPAQUE.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    Ok(size == 1 && value[0] == b'y')
}

/// Mode, user extended attributes other than OverlayFS's own, and times.
/// Owners, special mode bits and file capabilities come from the owner record.
pub(super) fn copy_metadata(source: &Path, target: &Path, meta: &fs::Metadata) -> Result<()> {
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    let mut names = vec![0u8; 4096];
    // SAFETY: a live path and a buffer of the given size.
    let size = unsafe { libc::llistxattr(from.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if size > 0 {
        names.truncate(size as usize);
        for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            if !name.starts_with(b"user.") || name.starts_with(b"user.overlay.") {
                continue;
            }
            let name = CString::new(name)?;
            let mut value = vec![0u8; 65536];
            // SAFETY: live paths and buffers of the given sizes.
            unsafe {
                let length = libc::lgetxattr(
                    from.as_ptr(),
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                );
                ensure!(length >= 0, io::Error::last_os_error());
                let set = libc::lsetxattr(
                    to.as_ptr(),
                    name.as_ptr(),
                    value.as_ptr().cast(),
                    length as usize,
                    0,
                );
                ensure!(set == 0, io::Error::last_os_error());
            }
        }
    }
    fs::set_permissions(target, fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    // SAFETY: a live path and both times.
    let set = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            to.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    ensure!(set == 0, io::Error::last_os_error());
    Ok(())
}

mod share;
#[cfg(test)]
mod tests;
