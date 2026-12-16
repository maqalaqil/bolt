//! Store complete images with their original configuration and manifest, as
//! pulled from a registry or loaded from an archive.
use super::{
    digest,
    layers::{self, Layer},
    name, owners, stacked, stream,
    unpack::{Tree, Umask},
    usage, Reference, Stage,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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
        tree_key(&self.layers)
    }

    /// The root of this image, if it is complete and needs no layer content.
    fn root(&self, base: &Path) -> Result<Option<String>> {
        // Earlier versions stored every image as one tree. It starts faster
        // than layers, so keep using it.
        let key = self.key();
        if base.join("images").join(&key).try_exists()?
            && owners::current(&base.join("owners").join(&key))
        {
            return Ok(Some(key));
        }
        stacked::find(base, &self.layers)?
            .map(|keys| stack(base, &keys))
            .transpose()
    }

    pub fn stored(&self, base: &Path) -> Result<bool> {
        Ok(self.root(base)?.is_some())
    }
}

pub(super) fn tree_key(layers: &[String]) -> String {
    digest::of(format!("bolt-tree-1\n{}", layers.join("\n")).as_bytes())
}

/// Where a pulled image came from.
#[derive(Default)]
pub(crate) struct Origin {
    /// The manifest of this platform.
    pub manifest: Option<String>,
    /// What the registry keeps under the pulled name.
    pub digest: Option<String>,
}

fn stack(base: &Path, keys: &[String]) -> Result<String> {
    let layers = keys
        .iter()
        .map(|key| Layer::from_key(base, key)?.context("an image layer disappeared"))
        .collect::<Result<Vec<_>>>()?;
    let root = layers::stack(base, &layers)?;
    let name = root.file_name().and_then(|name| name.to_str());
    Ok(name.context("invalid image root")?.to_owned())
}

/// Store the content of an image unless it is there. Only missing layers are
/// asked for, possibly several at once and more than one time.
pub(crate) fn add<R: Read + Send>(
    base: &Path,
    stage: &Path,
    config: &Config,
    origin: Origin,
    layer: impl Fn(usize) -> Result<R> + Sync,
) -> Result<Reference> {
    let root = match config.root(base)? {
        Some(root) => root,
        None => match stacked::add(base, stage, &config.layers, &layer)? {
            Some(keys) => stack(base, &keys)?,
            None => flatten(base, stage, config, layer)?,
        },
    };
    Ok(Reference {
        version: 2,
        id: Some(write_blob(base, stage, &config.bytes)?),
        manifest: origin.manifest,
        digest: origin.digest,
        rootfs: root,
        config: Some(config.defaults.clone()),
    })
}

/// Extract all layers into one tree.
fn flatten<R: Read + Send>(
    base: &Path,
    stage: &Path,
    config: &Config,
    layer: impl Fn(usize) -> Result<R>,
) -> Result<String> {
    let key = config.key();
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
    let size = tree.size();
    let index = stage.join("index");
    let _ = tree.finish(&index)?;
    drop(umask);
    let content = match &config.layers[..] {
        [only] => only,
        _ => &key,
    };
    usage::record(base, stage, &key, size)?;
    publish_tree(base, stage, &key, content, &directory, &index)?;
    Ok(key)
}

/// `content` is the digest of the tar stream that the tree stands for, or the
/// key itself if there is no single one.
pub(super) fn publish_tree(
    base: &Path,
    stage: &Path,
    key: &str,
    content: &str,
    tree: &Path,
    index: &Path,
) -> Result<()> {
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
    fs::write(&layer, content)?;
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

/// A place for files that never enter the store.
pub(crate) fn stage(base: &Path) -> Result<Stage> {
    Ok(Stage::new(base)?)
}

/// A place for unpublished files. Nothing in the store is removed while it
/// exists, so it has to last until a name protects the new image.
pub(crate) struct Work {
    pub stage: Stage,
    _lease: layers::Lease,
}

pub(crate) fn work(base: &Path, scratch: &Path) -> Result<Work> {
    Ok(Work {
        _lease: layers::lease(base)?,
        stage: Stage::new(scratch)?,
    })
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
