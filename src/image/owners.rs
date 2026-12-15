//! Imports run as the unprivileged launcher and extract every file under its
//! own identity. Record sparse archive ownership and special mode bits
//! separately. The first launch with mapped IDs applies them to the image
//! tree in place, so later launches need no per-container work.
use crate::runtime::accounts::{self, Account};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString},
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

// Version 1 has no mode word before each path.
const LEGACY: &[u8; 8] = b"BOLTOWN1";
const MAGIC: &[u8; 8] = b"BOLTOWN2";
const SPECIAL: u32 = 0o7000;

/// An index written by this version. Older ones are rebuilt on import.
pub(super) fn current(index: &Path) -> bool {
    let mut magic = [0; 8];
    File::open(index)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| &magic == MAGIC)
}

pub(super) fn extract(reader: impl Read, root: Option<&Path>, index: &Path) -> Result<()> {
    if let Some(root) = root {
        fs::create_dir(root)?;
    }
    let mut archive = tar::Archive::new(reader);
    let mut directories = Vec::new();
    let mut owners = BTreeMap::new();
    // A layer may omit an entry for / itself. Its implicit directory is
    // traversable, independent of the launcher's private store umask.
    let mut root_mode = 0o755;
    for next in archive.entries()? {
        let mut entry = next?;
        // Use exactly the same component normalization as tar::Entry::unpack_in.
        let mut path = PathBuf::new();
        let mut skip = false;
        for part in entry.path()?.components() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::ParentDir => skip = true,
                _ => {}
            }
        }
        if skip {
            continue;
        }
        let header = entry.header();
        if path.as_os_str().is_empty() {
            if !header.entry_type().is_dir() {
                continue;
            }
            root_mode = header.mode()? & 0o777;
            path.push(".");
        }
        let ids = (
            header.uid().unwrap_or(u64::MAX),
            header.gid().unwrap_or(u64::MAX),
        );
        // Extraction keeps only the permission bits. A symlink has no mode.
        let kind = header.entry_type();
        let special = if kind.is_symlink() || kind.is_hard_link() {
            0
        } else {
            header.mode()? & SPECIAL
        };
        if (ids == (0, 0) && special == 0) || kind.is_hard_link() {
            owners.remove(&path);
        } else {
            owners.insert(path, (ids.0, ids.1, special));
        }
        if let Some(root) = root {
            // As in Archive::unpack, delay directory permissions until all
            // children have been extracted and keep ownership changes off.
            if header.entry_type().is_dir() {
                directories.push(entry);
            } else {
                entry.unpack_in(root)?;
            }
        }
    }
    if let Some(root) = root {
        directories.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
        for mut entry in directories {
            entry.unpack_in(root)?;
        }
    }
    let mut file = BufWriter::new(File::create(index)?);
    file.write_all(MAGIC)?;
    file.write_all(&root_mode.to_le_bytes())?;
    file.write_all(&(owners.len() as u64).to_le_bytes())?;
    for (name, (uid, gid, special)) in owners {
        let path = name.as_os_str().as_bytes();
        file.write_all(&u32::try_from(path.len())?.to_le_bytes())?;
        file.write_all(&uid.to_le_bytes())?;
        file.write_all(&gid.to_le_bytes())?;
        file.write_all(&special.to_le_bytes())?;
        file.write_all(path)?;
    }
    file.flush()?;
    Ok(())
}

fn read<const N: usize>(file: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)
        .context("incomplete image ownership record")?;
    Ok(bytes)
}

/// Give an image tree its archive ownership, once. Return root's account as
/// recorded in the image, so a fresh container need not read it again.
///
/// The marker is written last, and every step can be repeated by a
/// concurrent or later launch. It is a symlink only because one readlink both
/// tests for it and returns its text. Nothing ever follows it. An image from
/// a store without ownership records keeps running as root.
pub(crate) fn claim(store: &Path, digest: &str, root_only: bool) -> Result<Option<Account>> {
    let records = store.join("owners");
    let marker = records.join(format!("{digest}.applied"));
    if let Ok(text) = fs::read_link(&marker) {
        return Ok(Account::from_text(text.as_os_str()));
    }
    let index = records.join(digest);
    if root_only && !index.try_exists()? {
        return Ok(None);
    }
    // The tree may now gain setuid programs owned by this account. No other
    // host user may reach them, even if the store was created more openly.
    let images = store.join("images");
    let mode = images.metadata()?.mode() & 0o7700;
    fs::set_permissions(&images, fs::Permissions::from_mode(mode))
        .context("making the image store private")?;
    let image = images.join(digest);
    apply(&index, &image)?;
    let image = File::open(image)?;
    let root = accounts::resolve(
        &Default::default(),
        &[],
        &read_account_file(&image, c"etc/passwd")?,
        &read_account_file(&image, c"etc/group")?,
    )?;
    if let Err(e) = symlink(root.to_text(), marker) {
        ensure!(e.kind() == std::io::ErrorKind::AlreadyExists, e);
    }
    Ok(Some(root))
}

fn apply(index: &Path, root: &Path) -> Result<()> {
    let index = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(index)
        .context("non-root jobs need image ownership metadata, reimport or pull the image again")?;
    ensure!(index.metadata()?.is_file(), "invalid ownership index");
    let mut file = BufReader::new(index);
    let magic = read::<8>(&mut file)?;
    ensure!(
        &magic == MAGIC || &magic == LEGACY,
        "invalid image ownership record"
    );
    let root_mode = u32::from_le_bytes(read(&mut file)?);
    ensure!(root_mode <= 0o777, "invalid image root mode");
    let root = File::open(root)?;
    root.set_permissions(fs::Permissions::from_mode(root_mode))?;
    let count = u64::from_le_bytes(read(&mut file)?);
    let mut unmapped = 0u64;
    for _ in 0..count {
        let len = u32::from_le_bytes(read(&mut file)?) as usize;
        let uid = u64::from_le_bytes(read(&mut file)?);
        let gid = u64::from_le_bytes(read(&mut file)?);
        let special = if &magic == MAGIC {
            u32::from_le_bytes(read(&mut file)?)
        } else {
            0
        };
        ensure!(special & !SPECIAL == 0, "invalid image file mode");
        ensure!((1..4096).contains(&len), "invalid image owner path");
        let mut path = vec![0; len];
        file.read_exact(&mut path)?;
        let path = CString::new(path)?;
        let ids = u64::from(crate::runtime::identity::IDS);
        if uid > ids || gid > ids {
            unmapped += 1;
            continue;
        }
        let target = open_beneath(&root, &path)
            .with_context(|| format!("opening image owner path {path:?}"))?;
        let meta = target.metadata()?;
        // SAFETY: the empty path targets only the pinned inode. All links to
        // one file share its owner, exactly as in the archive.
        if unsafe {
            libc::fchownat(
                target.as_raw_fd(),
                c"".as_ptr(),
                uid as u32,
                gid as u32,
                libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("restoring image owner {uid}:{gid} at {path:?}"));
        }
        if special != 0 && !meta.is_symlink() {
            // A change of owner clears setuid and setgid, so set them last.
            // procfs resolves the pinned descriptor, never the path again.
            fs::set_permissions(
                format!("/proc/self/fd/{}", target.as_raw_fd()),
                fs::Permissions::from_mode(meta.mode() & 0o777 | special),
            )
            .with_context(|| format!("restoring image mode at {path:?}"))?;
        }
    }
    ensure!(
        file.fill_buf()?.is_empty(),
        "unexpected bytes in image ownership index"
    );
    if unmapped > 0 {
        eprintln!("bolt: {unmapped} image files have owners above the mapped ID range and stay owned by root");
    }
    Ok(())
}

// Open only pinned entries of the image tree. Refuse symlinked parents, magic
// links, directory escapes and mount changes. O_PATH|O_NOFOLLOW can select a
// terminal symlink itself.
fn open_beneath(root: &File, path: &CStr) -> std::io::Result<File> {
    open_at(
        root,
        path,
        libc::O_PATH | libc::O_NOFOLLOW,
        libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV,
    )
}

/// Read a small account file as a container would, with symlinks resolved
/// against the image root. Minimal images may not have one.
pub(super) fn read_account_file(root: &File, path: &CStr) -> Result<Vec<u8>> {
    let resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_MAGICLINKS;
    let mut data = Vec::new();
    match open_at(root, path, libc::O_RDONLY | libc::O_NONBLOCK, resolve) {
        Ok(file) => {
            ensure!(file.metadata()?.is_file(), "invalid {path:?}");
            file.take(4 << 20).read_to_end(&mut data)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading image file {path:?}")),
    }
    Ok(data)
}

fn open_at(root: &File, path: &CStr, flags: i32, resolve: u64) -> std::io::Result<File> {
    // SAFETY: initialized open_how, a live directory and a terminated path.
    unsafe {
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = (flags | libc::O_CLOEXEC) as u64;
        how.resolve = resolve;
        let fd = libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        ) as i32;
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}
