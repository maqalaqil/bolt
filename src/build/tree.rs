//! Select the files that a COPY or ADD reads and identify their content. The
//! source is the build context, read in place, or the files of another stage.
use super::{
    beneath,
    hashes::Hashes,
    ignore::{clean, Glob, Ignore, Parent},
};
use crate::image::digest::Hasher;
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashSet,
    ffi::{CStr, CString, OsStr, OsString},
    fs::File,
    os::{
        fd::AsRawFd,
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::Path,
};

#[path = "parents.rs"]
mod parents;

const MAX_DEPTH: usize = 4096;

pub struct Tree {
    pub root: File,
    /// The rules of .dockerignore, for a build context.
    pub ignore: Ignore,
    /// A context belongs to whoever builds it. Its files become root's.
    pub context: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Directory,
    File,
    Symlink,
    /// A named pipe, or a device that only another stage can contain.
    Special,
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Relative to the tree.
    pub source: OsString,
    /// Relative to the destination directory. Empty for a source directory.
    pub name: OsString,
    pub kind: Type,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
    pub inode: (u64, u64),
    pub links: u64,
    pub device: u64,
    /// The target of a symlink, or the content digest of a file.
    pub content: Vec<u8>,
}

/// How a COPY narrows its sources down.
#[derive(Debug, Default)]
pub struct Filter {
    /// Keep the directories that lead to each source.
    pub parents: bool,
    /// Compared with the names below each source directory. With `parents`
    /// that is the whole path.
    pub exclude: Ignore,
}

// The rules that matched a directory: of .dockerignore, and of --exclude.
type Rules = (Parent, Parent);

/// One matched source.
#[derive(Debug, Clone)]
pub struct Item {
    /// A directory's entries go straight into the destination.
    pub directory: bool,
    pub entries: Vec<Entry>,
    /// The source directory has nothing else in it, so it can also be used
    /// in place.
    pub complete: bool,
}

fn join(parent: &OsStr, name: &OsStr) -> OsString {
    if parent.is_empty() {
        return name.to_owned();
    }
    let mut path = parent.to_owned();
    path.push("/");
    path.push(name);
    path
}

impl Tree {
    pub fn context(path: &Path, ignore: Ignore) -> Result<Self> {
        Ok(Self {
            root: File::open(path).context("opening the build context")?,
            ignore,
            context: true,
        })
    }

    pub fn stage(root: File) -> Self {
        Self {
            root,
            ignore: Ignore::default(),
            context: false,
        }
    }

    /// Find every file for these sources, and hash their contents.
    pub fn select(
        &self,
        sources: &[String],
        filter: &Filter,
        hashes: &mut Hashes,
    ) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        let mut known = HashSet::new();
        for source in sources {
            if filter.parents {
                let item = parents::select(self, source, &filter.exclude, &mut known);
                items.push(item.with_context(|| format!("{source:?}"))?);
                continue;
            }
            let path = clean(source);
            let found = if path.contains(['*', '?', '[', '\\']) {
                self.expand(&path)?
            } else {
                vec![OsString::from(&path)]
            };
            ensure!(!found.is_empty(), "{source:?}: no file matches");
            for path in found {
                let item = self.item(&path, &filter.exclude);
                items.push(item.with_context(|| format!("{source:?}"))?);
            }
        }
        hashes.fill(&self.root, &mut items)?;
        Ok(items)
    }

    // Each `/` in the pattern is one directory level, so the search never
    // goes deeper than the pattern itself.
    fn expand(&self, pattern: &str) -> Result<Vec<OsString>> {
        let parts: Vec<&str> = pattern.split('/').collect();
        let mut found = vec![OsString::new()];
        for (level, part) in parts.iter().enumerate() {
            let glob = Glob::new(part, false)?;
            let mut next = Vec::new();
            for parent in &found {
                let Ok(directory) = beneath::open(
                    &self.root,
                    parent,
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
                )?
                else {
                    ensure!(level > 0, "cannot read the source directory");
                    continue;
                };
                if !part.contains(['*', '?', '[', '\\']) {
                    let name = beneath::c_path(part)?;
                    if beneath::stat_at(directory.as_raw_fd(), &name).is_ok() {
                        next.push(join(parent, OsStr::new(part)));
                    }
                    continue;
                }
                for name in beneath::names(&directory)? {
                    let name = OsStr::from_bytes(name.to_bytes());
                    if glob.matches(&name.to_string_lossy()) {
                        next.push(join(parent, name));
                    }
                }
            }
            found = next;
        }
        Ok(found
            .into_iter()
            .filter(|path| self.visible(path))
            .collect())
    }

    fn visible(&self, path: &OsStr) -> bool {
        !self.ignore.check_all(&path.to_string_lossy()).0
            || self.ignore.may_include_below(&path.to_string_lossy())
    }

    fn item(&self, path: &OsStr, exclude: &Ignore) -> Result<Item> {
        let file = match beneath::open(&self.root, path, libc::O_PATH)? {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => bail!("not found"),
            Err(error) => return Err(error).context("cannot open the source"),
        };
        // Follow a symlink to its real place. The rules apply there too.
        let real = beneath::location(&self.root, &file)?
            .context("the source is outside the build context")?;
        let real = real.as_os_str();
        let (excluded, parent) = self.ignore.check_all(&real.to_string_lossy());
        let stat = beneath::stat_at(file.as_raw_fd(), c"")?;
        let name = Path::new(path).file_name().unwrap_or_default();
        if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
            ensure!(!excluded, "not found (excluded by .dockerignore)");
            let entry = self.entry(real, name, &stat, &file, c"")?;
            return Ok(Item {
                directory: false,
                entries: vec![entry.context("a socket cannot be copied")?],
                complete: true,
            });
        }
        let top = self
            .entry(real, OsStr::new(""), &stat, &file, c"")?
            .context("expected a directory")?;
        let mut item = Item {
            directory: true,
            entries: vec![top],
            complete: true,
        };
        let directory = beneath::open(&self.root, real, libc::O_RDONLY | libc::O_DIRECTORY)??;
        let rules = (parent, Parent::default());
        let names = (real, OsStr::new(""));
        self.walk(&directory, names, exclude, &rules, 0, &mut item)?;
        ensure!(
            !excluded || item.entries.len() > 1,
            "not found (excluded by .dockerignore)"
        );
        Ok(item)
    }

    fn walk(
        &self,
        directory: &File,
        (source, target): (&OsStr, &OsStr),
        exclude: &Ignore,
        parent: &Rules,
        depth: usize,
        item: &mut Item,
    ) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "directories are nested too deeply");
        for name in beneath::names(directory)? {
            let label = OsStr::from_bytes(name.to_bytes());
            let path = join(source, label);
            let target = join(target, label);
            let (ignored, ignore_rules) = self.ignore.check(&path, &parent.0);
            let (left_out, exclude_rules) = exclude.check(&target, &parent.1);
            let stat = beneath::stat_at(directory.as_raw_fd(), &name)
                .with_context(|| format!("reading {path:?}"))?;
            let is_directory = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
            // An excluded directory only exists for an included file.
            let excluded = ignored || left_out;
            let hopeless = (ignored && !self.ignore.may_include_below(&path.to_string_lossy()))
                || (left_out && !exclude.may_include_below(&target.to_string_lossy()));
            if excluded && (hopeless || !is_directory) {
                item.complete = false;
                continue;
            }
            // A mount of the parent does not include what is mounted below.
            item.complete &= stat.st_dev == item.entries[0].inode.0;
            let Some(entry) = self.entry(&path, &target, &stat, directory, &name)? else {
                item.complete = false;
                continue;
            };
            // A pipe would connect a step with a program of the host.
            item.complete &= entry.kind != Type::Special;
            item.entries.push(entry);
            if is_directory {
                let before = item.entries.len();
                let below =
                    beneath::open_at(directory, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)
                        .with_context(|| format!("reading {path:?}"))?;
                let rules = (ignore_rules, exclude_rules);
                self.walk(&below, (&path, &target), exclude, &rules, depth + 1, item)?;
                if excluded && item.entries.len() == before {
                    item.entries.pop();
                    item.complete = false;
                }
            }
        }
        Ok(())
    }

    // Sockets are never part of an image.
    fn entry(
        &self,
        source: &OsStr,
        name: &OsStr,
        stat: &libc::stat,
        parent: &File,
        link: &CStr,
    ) -> Result<Option<Entry>> {
        let (kind, content) = match stat.st_mode & libc::S_IFMT {
            libc::S_IFDIR => (Type::Directory, Vec::new()),
            libc::S_IFREG => (Type::File, Vec::new()),
            libc::S_IFLNK => (Type::Symlink, beneath::read_link(parent.as_raw_fd(), link)?),
            libc::S_IFSOCK => return Ok(None),
            _ => (Type::Special, Vec::new()),
        };
        let owned = !self.context;
        // The width of this field depends on the architecture.
        #[allow(clippy::unnecessary_cast)]
        let links = stat.st_nlink as u64;
        Ok(Some(Entry {
            source: source.to_owned(),
            name: name.to_owned(),
            kind,
            mode: stat.st_mode & 0o7777,
            uid: if owned { stat.st_uid } else { 0 },
            gid: if owned { stat.st_gid } else { 0 },
            size: stat.st_size as u64,
            mtime: (stat.st_mtime, stat.st_mtime_nsec),
            ctime: (stat.st_ctime, stat.st_ctime_nsec),
            inode: (stat.st_dev, stat.st_ino),
            links,
            device: if kind == Type::Special {
                u64::from(stat.st_mode & libc::S_IFMT) << 32 | stat.st_rdev
            } else {
                0
            },
            content,
        }))
    }
}

/// Identify what a COPY would write. Times are left out, as in Docker, so a
/// fresh checkout of the same files still finds the cache.
pub fn digest(items: &[Item]) -> [u8; 32] {
    let mut hash = Hasher::new();
    let mut field = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    for item in items {
        field(&[u8::from(item.directory)]);
        field(&(item.entries.len() as u64).to_le_bytes());
        for entry in &item.entries {
            field(entry.name.as_bytes());
            let shared = if entry.links > 1 && entry.kind == Type::File {
                position(item, entry)
            } else {
                0
            };
            let mut numbers = Vec::with_capacity(64);
            for number in [
                entry.kind as u64,
                u64::from(entry.mode),
                u64::from(entry.uid),
                u64::from(entry.gid),
                entry.device,
                shared,
            ] {
                numbers.extend_from_slice(&number.to_le_bytes());
            }
            field(&numbers);
            field(&entry.content);
        }
    }
    hash.bytes()
}

// Hard links between copied files are part of the result.
/// Where the group of an entry's hard links starts, or 0 if no other entry
/// shares its file. Links from outside the selection do not count: the store
/// links image files into flat trees at any time.
fn position(item: &Item, entry: &Entry) -> u64 {
    let mut same = item.entries.iter().enumerate();
    let first = same.find(|(_, e)| e.inode == entry.inode).map(|(at, _)| at);
    match first {
        Some(at) if same.any(|(_, e)| e.inode == entry.inode) => at as u64 + 1,
        _ => 0,
    }
}

pub fn c_name(name: &OsStr) -> Result<CString> {
    CString::new(name.to_owned().into_vec()).context("NUL in a file name")
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
