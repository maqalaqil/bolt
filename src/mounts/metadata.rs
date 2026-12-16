//! Small maps kept beside the volumes, such as their labels. They are never
//! inside a mounted directory, where a container could change them.
use super::{private_dir, VolumeLabels};
use crate::api::labels;
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LIMIT: usize = 8192;

/// What a map describes. Each kind has its own directory in the store.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Labels,
    /// Options of the local volume driver.
    Options,
}

const KINDS: [Kind; 2] = [Kind::Labels, Kind::Options];

impl Kind {
    fn directory(self) -> &'static str {
        match self {
            Self::Labels => "volume-labels",
            Self::Options => "volume-options",
        }
    }

    fn path(self, store: &Path, name: &str, create: bool) -> Result<Option<PathBuf>> {
        let dir = store.join(self.directory());
        match private_dir(&dir, create) {
            Ok(_) => Ok(Some(dir.join(name))),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !create => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn read(self, store: &Path, name: &str) -> Result<VolumeLabels> {
        let Some(path) = self.path(store, name, false)? else {
            return Ok(VolumeLabels::new());
        };
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VolumeLabels::new()),
            Err(e) => return Err(e.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "invalid {} file",
            self.directory()
        );
        let mut bytes = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= LIMIT, "oversized {} file", self.directory());
        labels::from_stored(&bytes)
    }

    pub(super) fn write(self, store: &Path, name: &str, map: &VolumeLabels) -> Result<()> {
        if map.is_empty() {
            return Ok(());
        }
        let path = self
            .path(store, name, true)?
            .context("missing volume metadata directory")?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        output.write_all(&serde_json::to_vec(map)?)?;
        output.sync_all()?;
        Ok(())
    }
}

/// Remove everything stored about a volume.
pub(super) fn forget(store: &Path, name: &str) -> Result<()> {
    for kind in KINDS {
        if let Some(path) = kind.path(store, name, false)? {
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
    }
    Ok(())
}
