//! Look up local images the way Docker does: by name, or by ID.
use super::{name, Reference};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::Path,
};

pub(super) type Names = BTreeMap<String, Reference>;

/// The request is fine, but the state of the store does not allow it.
#[derive(Debug)]
pub(crate) struct Conflict(pub String);

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

fn missing(image: &str) -> anyhow::Error {
    crate::registry::client::NotFound(format!("No such image: {image}")).into()
}

/// Every local name. One damaged record is an error, because nobody knows
/// what it needs.
pub(super) fn names(base: &Path) -> Result<Names> {
    let mut names = BTreeMap::new();
    for file in entries(&base.join("tags"))? {
        let name = name::from_entry(file)?;
        match Reference::read(base, &name) {
            Ok(reference) => {
                names.insert(name, reference);
            }
            // Somebody removed this name meanwhile.
            Err(e) if super::missing(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(names)
}

pub(super) fn entries(directory: &Path) -> Result<Vec<std::ffi::OsString>> {
    match fs::read_dir(directory) {
        Ok(entries) => entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<_>>(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {directory:?}")),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Match {
    Name(String),
    /// All names of the image with this ID.
    Id(Vec<String>),
}

pub(super) fn find(base: &Path, names: &Names, image: &str) -> Result<Match> {
    name::validate(image)?;
    let stored = super::stored_name(base, image)?;
    if names.contains_key(&stored) {
        return Ok(Match::Name(stored));
    }
    let prefix = image.strip_prefix("sha256:").unwrap_or(image);
    ensure!(
        (4..=64).contains(&prefix.len()) && prefix.bytes().all(|c| c.is_ascii_hexdigit()),
        missing(image)
    );
    let prefix = prefix.to_ascii_lowercase();
    let mut ids = HashSet::new();
    let found: Vec<_> = names
        .iter()
        .filter(|(_, reference)| reference.id().starts_with(&prefix))
        .map(|(name, reference)| {
            ids.insert(reference.id());
            name.clone()
        })
        .collect();
    match ids.len() {
        0 => Err(missing(image)),
        1 => Ok(Match::Id(found)),
        _ => bail!(Conflict(format!("image ID {image} is ambiguous"))),
    }
}
