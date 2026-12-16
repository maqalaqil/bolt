//! Write a container's files as a tar stream, with the names that Docker's
//! clients expect for a copied file, directory or directory content.
use super::tree::{self, Tree};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    rc::Rc,
};
use tar::{Builder, EntryType, Header};

const CAPABILITY: &std::ffi::CStr = c"security.capability";
const ARCHIVED: &str = "SCHILY.xattr.security.capability";

const NAME: usize = 100;

pub(super) struct Packer<W: Write> {
    out: Builder<W>,
    /// The first name of every file that has several.
    linked: HashMap<(u64, u64), PathBuf>,
    /// Record this user instead of the real one.
    owner: Option<(u32, u32)>,
}

impl<W: Write> Packer<W> {
    pub(super) fn new(out: W) -> Self {
        Self {
            out: Builder::new(out),
            linked: HashMap::new(),
            owner: None,
        }
    }

    pub(super) fn owned_by(self, owner: Option<(u32, u32)>) -> Self {
        Self { owner, ..self }
    }

    pub(super) fn finish(self) -> Result<W> {
        Ok(self.out.into_inner()?)
    }

    /// Add one entry of the container and everything below it. `at` is its
    /// path in the container and `name` the one in the archive.
    pub(super) fn add(&mut self, tree: &Tree, file: &File, at: &Path, name: &Path) -> Result<()> {
        self.entry(file, name).with_context(|| at_path(at))?;
        if file.metadata()?.is_dir() {
            self.content(tree, file, at, name)?;
        }
        Ok(())
    }

    pub(super) fn content(
        &mut self,
        tree: &Tree,
        file: &File,
        at: &Path,
        name: &Path,
    ) -> Result<()> {
        // Without recursion, a container cannot exhaust the stack.
        let mut pending: Vec<(Rc<File>, PathBuf, PathBuf, Vec<OsString>)> = Vec::new();
        let dir = Rc::new(file.try_clone()?);
        pending.push((dir, at.into(), name.into(), listing(tree, file)?));
        while let Some((dir, at, name, names)) = pending.last_mut() {
            let Some(next) = names.pop() else {
                pending.pop();
                continue;
            };
            let (at, name) = (at.join(&next), join(name, &next));
            let file = match tree.child(dir, &at, &next) {
                // A running container can remove files at any time.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result.with_context(|| at_path(&at))?,
            };
            self.entry(&file, &name).with_context(|| at_path(&at))?;
            if file.metadata()?.is_dir() {
                let names = listing(tree, &file).with_context(|| at_path(&at))?;
                pending.push((file, at, name, names));
            }
        }
        Ok(())
    }

    fn entry(&mut self, file: &File, name: &Path) -> Result<()> {
        let meta = file.metadata()?;
        let mut header = Header::new_gnu();
        header.set_mode(meta.mode() & 0o7777);
        let (uid, gid) = self.owner.unwrap_or((meta.uid(), meta.gid()));
        header.set_uid(uid.into());
        header.set_gid(gid.into());
        header.set_mtime(meta.mtime().max(0) as u64);
        header.set_size(0);
        let kind = meta.mode() & libc::S_IFMT;
        let name = if kind == libc::S_IFDIR {
            header.set_entry_type(EntryType::Directory);
            let mut name = name.as_os_str().to_owned();
            if !name.as_bytes().ends_with(b"/") {
                name.push("/");
            }
            PathBuf::from(name)
        } else {
            name.to_owned()
        };
        if kind != libc::S_IFDIR && meta.nlink() > 1 {
            let id = (meta.dev(), meta.ino());
            if let Some(first) = self.linked.get(&id) {
                header.set_entry_type(EntryType::Link);
                let first = first.clone();
                return self.append(&mut header, &name, Some(&first), io::empty());
            }
            self.linked.insert(id, name.clone());
        }
        match kind {
            libc::S_IFREG => {
                let content = File::open(tree::handle(file))?;
                if let Some(value) = capability(&content)? {
                    self.out
                        .append_pax_extensions([(ARCHIVED, value.as_slice())])?;
                }
                header.set_size(meta.len());
                // The file can shrink or grow while it is read. The archive
                // must still have exactly the announced length.
                let content = content.take(meta.len()).chain(io::repeat(0));
                self.append(&mut header, &name, None, content.take(meta.len()))?;
            }
            libc::S_IFLNK => {
                header.set_entry_type(EntryType::Symlink);
                let target = tree::read_link(file)?;
                self.append(&mut header, &name, Some(&target), io::empty())?;
            }
            // Sockets have no archive format. Docker leaves them out, too.
            libc::S_IFSOCK => {}
            _ => {
                header.set_entry_type(match kind {
                    libc::S_IFDIR => EntryType::Directory,
                    libc::S_IFIFO => EntryType::Fifo,
                    libc::S_IFCHR => EntryType::Char,
                    _ => EntryType::Block,
                });
                if matches!(kind, libc::S_IFCHR | libc::S_IFBLK) {
                    header.set_device_major(libc::major(meta.rdev()))?;
                    header.set_device_minor(libc::minor(meta.rdev()))?;
                }
                self.append(&mut header, &name, None, io::empty())?;
            }
        }
        Ok(())
    }

    /// Write names as they are. Docker's clients replace the first part of
    /// each one, so that a leading "./" must not be tidied away.
    fn append(
        &mut self,
        header: &mut Header,
        name: &Path,
        link: Option<&Path>,
        data: impl Read,
    ) -> Result<()> {
        let name = name.as_os_str().as_bytes();
        let link = link.map(|link| link.as_os_str().as_bytes());
        if let Some(link) = link {
            self.long(EntryType::GNULongLink, link)?;
            fill(&mut header.as_old_mut().linkname, link);
        }
        self.long(EntryType::GNULongName, name)?;
        fill(&mut header.as_old_mut().name, name);
        header.set_cksum();
        Ok(self.out.append(header, data)?)
    }

    /// A name that does not fit into the header precedes it.
    fn long(&mut self, kind: EntryType, name: &[u8]) -> Result<()> {
        if name.len() <= NAME {
            return Ok(());
        }
        let mut header = Header::new_gnu();
        fill(&mut header.as_old_mut().name, b"././@LongLink");
        header.set_entry_type(kind);
        header.set_mode(0o644);
        header.set_size(name.len() as u64 + 1);
        header.set_cksum();
        Ok(self.out.append(&header, name.chain(&[0][..]))?)
    }
}

fn fill(field: &mut [u8; NAME], name: &[u8]) {
    let size = name.len().min(NAME);
    field[..size].copy_from_slice(&name[..size]);
}

/// Names in reverse order, so that the next one is always the last.
fn listing(tree: &Tree, dir: &File) -> Result<Vec<OsString>> {
    let mut names = tree.list(dir)?;
    names.reverse();
    Ok(names)
}

/// Keep a leading "." that tells the client to copy only the content.
fn join(name: &Path, next: &std::ffi::OsStr) -> PathBuf {
    let mut joined = name.as_os_str().to_owned();
    if !joined.is_empty() && !joined.as_bytes().ends_with(b"/") {
        joined.push("/");
    }
    joined.push(next);
    joined.into()
}

fn at_path(path: &Path) -> String {
    format!("reading {path:?}")
}

fn capability(file: &File) -> Result<Option<Vec<u8>>> {
    use std::os::fd::AsRawFd;
    let mut value = vec![0u8; 64];
    // SAFETY: a live descriptor, a terminated name and a sized buffer.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            CAPABILITY.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    if size < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(error).context("reading capabilities"),
        };
    }
    value.truncate(size as usize);
    Ok(Some(value))
}

/// Type and permission bits in the numbering that Go programs use.
pub(super) fn go_mode(meta: &Metadata) -> u32 {
    let mode = meta.mode();
    let kind = match mode & libc::S_IFMT {
        libc::S_IFDIR => 1 << 31,
        libc::S_IFLNK => 1 << 27,
        libc::S_IFBLK => 1 << 26,
        libc::S_IFCHR => 1 << 26 | 1 << 21,
        libc::S_IFIFO => 1 << 25,
        libc::S_IFSOCK => 1 << 24,
        _ => 0,
    };
    let special = [
        (libc::S_ISUID, 1 << 23),
        (libc::S_ISGID, 1 << 22),
        (libc::S_ISVTX, 1 << 20),
    ];
    special
        .iter()
        .filter(|(bit, _)| mode & bit != 0)
        .fold(kind | mode & 0o777, |all, (_, bit)| all | bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_kept_as_they_are() -> Result<()> {
        let long = format!("./{}", "x".repeat(150));
        let mut packer = Packer::new(Vec::new());
        for (name, link) in [("./e/x", "./y"), (&long, &long), ("./", "../z")] {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            let link = Some(Path::new(link));
            packer.append(&mut header, Path::new(name), link, io::empty())?;
        }
        let data = packer.finish()?;
        let mut archive = tar::Archive::new(&data[..]);
        let mut found = Vec::new();
        for entry in archive.entries()? {
            let entry = entry?;
            let link = entry.link_name_bytes().context("missing link")?;
            found.push((entry.path_bytes().into_owned(), link.into_owned()));
        }
        let expected = [("./e/x", "./y"), (&long, &long), ("./", "../z")]
            .map(|(name, link)| (name.as_bytes().to_vec(), link.as_bytes().to_vec()));
        assert_eq!(found, expected);
        Ok(())
    }
}
