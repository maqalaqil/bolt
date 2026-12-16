//! The other side of `bolt cp`: files of the user who runs the command.
use super::{pack::Packer, tree::Tree, unpack};
use anyhow::{Context, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Write},
    path::Path,
};

/// Archive one file or directory under another name. Without a name, archive
/// only the content of a directory.
pub(crate) fn pack_host(
    out: impl Write,
    source: &Path,
    name: Option<&OsStr>,
    owner: Option<(u32, u32)>,
) -> Result<()> {
    let mut packer = Packer::new(out).owned_by(owner);
    let Some(name) = name else {
        let root = File::open(source).with_context(|| format!("opening {source:?}"))?;
        let tree = Tree::host(root)?;
        packer.content(&tree, &tree.root(), source, Path::new(""))?;
        packer.finish()?;
        return Ok(());
    };
    // Open the directory around it, so that a link itself can be copied.
    let last = source.file_name().context("the source has no name")?;
    let parent = match source.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let root = File::open(parent).with_context(|| format!("opening {parent:?}"))?;
    let tree = Tree::host(root)?;
    let file = tree
        .child(&tree.root(), source, last)
        .with_context(|| format!("opening {source:?}"))?;
    packer.add(&tree, &file, source, Path::new(name))?;
    packer.finish()?;
    Ok(())
}

/// Unpack an archive from a container into a directory of this user. Nothing
/// in the archive can lead out of that directory.
pub(crate) fn unpack_host(
    input: impl Read,
    directory: &Path,
    rename: Option<OsString>,
) -> Result<()> {
    let root = File::open(directory).with_context(|| format!("opening {directory:?}"))?;
    // SAFETY: these calls only read the IDs of this process.
    let owner = unsafe { (libc::geteuid(), libc::getegid()) };
    let options = unpack::Options {
        keep_kinds: true,
        owner: Some(owner),
        host: true,
        rename,
    };
    unpack::unpack(input, &Tree::host(root)?, Path::new("/"), &options)
}
