//! Write copied files into a stage. The destination is the stage's merged
//! tree, so its own symlinks apply, but they can never lead outside.
use super::{
    beneath::{self, check},
    mode::Mode,
    plan::Unsupported,
    state::Copy,
    tree::{c_name, Entry, Item, Tree, Type},
};
use crate::runtime::accounts;
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, OsStr, OsString},
    fs::File,
    io::{self, Read, Seek},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

/// Below this, starting threads costs more than they save.
const PARALLEL_FILES: usize = 64;
const PARALLEL_BYTES: u64 = 8 << 20;
const MAX_THREADS: usize = 8;

const NOW: libc::timespec = libc::timespec {
    tv_sec: 0,
    tv_nsec: libc::UTIME_NOW,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    uid: u32,
    gid: u32,
}

const ROOT: Owner = Owner { uid: 0, gid: 0 };

/// Sources of one copy that come from the same place.
pub struct Part<'a> {
    pub tree: &'a Tree,
    pub items: Vec<Item>,
    /// Extract archives instead of copying them.
    pub unpack: bool,
}

pub struct Writer<'a> {
    root: &'a File,
    owner: Option<Owner>,
    mode: Option<Mode>,
    /// The first copy of each file with several links.
    linked: HashMap<(u64, u64), OsString>,
    /// Directory times, set after their entries exist.
    times: Vec<(OsString, (i64, i64))>,
}

/// Read a small account file of the stage. A missing one is empty.
fn account_file(root: &File, path: &str) -> Result<Vec<u8>> {
    const LIMIT: u64 = 1 << 20;
    let Ok(file) = beneath::open(root, path, libc::O_RDONLY | libc::O_NONBLOCK)? else {
        return Ok(Vec::new());
    };
    if !file.metadata()?.is_file() {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn identify(root: &File, user: &str) -> Result<Owner> {
    // A bare number is both the user and the group.
    let full = if !user.contains(':') && user.bytes().all(|b| b.is_ascii_digit()) {
        format!("{user}:{user}")
    } else if user.starts_with(':') {
        format!("0{user}")
    } else {
        user.to_owned()
    };
    let account = accounts::resolve(
        &crate::config::User::parse(&full)?,
        &[],
        &account_file(root, "etc/passwd")?,
        &account_file(root, "etc/group")?,
    )?;
    Ok(Owner {
        uid: account.uid,
        gid: account.gid,
    })
}

fn unchanged(entry: &Entry, now: &std::fs::Metadata) -> bool {
    (now.dev(), now.ino(), now.size()) == (entry.inode.0, entry.inode.1, entry.size)
        && (now.mtime(), now.mtime_nsec()) == entry.mtime
        && (now.ctime(), now.ctime_nsec()) == entry.ctime
}

fn split(path: &OsStr) -> (&OsStr, &OsStr) {
    let path = Path::new(path);
    (
        path.parent().map_or(OsStr::new(""), Path::as_os_str),
        path.file_name().unwrap_or_default(),
    )
}

fn join(parent: &OsStr, name: &OsStr) -> OsString {
    Path::new(parent).join(name).into_os_string()
}

impl<'a> Writer<'a> {
    pub fn new(root: &'a File, chown: Option<&str>, chmod: Option<&str>) -> Result<Self> {
        let mode = chmod.map(Mode::parse).transpose()?;
        Ok(Self {
            root,
            owner: chown.map(|user| identify(root, user)).transpose()?,
            mode,
            linked: HashMap::new(),
            times: Vec::new(),
        })
    }

    /// WORKDIR creates missing directories for the stage's current user.
    pub fn workdir(root: &File, path: &str, user: &str) -> Result<()> {
        let owner = if user.is_empty() {
            None
        } else {
            Some(identify(root, user)?)
        };
        let writer = Writer {
            root,
            owner,
            mode: None,
            linked: HashMap::new(),
            times: Vec::new(),
        };
        writer.directories(OsStr::new(path.trim_start_matches('/')))
    }

    fn change(&self, mode: u32, directory: bool) -> u32 {
        let change = self.mode.as_ref();
        change.map_or(mode, |change| change.apply(mode, directory))
    }

    fn parent(&self, path: &OsStr) -> Result<(File, CString)> {
        let (parent, name) = split(path);
        ensure!(!name.is_empty(), "invalid destination");
        let parent = beneath::open(self.root, parent, libc::O_PATH | libc::O_DIRECTORY)?
            .with_context(|| format!("opening destination directory {parent:?}"))?;
        Ok((parent, c_name(name)?))
    }

    /// Open a directory of the stage. The last part of the path can be a
    /// symlink too, so calls that take a name could follow it to the host.
    fn existing(&self, path: &OsStr) -> Result<File> {
        beneath::open(self.root, path, libc::O_PATH | libc::O_DIRECTORY)?
            .with_context(|| format!("opening destination directory {path:?}"))
    }

    /// Create each missing directory of a path.
    fn directories(&self, path: &OsStr) -> Result<()> {
        if path.is_empty() {
            return Ok(());
        }
        let mut missing = Vec::new();
        let mut at = Path::new(path);
        while !at.as_os_str().is_empty() {
            match beneath::open(self.root, at, libc::O_PATH)? {
                Ok(file) => {
                    ensure!(
                        file.metadata()?.is_dir(),
                        "cannot copy into {at:?}, it is not a directory"
                    );
                    break;
                }
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => missing.push(at),
                Err(error) => return Err(error).with_context(|| format!("opening {at:?}")),
            }
            at = at.parent().unwrap_or(Path::new(""));
        }
        for path in missing.into_iter().rev() {
            let (parent, name) = self.parent(path.as_os_str())?;
            // SAFETY: a live descriptor and name.
            check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) })
                .with_context(|| format!("creating {path:?}"))?;
            // Like mkdir, keep the group and mode of a setgid parent. Docker
            // also gives these directories the mode that the build asks for.
            if let Some(owner) = self.owner {
                self.finish(&parent, &name, owner, None)?;
            }
            if let Some(mode) = self.mode.as_ref().and_then(Mode::destination) {
                // SAFETY: a live descriptor and name of a new directory.
                check(unsafe { libc::fchmodat(parent.as_raw_fd(), name.as_ptr(), mode, 0) })?;
            }
        }
        Ok(())
    }

    // Change the owner first: that clears setuid and setgid.
    fn finish(&self, parent: &File, name: &CStr, owner: Owner, mode: Option<u32>) -> Result<()> {
        // SAFETY: a live descriptor and name, and no symlink is followed.
        unsafe {
            check(libc::fchownat(
                parent.as_raw_fd(),
                name.as_ptr(),
                owner.uid,
                owner.gid,
                libc::AT_SYMLINK_NOFOLLOW,
            ))
            .with_context(|| format!("setting owner {}:{}", owner.uid, owner.gid))?;
            if let Some(mode) = mode {
                check(libc::fchmodat(parent.as_raw_fd(), name.as_ptr(), mode, 0))
                    .context("setting the mode")?;
            }
        }
        Ok(())
    }

    fn time(&self, parent: &File, name: &CStr, mtime: (i64, i64)) -> Result<()> {
        let times = [
            NOW,
            libc::timespec {
                tv_sec: mtime.0 as _,
                tv_nsec: mtime.1 as _,
            },
        ];
        // SAFETY: the array holds both times that the call reads.
        check(unsafe {
            libc::utimensat(
                parent.as_raw_fd(),
                name.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })
        .context("setting the modification time")?;
        Ok(())
    }

    // A file replaces a file, never a directory.
    fn clear(&self, parent: &File, name: &CStr, path: &OsStr) -> Result<()> {
        // SAFETY: a live descriptor and name.
        match check(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) }) {
            Ok(_) => Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
            Err(error) if matches!(error.raw_os_error(), Some(libc::EISDIR | libc::EPERM)) => {
                bail!("cannot replace directory {path:?} with a file")
            }
            Err(error) => Err(error).with_context(|| format!("replacing {path:?}")),
        }
    }

    /// Apply a whole COPY or ADD.
    pub fn copy(&mut self, copy: &Copy, parts: &[Part]) -> Result<()> {
        let target = OsString::from(copy.target.trim_matches('/'));
        let wants_directory = copy.target.ends_with('/');
        let all = parts
            .iter()
            .flat_map(|part| part.items.iter().map(move |item| (part, item)));
        for (Part { tree, unpack, .. }, item) in all {
            if item.directory {
                self.directories(&target)?;
                // Directories, links and devices first, in their order. A file
                // counts as a hard link only if this copy has its twin: the
                // store links image files into flat trees at any time.
                let mut seen: HashMap<(u64, u64), usize> = HashMap::new();
                for entry in item.entries.iter().filter(|e| e.links > 1) {
                    *seen.entry(entry.inode).or_default() += 1;
                }
                let mut files = Vec::new();
                for entry in &item.entries {
                    let twin = entry.links > 1 && seen.get(&entry.inode) > Some(&1);
                    if entry.kind == Type::File && !twin {
                        files.push(entry);
                    } else {
                        self.entry(tree, entry, &target)?;
                    }
                }
                self.files(tree, &files, &target)?;
                continue;
            }
            let entry = &item.entries[0];
            if *unpack && self.unpack(tree, entry, &target)? {
                continue;
            }
            let directory = wants_directory || self.is_directory(&target)?;
            self.place(entry, &target, directory, |writer, entry, parent| {
                writer.entry(tree, entry, parent)
            })?;
        }
        for (name, text) in &copy.inline {
            let directory = wants_directory || self.is_directory(&target)?;
            let path = if directory {
                join(&target, OsStr::new(name))
            } else {
                target.clone()
            };
            self.directories(split(&path).0)?;
            self.file(&path, &mut text.as_bytes(), 0o644, ROOT, None)?;
        }
        self.settle()
    }

    fn place(
        &mut self,
        entry: &Entry,
        target: &OsStr,
        directory: bool,
        write: impl FnOnce(&mut Self, &Entry, &OsStr) -> Result<()>,
    ) -> Result<()> {
        if directory {
            self.directories(target)?;
            return write(self, entry, target);
        }
        let (parent, name) = split(target);
        self.directories(parent)?;
        let renamed = Entry {
            name: name.to_owned(),
            ..entry.clone()
        };
        write(self, &renamed, parent)
    }

    fn is_directory(&self, path: &OsStr) -> Result<bool> {
        Ok(match beneath::open(self.root, path, libc::O_PATH)? {
            Ok(file) => file.metadata()?.is_dir(),
            Err(_) => false,
        })
    }

    fn settle(&mut self) -> Result<()> {
        for (path, mtime) in std::mem::take(&mut self.times).into_iter().rev() {
            self.time(&self.existing(&path)?, c".", mtime)?;
        }
        Ok(())
    }

    /// Files with one link do not depend on each other once their
    /// directories exist, so several threads write them. All threads end
    /// before this returns, so the caller can fork again.
    fn files(&self, tree: &Tree, files: &[&Entry], target: &OsStr) -> Result<()> {
        let bytes: u64 = files.iter().map(|entry| entry.size).sum();
        let threads = if files.len() < PARALLEL_FILES && bytes < PARALLEL_BYTES {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MAX_THREADS)
                .min(files.len())
        };
        let next = AtomicUsize::new(0);
        let run = || -> Result<()> {
            loop {
                let Some(entry) = files.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    return Ok(());
                };
                let path = join(target, &entry.name);
                let written = self
                    .file_entry(tree, entry, &path)
                    .with_context(|| format!("copying to {:?}", Path::new("/").join(&path)));
                if written.is_err() {
                    // The others stop at their next file.
                    next.store(files.len(), Ordering::Relaxed);
                }
                written?;
            }
        };
        std::thread::scope(|scope| {
            let others: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
            let mine = run();
            let theirs = others
                .into_iter()
                .map(|thread| thread.join().expect("copy worker panicked"));
            [mine].into_iter().chain(theirs).collect()
        })
    }

    fn file_entry(&self, tree: &Tree, entry: &Entry, path: &OsStr) -> Result<()> {
        let from = Owner {
            uid: entry.uid,
            gid: entry.gid,
        };
        let mut source = beneath::open(
            &tree.root,
            &entry.source,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )?
        .context("the source changed during the build")?;
        let made = self.create(path)?;
        io::copy(&mut source, &mut &made.2).context("copying the content")?;
        // The cache key describes the content that was scanned.
        ensure!(
            !tree.context || unchanged(entry, &source.metadata()?),
            "{:?} changed during the build",
            entry.source
        );
        if !tree.context {
            attributes(&source, &made.2)?;
        }
        self.complete(made, entry.mode, from, Some(entry.mtime))
    }

    fn entry(&mut self, tree: &Tree, entry: &Entry, target: &OsStr) -> Result<()> {
        let path = join(target, &entry.name);
        let path = path.as_os_str();
        let from = Owner {
            uid: entry.uid,
            gid: entry.gid,
        };
        (|| -> Result<()> {
            match entry.kind {
                Type::Directory if entry.name.is_empty() => {
                    // Docker gives the destination itself the source's time,
                    // the mode only when the build asks for one, and the
                    // owner only when it creates the directory.
                    let path = Path::new(
                        path.to_str()
                            .map_or(path, |p| OsStr::new(p.trim_end_matches('/'))),
                    )
                    .as_os_str()
                    .to_owned();
                    let mode = self.mode.as_ref().and_then(Mode::destination);
                    if let (false, Some(mode)) = (path.is_empty(), mode) {
                        let directory = self.existing(&path)?;
                        let place = beneath::c_path(beneath::proc_path(&directory))?;
                        // SAFETY: a live path.
                        check(unsafe { libc::chmod(place.as_ptr(), mode) })?;
                    }
                    self.times.push((path, entry.mtime));
                    Ok(())
                }
                Type::Directory => self.directory(path, entry.mode, from, entry.mtime),
                Type::Symlink => self.symlink(path, &entry.content, from, entry.mtime),
                Type::Special => self.special(path, entry, from),
                Type::File => {
                    if entry.links > 1 {
                        if let Some(first) = self.linked.get(&entry.inode).cloned() {
                            return self.hard_link(path, &first);
                        }
                        self.linked.insert(entry.inode, path.to_owned());
                    }
                    self.file_entry(tree, entry, path)
                }
            }
        })()
        .with_context(|| format!("copying to {:?}", Path::new("/").join(path)))
    }

    fn directory(
        &mut self,
        path: &OsStr,
        mode: u32,
        owner: Owner,
        mtime: (i64, i64),
    ) -> Result<()> {
        let (parent, name) = self.parent(path)?;
        // SAFETY: a live descriptor and name.
        let made = check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) });
        if let Err(error) = made {
            ensure!(error.kind() == io::ErrorKind::AlreadyExists, error);
            let stat = beneath::stat_at(parent.as_raw_fd(), &name)?;
            ensure!(
                stat.st_mode & libc::S_IFMT == libc::S_IFDIR,
                "a file or link with this name already exists"
            );
        }
        self.finish(
            &parent,
            &name,
            self.owner.unwrap_or(owner),
            Some(self.change(mode, true)),
        )?;
        self.times.push((path.to_owned(), mtime));
        Ok(())
    }

    fn symlink(&self, path: &OsStr, target: &[u8], owner: Owner, mtime: (i64, i64)) -> Result<()> {
        let (parent, name) = self.parent(path)?;
        self.clear(&parent, &name, path)?;
        let target = CString::new(target)?;
        // SAFETY: live strings and descriptor. The target is only stored.
        check(unsafe { libc::symlinkat(target.as_ptr(), parent.as_raw_fd(), name.as_ptr()) })?;
        self.finish(&parent, &name, self.owner.unwrap_or(owner), None)?;
        self.time(&parent, &name, mtime)
    }

    fn special(&self, path: &OsStr, entry: &Entry, owner: Owner) -> Result<()> {
        let (parent, name) = self.parent(path)?;
        self.clear(&parent, &name, path)?;
        let kind = (entry.device >> 32) as u32;
        let device = (entry.device & 0xffff_ffff) as libc::dev_t;
        // SAFETY: a live descriptor and name, and plain integers.
        check(unsafe {
            libc::mknodat(
                parent.as_raw_fd(),
                name.as_ptr(),
                (kind | 0o600) as libc::mode_t,
                device,
            )
        })
        .context("creating a special file")?;
        self.finish(
            &parent,
            &name,
            self.owner.unwrap_or(owner),
            Some(self.change(entry.mode, false)),
        )?;
        self.time(&parent, &name, entry.mtime)
    }

    fn hard_link(&self, path: &OsStr, first: &OsStr) -> Result<()> {
        let (from, source) = self.parent(first)?;
        let (parent, name) = self.parent(path)?;
        self.clear(&parent, &name, path)?;
        // SAFETY: live descriptors and names, and no symlink is followed.
        check(unsafe {
            libc::linkat(
                from.as_raw_fd(),
                source.as_ptr(),
                parent.as_raw_fd(),
                name.as_ptr(),
                0,
            )
        })
        .context("creating a hard link")?;
        Ok(())
    }

    fn create(&self, path: &OsStr) -> Result<(File, CString, File)> {
        let (parent, name) = self.parent(path)?;
        self.clear(&parent, &name, path)?;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        let file = beneath::open_at(&parent, &name, flags, 0o600)?;
        Ok((parent, name, file))
    }

    fn complete(
        &self,
        (parent, name, file): (File, CString, File),
        mode: u32,
        owner: Owner,
        mtime: Option<(i64, i64)>,
    ) -> Result<()> {
        let capability = read_attribute(&file, CAPABILITY)?;
        self.finish(
            &parent,
            &name,
            self.owner.unwrap_or(owner),
            Some(self.change(mode, false)),
        )?;
        // A new owner clears file capabilities too.
        if let Some(value) = capability {
            write_attribute(&file, CAPABILITY, &value)?;
        }
        match mtime {
            Some(mtime) => self.time(&parent, &name, mtime),
            None => Ok(()),
        }
    }

    fn file(
        &self,
        path: &OsStr,
        content: &mut dyn Read,
        mode: u32,
        owner: Owner,
        mtime: Option<(i64, i64)>,
    ) -> Result<()> {
        let made = self.create(path)?;
        io::copy(content, &mut &made.2)?;
        self.complete(made, mode, owner, mtime)
    }

    /// ADD unpacks a local tar archive instead of copying it.
    fn unpack(&mut self, tree: &Tree, entry: &Entry, target: &OsStr) -> Result<bool> {
        let source = beneath::open(
            &tree.root,
            &entry.source,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )??;
        self.unpack_file(source, target)
    }

    /// False if this is not an archive.
    fn unpack_file(&mut self, mut source: File, target: &OsStr) -> Result<bool> {
        let mut start = [0; 6];
        let count = source.read(&mut start)?;
        source.rewind()?;
        match &start[..count] {
            [0x1f, 0x8b, ..] => {
                let open = |file: &File| -> Result<_> {
                    Ok(flate2::read::MultiGzDecoder::new(file.try_clone()?))
                };
                if !is_tar(open(&source)?) {
                    return Ok(false);
                }
                source.rewind()?;
                self.extract(open(&source)?, target)?;
            }
            [0x28, 0xb5, 0x2f, 0xfd, ..] => {
                let open = |file: &File| -> Result<_> {
                    let file = io::BufReader::new(file.try_clone()?);
                    ruzstd::decoding::StreamingDecoder::new(file)
                        .map_err(|error| anyhow::anyhow!("invalid zstd file: {error}"))
                };
                if !is_tar(open(&source)?) {
                    return Ok(false);
                }
                source.rewind()?;
                self.extract(open(&source)?, target)?;
            }
            [b'B', b'Z', b'h', ..] => return self.unpack_with("bzip2", &source, target),
            [0xfd, b'7', b'z', b'X', b'Z', 0] => return self.unpack_with("xz", &source, target),
            _ => {
                if !is_tar(&source) {
                    return Ok(false);
                }
                source.rewind()?;
                self.extract(&source, target)?;
            }
        }
        Ok(true)
    }

    /// Unpack a context that a client sent. Its files belong to root, as they
    /// do for a context that is read from a directory.
    pub fn upload(root: &'a File, reader: impl Read) -> Result<()> {
        let mut writer = Writer::new(root, None, None)?;
        writer.owner = Some(ROOT);
        writer.extract(reader, OsStr::new(""))?;
        writer.settle()
    }

    /// The same for an archive in any format that ADD knows.
    pub fn archive(root: &'a File, source: File) -> Result<bool> {
        let mut writer = Writer::new(root, None, None)?;
        writer.owner = Some(ROOT);
        let known = writer.unpack_file(source, OsStr::new(""))?;
        writer.settle()?;
        Ok(known)
    }

    // These formats are rare enough to leave them to the host's programs, as
    // Docker did for a long time.
    fn unpack_with(&mut self, program: &str, source: &File, target: &OsStr) -> Result<bool> {
        let start = || -> Result<Option<Child>> {
            (&*source).rewind()?;
            let child = Command::new(program)
                .args(["-d", "-c"])
                .stdin(source.try_clone()?)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            match child {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                child => Ok(Some(child.with_context(|| format!("starting {program}"))?)),
            }
        };
        let Some(mut child) = start()? else {
            let reason = format!("ADD of a {program} file without {program} on this machine");
            return Err(Unsupported(reason).into());
        };
        let is_archive = child.stdout.take().is_some_and(is_tar);
        // It may still have output that nobody reads.
        let _ = child.kill();
        child.wait()?;
        if !is_archive {
            return Ok(false);
        }
        let mut child = start()?.with_context(|| format!("{program} is gone"))?;
        let mut output = child.stdout.take().context("no output")?;
        let result = self
            .extract(&mut output, target)
            // Whatever follows the archive, the program must reach its end.
            .and_then(|()| Ok(io::copy(&mut output, &mut io::sink())?));
        drop(output);
        let status = child.wait()?;
        result?;
        ensure!(status.success(), "{program} failed, the file is damaged");
        Ok(true)
    }

    /// Modes come from the archive. Docker ignores --chmod here.
    fn extract(&mut self, reader: impl Read, target: &OsStr) -> Result<()> {
        let mode = self.mode.take();
        self.extract_entries(reader, target)?;
        self.mode = mode;
        Ok(())
    }

    fn extract_entries(&mut self, reader: impl Read, target: &OsStr) -> Result<()> {
        self.directories(target)?;
        let mut archive = tar::Archive::new(reader);
        for next in archive.entries()? {
            let mut entry = next.context("reading the archive")?;
            let Some(name) = plain(&entry.path()?)? else {
                continue;
            };
            let path = join(target, &name);
            self.directories(split(&path).0)?;
            let header = entry.header().clone();
            let owner = Owner {
                uid: number(&header.as_old().uid, header.uid())
                    .and_then(|uid| Ok(u32::try_from(uid)?))
                    .context("invalid owner in the archive")?,
                gid: number(&header.as_old().gid, header.gid())
                    .and_then(|gid| Ok(u32::try_from(gid)?))
                    .context("invalid group in the archive")?,
            };
            let mode = number(&header.as_old().mode, header.mode().map(u64::from))? as u32 & 0o7777;
            let mtime = (number(&header.as_old().mtime, header.mtime())? as i64, 0);
            let kind = header.entry_type();
            (|| -> Result<()> {
                if kind.is_dir() {
                    self.directory(&path, mode, owner, mtime)
                } else if kind.is_symlink() {
                    let link = entry.link_name_bytes().context("missing link target")?;
                    self.symlink(&path, &link, owner, mtime)
                } else if kind.is_hard_link() {
                    let link = entry.link_name()?.context("missing link target")?;
                    let link = plain(&link)?.context("invalid link target")?;
                    self.hard_link(&path, &join(target, &link))
                } else if kind.is_file() || kind.is_gnu_sparse() {
                    self.file(&path, &mut entry, mode, owner, Some(mtime))
                } else {
                    bail!("the archive contains a special file")
                }
            })()
            .with_context(|| format!("unpacking {name:?}"))?;
        }
        Ok(())
    }
}

/// A number of an archive's header. Some programs leave it out, which other
/// readers take as zero.
fn number(field: &[u8], read: io::Result<u64>) -> Result<u64> {
    if field.iter().all(|byte| matches!(byte, 0 | b' ')) {
        return Ok(0);
    }
    Ok(read?)
}

// Archive paths are relative to the destination. `..` could leave it.
fn plain(path: &Path) -> Result<Option<OsString>> {
    let mut clean = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::ParentDir => bail!("the archive contains the path {path:?}"),
            _ => {}
        }
    }
    let clean = clean.into_os_string();
    Ok((!clean.is_empty()).then_some(clean))
}

/// Whether a file that starts with these bytes is an archive. They can end
/// in the middle of the first entry.
pub fn is_tar_start(bytes: &[u8]) -> bool {
    let mut archive = tar::Archive::new(bytes);
    let Ok(entries) = archive.entries() else {
        return false;
    };
    let empty = bytes.len() >= 512 && bytes.iter().all(|byte| *byte == 0);
    empty || matches!(entries.raw(true).next(), Some(Ok(_)))
}

fn is_tar(reader: impl Read) -> bool {
    let mut archive = tar::Archive::new(reader);
    let Ok(mut entries) = archive.entries() else {
        return false;
    };
    matches!(entries.next(), Some(Ok(_)))
}

const CAPABILITY: &CStr = c"security.capability";

// Copies between stages keep capabilities and the image's own attributes.
fn attributes(source: &File, target: &File) -> Result<()> {
    let mut names = vec![0u8; 65536];
    // SAFETY: the buffer is writable for its full length.
    let length =
        unsafe { libc::flistxattr(source.as_raw_fd(), names.as_mut_ptr().cast(), names.len()) };
    if length < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.raw_os_error() == Some(libc::ENOTSUP), error);
        return Ok(());
    }
    for name in names[..length as usize].split_inclusive(|b| *b == 0) {
        let name = CStr::from_bytes_with_nul(name)?;
        let text = name.to_bytes();
        let keep = name == CAPABILITY
            || (text.starts_with(b"user.") && !text.starts_with(b"user.overlay."));
        if keep {
            if let Some(value) = read_attribute(source, name)? {
                write_attribute(target, name, &value)?;
            }
        }
    }
    Ok(())
}

fn read_attribute(file: &File, name: &CStr) -> Result<Option<Vec<u8>>> {
    let mut value = vec![0u8; 65536];
    // SAFETY: the buffer is writable for its full length.
    let length = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    if length < 0 {
        let error = io::Error::last_os_error();
        ensure!(
            matches!(
                error.raw_os_error(),
                Some(libc::ENODATA | libc::ENOTSUP | libc::EPERM)
            ),
            error
        );
        return Ok(None);
    }
    value.truncate(length as usize);
    Ok(Some(value))
}

fn write_attribute(file: &File, name: &CStr, value: &[u8]) -> Result<()> {
    // SAFETY: the value is readable for its full length.
    check(unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    })
    .with_context(|| format!("setting attribute {name:?}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
