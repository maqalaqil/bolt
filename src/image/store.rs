//! Store complete images with their original configuration and manifest, as
//! pulled from a registry or loaded from an archive.
use super::{
    digest, name, owners, stream,
    unpack::{Tree, Umask},
    Reference, Stage,
};
use crate::config::Defaults;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
};

/// What an operation stored, for its caller to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Loaded {
    /// 64 digits: the digest of the image configuration.
    pub id: String,
    pub names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Platform {
    pub architecture: String,
    pub variant: Option<String>,
}

impl Platform {
    pub fn native() -> Self {
        Self {
            architecture: super::ARCH.into(),
            variant: None,
        }
    }

    /// Docker's os/architecture[/variant]. Containers run on Linux only.
    pub fn parse(text: &str) -> Result<Self> {
        let parts: Vec<_> = text.split('/').collect();
        let (architecture, variant) = match parts[..] {
            ["linux", architecture] => (architecture, None),
            ["linux", architecture, variant] => (architecture, Some(variant)),
            _ => bail!("unsupported platform {text:?}, expected linux/ARCH[/VARIANT]"),
        };
        ensure!(
            parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric())),
            "invalid platform {text:?}"
        );
        let (architecture, implied) = match architecture {
            "aarch64" => ("arm64", None),
            "x86_64" => ("amd64", None),
            "armhf" => ("arm", Some("v7")),
            other => (other, None),
        };
        Ok(Self {
            architecture: architecture.into(),
            variant: variant.or(implied).map(str::to_owned),
        })
    }

    pub fn matches(&self, entry: &Value) -> bool {
        let variant = entry["variant"].as_str().unwrap_or_default();
        entry["os"] == "linux"
            && entry["architecture"] == self.architecture.as_str()
            && self.variant.as_deref().is_none_or(|wanted| {
                // arm64 has a single variant that many images do not mention.
                wanted == variant || (wanted == "v8" && variant.is_empty())
            })
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "linux/{}", self.architecture)?;
        self.variant.iter().try_for_each(|v| write!(f, "/{v}"))
    }
}

pub(crate) fn prepare(base: &Path) -> Result<()> {
    for directory in [
        "images",
        "tags",
        "layers",
        "owners",
        "launch",
        "blobs/sha256",
        "blobs/partial",
    ] {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(base.join(directory))?;
    }
    Ok(())
}

pub(crate) fn blob(base: &Path, hex: &str) -> PathBuf {
    base.join("blobs/sha256").join(hex)
}

/// Keep a small document under its digest.
pub(crate) fn write_blob(base: &Path, stage: &Path, data: &[u8]) -> Result<String> {
    let hex = digest::of(data);
    let path = blob(base, &hex);
    if fs::read(&path).ok().as_deref() != Some(data) {
        let temporary = stage.join(&hex);
        fs::write(&temporary, data)?;
        fs::rename(temporary, path)?;
    }
    Ok(hex)
}

/// An image configuration, checked against the platform that was asked for.
pub(crate) struct Config {
    pub bytes: Vec<u8>,
    pub layers: Vec<String>,
    defaults: Defaults,
}

impl Config {
    pub fn parse(bytes: Vec<u8>, platform: &Platform) -> Result<Self> {
        let json: Value = serde_json::from_slice(&bytes).context("invalid image configuration")?;
        ensure!(
            platform.matches(&json),
            "expected {platform}, found {}/{}",
            json["os"].as_str().unwrap_or("unknown"),
            json["architecture"].as_str().unwrap_or("unknown")
        );
        let layers = json["rootfs"]["diff_ids"]
            .as_array()
            .context("image configuration has no layer list")?
            .iter()
            .map(|id| Ok(digest::parse(id.as_str().unwrap_or_default())?.to_owned()))
            .collect::<Result<_>>()?;
        let defaults = Defaults::from_oci(&json["config"])?;
        Ok(Self {
            bytes,
            layers,
            defaults,
        })
    }

    /// Names the tree made of all layers. The prefix keeps it apart from the
    /// archive digests that name imported trees.
    fn key(&self) -> String {
        digest::of(format!("bolt-tree-1\n{}", self.layers.join("\n")).as_bytes())
    }

    /// The tree is complete and needs no layer content.
    pub fn stored(&self, base: &Path) -> Result<bool> {
        let key = self.key();
        Ok(base.join("images").join(&key).try_exists()?
            && owners::current(&base.join("owners").join(key)))
    }
}

/// Where a pulled image came from.
#[derive(Default)]
pub(crate) struct Origin {
    /// The manifest of this platform.
    pub manifest: Option<String>,
    /// What the registry keeps under the pulled name.
    pub digest: Option<String>,
}

/// Build the tree unless the store has it. Layers are asked for in order,
/// lowest first, and only if needed.
pub(crate) fn add<R: Read + Send>(
    base: &Path,
    stage: &Path,
    config: &Config,
    origin: Origin,
    mut layer: impl FnMut(usize) -> Result<R>,
) -> Result<Reference> {
    let key = config.key();
    if !config.stored(base)? {
        let directory = stage.join("tree");
        DirBuilder::new().mode(0o755).create(&directory)?;
        let mut tree = Tree::new(&directory)?;
        let umask = Umask::clear();
        for (index, expected) in config.layers.iter().enumerate() {
            let number = index + 1;
            let (_, found) = stream::digested(layer(index)?, |reader| tree.apply(reader))
                .with_context(|| format!("extracting layer {number}"))?;
            ensure!(
                found == *expected,
                "layer {number} does not match the image configuration"
            );
        }
        tree.complete()?;
        let index = stage.join("index");
        tree.finish(&index)?;
        drop(umask);
        publish_tree(base, stage, &key, &directory, &index)?;
    }
    Ok(Reference {
        version: 2,
        id: Some(write_blob(base, stage, &config.bytes)?),
        manifest: origin.manifest,
        digest: origin.digest,
        rootfs: key,
        config: Some(config.defaults.clone()),
    })
}

fn publish_tree(base: &Path, stage: &Path, key: &str, tree: &Path, index: &Path) -> Result<()> {
    let images = File::open(base.join("images"))?;
    // SAFETY: the file owns the descriptor until this function returns.
    if unsafe { libc::flock(images.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let destination = base.join("images").join(key);
    let record = base.join("owners").join(key);
    let exists = destination.try_exists()?;
    if exists && owners::current(&record) {
        // Another process stored the same layers meanwhile.
        return Ok(());
    }
    let layer = stage.join("layer");
    fs::write(&layer, key)?;
    fs::rename(layer, base.join("layers").join(key))?;
    fs::rename(index, record)?;
    // Apply a rebuilt record on the next launch, even to an older tree.
    if let Err(e) = fs::remove_file(base.join("owners").join(format!("{key}.applied"))) {
        ensure!(e.kind() == io::ErrorKind::NotFound, e);
    }
    if !exists {
        fs::rename(tree, destination)?;
    }
    Ok(())
}

/// Point a name at an image. The caller holds the lock of that name.
pub(crate) fn assign(base: &Path, stage: &Path, reference: &Reference, tag: &str) -> Result<()> {
    let record = stage.join("record");
    fs::write(&record, reference.bytes())?;
    fs::rename(record, name::entry(base, "tags", tag)?)?;
    if let Err(e) = fs::remove_file(name::entry(base, "pending", tag)?) {
        ensure!(e.kind() == io::ErrorKind::NotFound, e);
    }
    Ok(())
}

pub(crate) fn stage(scratch: &Path) -> Result<Stage> {
    Ok(Stage::new(scratch)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn platforms_match_docker_spellings() -> Result<()> {
        let arm = json!({"os":"linux","architecture":"arm","variant":"v7"});
        let arm64 = json!({"os":"linux","architecture":"arm64","variant":"v8"});
        let plain = json!({"os":"linux","architecture":"arm64"});
        for (text, entry, matches) in [
            ("linux/arm/v7", &arm, true),
            ("linux/arm", &arm, true),
            ("linux/arm/v6", &arm, false),
            ("linux/armhf", &arm, true),
            ("linux/arm64", &arm64, true),
            ("linux/aarch64/v8", &plain, true),
            ("linux/amd64", &arm64, false),
        ] {
            assert_eq!(Platform::parse(text)?.matches(entry), matches, "{text}");
        }
        for bad in [
            "arm64",
            "windows/amd64",
            "linux/",
            "linux/a/b/c",
            "linux/a b",
        ] {
            assert!(Platform::parse(bad).is_err(), "{bad}");
        }
        Ok(())
    }
}
