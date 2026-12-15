//! The shared store stays owned by the unprivileged launcher. Record sparse
//! archive ownership separately, then restore it only on a private overlay.
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"BOLTOWN1";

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
        if ids == (0, 0) || header.entry_type().is_hard_link() {
            owners.remove(&path);
        } else {
            owners.insert(path, ids);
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
    for (name, (uid, gid)) in owners {
        let path = name.as_os_str().as_bytes();
        file.write_all(&u32::try_from(path.len())?.to_le_bytes())?;
        file.write_all(&uid.to_le_bytes())?;
        file.write_all(&gid.to_le_bytes())?;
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

pub(crate) fn restore_owners(store: &Path, digest: &str, root: &Path) -> Result<()> {
    let index = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(store.join("owners").join(digest))
        .context("non-root jobs need image ownership metadata, reimport or pull the image again")?;
    ensure!(index.metadata()?.is_file(), "invalid ownership index");
    let mut file = BufReader::new(index);
    ensure!(
        &read::<8>(&mut file)? == MAGIC,
        "invalid image ownership record"
    );
    let root_mode = u32::from_le_bytes(read(&mut file)?);
    ensure!(root_mode <= 0o777, "invalid image root mode");
    let root = File::open(root)?;
    root.set_permissions(fs::Permissions::from_mode(root_mode))?;
    let count = u64::from_le_bytes(read(&mut file)?);
    for _ in 0..count {
        let len = u32::from_le_bytes(read(&mut file)?) as usize;
        let uid = u64::from_le_bytes(read(&mut file)?);
        let gid = u64::from_le_bytes(read(&mut file)?);
        ensure!(
            uid <= 65536 && gid <= 65536,
            "unmapped image owner {uid}:{gid}"
        );
        ensure!((1..4096).contains(&len), "invalid image owner path");
        let mut path = vec![0; len];
        file.read_exact(&mut path)?;
        let path = CString::new(path)?;
        // SAFETY: open only pinned entries below the private overlay. Refuse
        // symlinked parents, magic links, directory escapes and mount changes.
        // O_PATH|O_NOFOLLOW can select a terminal symlink itself.
        let target = unsafe {
            let mut how: libc::open_how = std::mem::zeroed();
            how.flags = (libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64;
            how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
            let fd = libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                path.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            ) as i32;
            if fd < 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("opening image owner path {path:?}"));
            }
            File::from_raw_fd(fd)
        };
        let meta = target.metadata()?;
        ensure!(
            meta.is_dir() || meta.nlink() == 1,
            "non-root ownership of hard-linked files is unsupported"
        );
        // SAFETY: the empty path targets only the pinned inode. The
        // filesystem copies changes up into this job's private scratch.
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
    }
    ensure!(
        file.fill_buf()?.is_empty(),
        "unexpected bytes in image ownership index"
    );
    Ok(())
}
