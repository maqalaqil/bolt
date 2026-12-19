//! `COPY --parents`: the sources keep the directories that lead to them. Links
//! on the way are not followed, and `**` reaches any depth.
use super::{join, Entry, Item, Tree, Type, MAX_DEPTH};
use crate::build::{
    beneath,
    ignore::{clean, Glob, Ignore, Parent},
};
use anyhow::{bail, ensure, Result};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::File,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::Path,
};

/// New directories on the way get the time of the build, as in Docker.
const NOW: (i64, i64) = (0, libc::UTIME_NOW);

struct Search<'a> {
    tree: &'a Tree,
    /// Everything before `/./`, which the destination does not repeat.
    base: &'a str,
    glob: Glob,
    /// How deep a match can be, unless the pattern has a `**`.
    levels: usize,
    found: Vec<String>,
}

/// `known` has the leading directories that an earlier source created.
pub fn select(
    tree: &Tree,
    source: &str,
    exclude: &Ignore,
    known: &mut HashSet<OsString>,
) -> Result<Item> {
    let (base, rest) = match source.split_once("/./") {
        Some((base, rest)) => (clean(base), clean(rest)),
        None => (String::new(), clean(source)),
    };
    ensure!(!rest.is_empty(), "--parents needs the name of a source");
    let special = |part: &str| part.contains(['*', '?', '[', '\\']);
    ensure!(!special(&base), "a pattern before /./ is unsupported");
    let mut item = Item {
        directory: true,
        entries: Vec::new(),
        complete: false,
    };
    if !special(&rest) {
        ensure!(
            add(tree, &base, &rest, exclude, known, &mut item)?,
            "not found"
        );
        return Ok(item);
    }
    let parts: Vec<&str> = rest.split('/').collect();
    let plain = parts.iter().take_while(|part| !special(part)).count();
    let start = parts[..plain].join("/");
    let mut search = Search {
        tree,
        base: &base,
        glob: Glob::new(&rest, true)?,
        levels: if rest.contains("**") {
            MAX_DEPTH
        } else {
            parts.len()
        },
        found: Vec::new(),
    };
    // No match is not an error here.
    if let Some(directory) = open(
        tree,
        &below(&base, &start),
        libc::O_RDONLY | libc::O_DIRECTORY,
    )? {
        search.walk(&directory, &start, plain)?;
    }
    for path in search.found {
        add(tree, &base, &path, exclude, known, &mut item)?;
    }
    Ok(item)
}

fn below(base: &str, path: &str) -> String {
    match (base, path) {
        ("", path) => path.to_owned(),
        (base, "") => base.to_owned(),
        (base, path) => format!("{base}/{path}"),
    }
}

// Nothing if the path is missing or leads through a symlink.
fn open(tree: &Tree, path: &str, flags: i32) -> Result<Option<File>> {
    match beneath::open(&tree.root, path, flags | libc::O_NOFOLLOW)? {
        Ok(file) => {
            let place = beneath::location(&tree.root, &file)?;
            Ok((place.as_deref() == Some(Path::new(path))).then_some(file))
        }
        Err(error) => match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => Ok(None),
            _ => bail!("cannot open {path:?}: {error}"),
        },
    }
}

impl Search<'_> {
    // The entries below a match belong to it already.
    fn walk(&mut self, directory: &File, path: &str, level: usize) -> Result<()> {
        ensure!(level < MAX_DEPTH, "directories are nested too deeply");
        for name in beneath::names(directory)? {
            // A pattern is text, so it cannot name anything else.
            let Ok(label) = name.to_str() else {
                continue;
            };
            let path = below(path, label);
            let place = below(self.base, &path);
            if !self.tree.visible(OsStr::new(&place)) {
                continue;
            }
            if self.glob.matches(&path) {
                self.found.push(path);
                continue;
            }
            if level + 1 >= self.levels {
                continue;
            }
            let stat = beneath::stat_at(directory.as_raw_fd(), &name)?;
            if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                let flags = libc::O_RDONLY | libc::O_DIRECTORY;
                let next = beneath::open_at(directory, &name, flags, 0)?;
                self.walk(&next, &path, level + 1)?;
            }
        }
        Ok(())
    }
}

/// Add one path and its leading directories. False if there is nothing.
fn add(
    tree: &Tree,
    base: &str,
    path: &str,
    exclude: &Ignore,
    known: &mut HashSet<OsString>,
    item: &mut Item,
) -> Result<bool> {
    let place = below(base, path);
    let Some(file) = open(tree, &place, libc::O_PATH)? else {
        return Ok(false);
    };
    let (ignored, ignore_rules) = tree.ignore.check_all(&place);
    let (left_out, exclude_rules) = exclude.check_all(path);
    let excluded = ignored || left_out;
    let stat = beneath::stat_at(file.as_raw_fd(), c"")?;
    let names = (OsStr::new(&place), OsStr::new(path));
    let Some(entry) = tree.entry(names.0, names.1, &stat, &file, c"")? else {
        bail!("a socket cannot be copied");
    };
    let mut part = Item {
        directory: true,
        entries: vec![entry],
        complete: false,
    };
    if part.entries[0].kind == Type::Directory {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        let directory = beneath::open(&tree.root, &place, flags)??;
        let rules: (Parent, Parent) = (ignore_rules, exclude_rules);
        tree.walk(&directory, names, exclude, &rules, 0, &mut part)?;
        if excluded && part.entries.len() == 1 {
            return Ok(false);
        }
    } else if excluded {
        // Docker treats a file that only --exclude leaves out as found.
        return Ok(!ignored);
    }
    for (end, _) in path.match_indices('/') {
        let name = OsString::from(&path[..end]);
        if known.insert(name.clone()) {
            item.entries.push(leading(tree, base, name)?);
        }
    }
    known.extend(
        part.entries
            .iter()
            .filter(|entry| entry.kind == Type::Directory)
            .map(|entry| entry.name.clone()),
    );
    item.entries.append(&mut part.entries);
    Ok(true)
}

fn leading(tree: &Tree, base: &str, name: OsString) -> Result<Entry> {
    let place = join(OsStr::new(base), &name);
    let file = beneath::open(&tree.root, &place, libc::O_PATH | libc::O_DIRECTORY)??;
    let stat = beneath::stat_at(file.as_raw_fd(), c"")?;
    match tree.entry(&place, &name, &stat, &file, c"")? {
        Some(entry) => Ok(Entry {
            mtime: NOW,
            ..entry
        }),
        None => bail!("expected the directory {:?}", place.as_bytes()),
    }
}
