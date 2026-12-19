//! The ports that the user saved for the router.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) http: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) https: Option<u16>,
}

fn path(store: &Path) -> PathBuf {
    store.join("domains/ports.json")
}

impl Saved {
    pub(super) fn load(store: &Path) -> Result<Self> {
        let path = path(store);
        match fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text).with_context(|| {
                format!(
                    "reading {}. Use bolt domains reset to replace it",
                    path.display()
                )
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The other settings with these ports in place of the saved ones.
    pub(super) fn with(self, http: Option<u16>, https: Option<u16>) -> Result<Self> {
        let new = Self {
            http: http.or(self.http),
            https: https.or(self.https),
        };
        ensure!(
            new.http != Some(0) && new.https != Some(0),
            "a saved port must be between 1 and 65535"
        );
        ensure!(
            new.http.is_none() || new.http != new.https,
            "HTTP and HTTPS need different ports"
        );
        Ok(new)
    }

    pub(super) fn save(&self, store: &Path) -> Result<()> {
        let path = path(store);
        let directory = path.parent().context("no parent directory")?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        // Replace the file at once. A router can start at any moment.
        let stage = directory.join(format!("ports.json.{}", std::process::id()));
        let written = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&stage)
            .and_then(|mut file| file.write_all(serde_json::to_string(self)?.as_bytes()))
            .and_then(|()| fs::rename(&stage, &path));
        if written.is_err() {
            let _ = fs::remove_file(&stage);
        }
        written.with_context(|| format!("writing {}", path.display()))
    }

    pub(super) fn reset(store: &Path) -> Result<()> {
        match fs::remove_file(path(store)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).context("removing the ports"),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_ports_survive_and_can_be_reset() {
        let store = std::env::temp_dir().join(format!("bolt-domain-ports-{}", std::process::id()));
        fs::create_dir(&store).unwrap();
        assert_eq!(Saved::load(&store).unwrap(), Saved::default());

        let first = Saved::default().with(Some(28000), None).unwrap();
        first.save(&store).unwrap();
        let both = Saved::load(&store)
            .unwrap()
            .with(None, Some(28001))
            .unwrap();
        both.save(&store).unwrap();
        let loaded = Saved::load(&store).unwrap();
        assert_eq!((loaded.http, loaded.https), (Some(28000), Some(28001)));
        assert!(loaded.with(Some(28001), None).is_err());
        assert!(loaded.with(Some(0), None).is_err());

        fs::write(path(&store), "{\"http\": \"x\"}").unwrap();
        let error = format!("{:#}", Saved::load(&store).unwrap_err());
        assert!(error.contains("bolt domains reset"), "{error}");
        Saved::reset(&store).unwrap();
        Saved::reset(&store).unwrap();
        assert_eq!(Saved::load(&store).unwrap(), Saved::default());
        fs::remove_dir_all(&store).unwrap();
    }
}
