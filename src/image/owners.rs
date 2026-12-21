//! Imports run as the unprivileged launcher and extract every file under its
//! own identity. Record sparse archive ownership and special mode bits
//! separately. The first launch with mapped IDs applies them to the image
//! tree in place, so later launches need no per-container work.
use super::lookup::open_at;
use crate::runtime::accounts::{self, Account};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

// Version 1 has no mode word before each path. Version 2 has no file
// capabilities. Their length is in the upper half of the mode word and their
// bytes follow the path.
const VERSIONS: [&[u8; 8]; 3] = [b"BOLTOWN1", b"BOLTOWN2", MAGIC];
const MAGIC: &[u8; 8] = b"BOLTOWN3";
const SPECIAL: u32 = 0o7000;
// Where tar archives keep the attribute and what the kernel calls it.
const ARCHIVED: &str = "SCHILY.xattr.security.capability";
const CAPABILITY: &CStr = c"security.capability";
const MAX_CAPABILITY: usize = 24;

/// Owner IDs, special mode bits and file capability of one archive entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Owner(pub u64, pub u64, pub u32, pub Vec<u8>);

pub(super) fn of(entry: &tar::Entry<impl Read>, special: u32) -> Result<Owner> {
    let header = entry.header();
    Ok(Owner(
        header.uid().unwrap_or(u64::MAX),
        header.gid().unwrap_or(u64::MAX),
        special,
        Vec::new(),
    ))
}

/// An index written by this version. Older ones are rebuilt on import.
pub(super) fn current(index: &Path) -> bool {
    let mut magic = [0; 8];
    File::open(index)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| &magic == MAGIC)
}

/// The permissions of an image's root. The tree itself gets them only with
/// its owners.
pub(super) fn root_mode(index: &Path) -> Result<u32> {
    let mut file = File::open(index)?;
    ensure!(&read::<8>(&mut file)? == MAGIC, "outdated ownership record");
    Ok(u32::from_le_bytes(read(&mut file)?))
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
        let capability = if kind.is_file() {
            file_capability(&mut entry)?
        } else {
            Vec::new()
        };
        if (ids == (0, 0) && special == 0 && capability.is_empty()) || kind.is_hard_link() {
            owners.remove(&path);
        } else {
            owners.insert(path, Owner(ids.0, ids.1, special, capability));
        }
        if let Some(root) = root {
            // As in Archive::unpack, delay directory permissions until all
            // children have been extracted and keep ownership changes off.
            if kind.is_dir() {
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
    write(index, root_mode, &owners)
}

pub(super) fn write(index: &Path, root_mode: u32, owners: &BTreeMap<PathBuf, Owner>) -> Result<()> {
    let mut file = BufWriter::new(File::create(index)?);
    file.write_all(MAGIC)?;
    file.write_all(&root_mode.to_le_bytes())?;
    file.write_all(&(owners.len() as u64).to_le_bytes())?;
    for (name, Owner(uid, gid, special, capability)) in owners {
        let path = name.as_os_str().as_bytes();
        file.write_all(&u32::try_from(path.len())?.to_le_bytes())?;
        file.write_all(&uid.to_le_bytes())?;
        file.write_all(&gid.to_le_bytes())?;
        file.write_all(&(special | (capability.len() as u32) << 16).to_le_bytes())?;
        file.write_all(path)?;
        file.write_all(capability)?;
    }
    file.flush()?;
    Ok(())
}

/// The root mode and owners of a current record, by path.
pub(super) fn read_index(index: &Path) -> Result<(u32, BTreeMap<PathBuf, Owner>)> {
    let mut file = BufReader::new(File::open(index)?);
    ensure!(&read::<8>(&mut file)? == MAGIC, "outdated ownership record");
    let root_mode = u32::from_le_bytes(read(&mut file)?);
    let count = u64::from_le_bytes(read(&mut file)?);
    let mut owners = BTreeMap::new();
    for _ in 0..count {
        let len = u32::from_le_bytes(read(&mut file)?) as usize;
        let uid = u64::from_le_bytes(read(&mut file)?);
        let gid = u64::from_le_bytes(read(&mut file)?);
        let mode = u32::from_le_bytes(read(&mut file)?);
        let extra = (mode >> 16) as usize;
        ensure!((1..4096).contains(&len), "invalid image owner path");
        ensure!(extra <= MAX_CAPABILITY, "invalid image file capability");
        let mut path = vec![0; len];
        file.read_exact(&mut path)?;
        let mut capability = vec![0; extra];
        file.read_exact(&mut capability)?;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&path));
        owners.insert(path, Owner(uid, gid, mode & 0xffff, capability));
    }
    ensure!(
        file.fill_buf()?.is_empty(),
        "unexpected bytes in image ownership index"
    );
    Ok((root_mode, owners))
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

/// Safe to return to Docker clients without exposing the host store path.
#[derive(Debug)]
pub(crate) struct MissingOwnership;

impl std::fmt::Display for MissingOwnership {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("non-root jobs need image ownership metadata, reimport or pull the image again")
    }
}

fn apply(index: &Path, root: &Path) -> Result<()> {
    let index = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(index)
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => anyhow::Error::new(e).context(MissingOwnership),
            _ => anyhow::Error::new(e).context("opening image ownership metadata"),
        })?;
    ensure!(index.metadata()?.is_file(), "invalid ownership index");
    let mut file = BufReader::new(index);
    let magic = read::<8>(&mut file)?;
    ensure!(VERSIONS.contains(&&magic), "invalid image ownership record");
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
        let mode = if &magic == VERSIONS[0] {
            0
        } else {
            u32::from_le_bytes(read(&mut file)?)
        };
        let (special, extra) = (mode & 0xffff, (mode >> 16) as usize);
        ensure!(special & !SPECIAL == 0, "invalid image file mode");
        ensure!((1..4096).contains(&len), "invalid image owner path");
        let mut path = vec![0; len];
        file.read_exact(&mut path)?;
        let path = CString::new(path)?;
        ensure!(extra <= MAX_CAPABILITY, "invalid image file capability");
        let mut capability = vec![0; extra];
        file.read_exact(&mut capability)?;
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
        if !capability.is_empty() && meta.is_file() {
            // Linux ties the attribute to the namespace that sets it, so it
            // has no effect for a process outside this account's containers.
            set_capability(&target, &capability)
                .with_context(|| format!("restoring file capabilities at {path:?}"))?;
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

pub(super) fn file_capability(entry: &mut tar::Entry<impl Read>) -> Result<Vec<u8>> {
    let Some(extensions) = entry.pax_extensions()? else {
        return Ok(Vec::new());
    };
    for extension in extensions {
        let extension = extension?;
        if extension.key_bytes() == ARCHIVED.as_bytes() {
            let value = extension.value_bytes();
            ensure!(
                matches!(value.len(), 12 | 20 | 24),
                "invalid file capability in archive"
            );
            return Ok(value.to_vec());
        }
    }
    Ok(Vec::new())
}

fn set_capability(target: &File, value: &[u8]) -> std::io::Result<()> {
    let path = CString::new(format!("/proc/self/fd/{}", target.as_raw_fd()))?;
    // SAFETY: terminated strings and a buffer with its exact length. procfs
    // resolves the pinned descriptor.
    let code = unsafe {
        libc::setxattr(
            path.as_ptr(),
            CAPABILITY.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if code < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Read a file's capabilities in the form that archives use, for snapshots.
pub(crate) fn archived_capability(path: &Path) -> Result<Option<(&'static str, Vec<u8>)>> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut value = vec![0u8; MAX_CAPABILITY];
    // SAFETY: terminated strings and a writable buffer of the given length.
    let size = unsafe {
        libc::lgetxattr(
            name.as_ptr(),
            CAPABILITY.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    if size < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(error).with_context(|| format!("reading capabilities of {path:?}")),
        };
    }
    value.truncate(size as usize);
    Ok(Some((ARCHIVED, value)))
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

/// The same for one layer of an image. `None` leaves the answer to the layers
/// below. A deleted file is empty, as a container would not find it either.
pub(super) fn account_file_in_layer(root: &File, path: &CStr) -> Result<Option<Vec<u8>>> {
    let parent = match open_beneath(root, c"etc") {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("reading /etc of an image layer"),
    };
    let whiteout =
        |file: &File| -> Result<bool> { Ok(super::diff::is_whiteout(&file.metadata()?)) };
    // A link such as /etc -> /usr/etc still resolves within this layer.
    if parent.metadata()?.is_symlink() {
        return read_account_file(root, path).map(Some);
    }
    if whiteout(&parent)? {
        return Ok(Some(Vec::new()));
    }
    match open_beneath(root, path) {
        Ok(file) if whiteout(&file)? => Ok(Some(Vec::new())),
        Ok(_) => read_account_file(root, path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let path = PathBuf::from(format!("/proc/self/fd/{}/.", parent.as_raw_fd()));
            // An opaque directory hides the same directory in lower layers.
            Ok(super::diff::is_opaque(&path)?.then(Vec::new))
        }
        Err(e) => Err(e).with_context(|| format!("reading image file {path:?}")),
    }
}
