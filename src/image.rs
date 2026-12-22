//! Per-user store for trusted, flattened root filesystems. Imports publish a
//! complete tree first and atomically change the tag last. Readers never lock.
pub(crate) mod diff;
pub(crate) mod digest;
pub(crate) mod export;
pub(crate) mod find;
mod hold;
#[allow(dead_code)] // For the build engine.
pub(crate) mod layers;
pub(crate) mod load;
mod lookup;
pub(crate) mod name;
mod owners;
pub(crate) mod remove;
pub(crate) mod save;
pub(crate) mod stacked;
pub(crate) mod store;
pub(crate) mod stream;
mod unpack;
pub(crate) mod usage;
pub(crate) mod view;
use crate::config::Defaults;
use anyhow::{ensure, Context, Result};
use flate2::read::MultiGzDecoder;
pub use hold::Root;
pub(crate) use owners::{archived_capability, claim as claim_owners, MissingOwnership};
use sha2::{Digest, Sha256};
use std::ffi::CStr;
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{absolute, Path, PathBuf};

const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

pub(crate) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

// A tag is either a legacy archive digest or one versioned record. The
// filesystem and its execution settings must change in a single rename.
//
// Version 1 identifies an image by its own bytes. Version 2 also has the
// digests of the original configuration and manifest, kept under blobs/.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    rootfs: String,
    config: Option<Defaults>,
}

impl Reference {
    fn read(base: &Path, tag: &str) -> Result<Self> {
        const LIMIT: usize = crate::config::MAX_CONFIG + crate::config::MAX_METADATA + 512;
        // The API event loop also reads these records. A malformed FIFO
        // or symlink in the store must not block it or redirect a lookup.
        let mut file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(name::entry(base, "tags", tag)?)
            .with_context(|| format!("cannot read local image {tag:?}, import it first"))?;
        // Most records fit in one short read. Only the rest grow a buffer.
        let mut first = [0; 4096];
        let count = file.read(&mut first)?;
        let mut bytes = first[..count].to_vec();
        if count == first.len() {
            file.take((LIMIT + 1 - count) as u64)
                .read_to_end(&mut bytes)?;
        }
        ensure!(
            bytes.len() <= LIMIT,
            "oversized image reference for {tag:?}"
        );
        Self::parse(&bytes).with_context(|| format!("invalid image reference for {tag:?}"))
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit) {
            return Ok(Self {
                version: 1,
                id: None,
                manifest: None,
                digest: None,
                rootfs: std::str::from_utf8(bytes)?.to_owned(),
                config: None,
            });
        }
        let record: Self = serde_json::from_slice(bytes)?;
        ensure!(
            matches!((record.version, &record.id), (1, None) | (2, Some(_))),
            "unsupported image reference version"
        );
        for digest in [&record.id, &record.manifest, &record.digest] {
            ensure!(digest.as_deref().is_none_or(valid_digest), "invalid digest");
        }
        let stacked = record.id.is_some() && layers::valid_root(&record.rootfs);
        ensure!(
            stacked || valid_digest(&record.rootfs),
            "invalid image digest"
        );
        record
            .config
            .as_ref()
            .context("missing image settings")?
            .validate()?;
        Ok(record)
    }

    fn bytes(&self) -> Vec<u8> {
        if self.config.is_none() {
            return self.rootfs.as_bytes().to_vec();
        }
        // Only strings, arrays and an integer are serialized, in struct order.
        serde_json::to_vec(self).expect("serializing image settings")
    }

    /// The configuration that the image came with. Null if it had none.
    pub(crate) fn document(&self, base: &Path) -> Result<serde_json::Value> {
        let Some(id) = &self.id else {
            return Ok(serde_json::Value::Null);
        };
        let bytes = fs::read(store::blob(base, id)).context("reading image configuration")?;
        serde_json::from_slice(&bytes).context("invalid image configuration")
    }

    pub(crate) fn id(&self) -> String {
        if let Some(id) = &self.id {
            return id.clone();
        }
        if self.config.is_none() {
            return self.rootfs.clone();
        }
        format!("{:x}", Sha256::digest(self.bytes()))
    }
}

/// What a list of images shows.
pub(crate) struct Facts {
    /// Seconds since 1970.
    pub created: Option<i64>,
    pub size: Option<u64>,
    pub labels: serde_json::Value,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    /// What a container mounts: one tree, or a list of layers.
    pub root: Root,
    reference: Reference,
}

impl Resolved {
    /// All layers of the image, bottom layer first.
    pub fn layers(&self) -> Result<Vec<layers::Layer>> {
        layers::of_root(self.layer_list())
    }

    /// The list of layers, or the one tree of an image with one layer. Unlike
    /// `root`, never the flat tree that a detached process makes for starts.
    pub fn layer_list(&self) -> &Path {
        self.root.layers_path()
    }

    pub fn id(&self) -> String {
        self.reference.id()
    }

    /// The stored manifest of a pulled image.
    pub(crate) fn manifest(&self) -> Option<&str> {
        self.reference.manifest.as_deref()
    }

    pub fn defaults(&self) -> Option<&Defaults> {
        self.reference.config.as_ref()
    }

    pub fn apply(&self, job: &mut crate::runtime::Job, allow_shell: bool) -> Result<()> {
        crate::config::apply(self.defaults(), job, allow_shell)
    }

    pub(crate) fn metadata(&self) -> Option<&crate::config::Metadata> {
        self.defaults()?.metadata()
    }

    /// Give the job a volume for every `VOLUME` of the image at which the
    /// user has not mounted anything.
    pub(crate) fn declare_volumes(&self, job: &mut crate::runtime::Job) -> Result<()> {
        match self.metadata() {
            Some(metadata) if metadata.volumes().next().is_some() => {
                crate::mounts::declare(&mut job.mounts, metadata.volumes())
                    .context("creating the volumes that the image declares")
            }
            _ => Ok(()),
        }
    }

    /// Look the configured user up in the image's own account files. This is
    /// an offline estimate. A container resolves it again inside its root.
    pub(crate) fn check_user(&self) -> Result<()> {
        let Some(config) = self.defaults() else {
            return Ok(());
        };
        // The topmost layer that has the file provides it.
        let lowers = layers::lowers(&self.root)?
            .iter()
            .map(File::open)
            .collect::<io::Result<Vec<_>>>()?;
        let read = |path: &CStr| {
            for root in &lowers {
                if let Some(content) = owners::account_file_in_layer(root, path)? {
                    return Ok(content);
                }
            }
            anyhow::Ok(Vec::new())
        };
        crate::runtime::accounts::resolve(
            &config.check_user()?,
            &[],
            &read(c"etc/passwd")?,
            &read(c"etc/group")?,
        )
        .map(drop)
    }

    /// Every name with the digest that its registry has for it.
    pub(crate) fn digests(&self, names: &[String]) -> Vec<String> {
        let digest = self.reference.digest.iter();
        let one = |digest: &String| {
            let repositories: std::collections::BTreeSet<_> =
                names.iter().map(|name| name::repository(name)).collect();
            let full = |name: &str| format!("{name}@sha256:{digest}");
            repositories.into_iter().map(full).collect::<Vec<_>>()
        };
        digest.flat_map(one).collect()
    }

    pub(crate) fn known_size(&self, base: &Path) -> Result<Option<u64>> {
        usage::known(base, &self.reference)
    }

    pub(crate) fn measure_size(&self, base: &Path) -> Result<u64> {
        usage::measure(base, &self.reference)
    }

    pub(crate) fn facts(&self, base: &Path) -> Result<Facts> {
        let document = self.reference.document(base)?;
        let labels = &document["config"]["Labels"];
        Ok(Facts {
            created: usage::created(&document),
            size: self.known_size(base)?,
            labels: match (labels.is_object(), self.metadata()) {
                (true, _) => labels.clone(),
                // Local references may carry defaults without an OCI config blob.
                (false, Some(metadata)) => serde_json::json!(metadata.labels()),
                (false, None) => serde_json::json!({}),
            },
        })
    }

    /// The exact image config, if this image was published with one.
    pub fn config_bytes(&self) -> Result<Option<Vec<u8>>> {
        const LIMIT: u64 = 4 << 20;
        let (Some(id), Some(images)) = (&self.reference.id, self.root.parent()) else {
            return Ok(None);
        };
        let path = store::blob(images.parent().context("invalid image path")?, id);
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT).read_to_end(&mut bytes)?;
        ensure!(digest::of(&bytes) == *id, "damaged image config");
        Ok(Some(bytes))
    }

    pub fn write_reference(&self, path: &Path) -> Result<()> {
        Ok(fs::write(path, self.reference.bytes())?)
    }

    /// What a container needs to keep its image after the tag has moved.
    pub(crate) fn reference(&self) -> String {
        String::from_utf8(self.reference.bytes()).expect("image references are UTF-8")
    }

    pub fn inspect(&self, tag: &str) -> Result<serde_json::Value> {
        let base = self
            .root
            .parent()
            .and_then(Path::parent)
            .context("invalid image path")?;
        if let Some(id) = &self.reference.id {
            return self.inspect_original(base, id, tag);
        }
        let digest = &self.reference.rootfs;
        let diffs = self
            .layers()?
            .iter()
            .map(|layer| Ok(format!("sha256:{}", layer.diff_id(base)?)))
            .collect::<Result<Vec<_>>>()
            .context("invalid rootfs digest, reimport this image")?;
        Ok(serde_json::json!({
            "Id":format!("sha256:{}", self.id()),
            "RepoTags":[tag],
            "Config":self.defaults().unwrap_or(&Defaults::default()).describe()?,
            "RootFS":{"Type":"layers","Layers":diffs},
            "BoltRootFSDigest":format!("sha256:{}", layers::root_digest(digest))
        }))
    }

    fn inspect_original(&self, base: &Path, id: &str, tag: &str) -> Result<serde_json::Value> {
        let bytes = fs::read(store::blob(base, id)).context("reading image configuration")?;
        let original: serde_json::Value = serde_json::from_slice(&bytes)?;
        let repository = name::repository(tag);
        let digests: Vec<_> = self
            .reference
            .digest
            .iter()
            .map(|digest| format!("{repository}@sha256:{digest}"))
            .collect();
        let mut details = serde_json::json!({
            "Id": format!("sha256:{id}"),
            "RepoTags": [tag],
            "RepoDigests": digests,
            "Config": self.defaults().unwrap_or(&Defaults::default()).describe()?,
            "RootFS": {"Type": "layers", "Layers": original["rootfs"]["diff_ids"]},
            "Architecture": original["architecture"],
            "Os": original["os"],
            "BoltRootFSDigest": format!("sha256:{}", layers::root_digest(&self.reference.rootfs)),
        });
        // Settings that Bolt keeps for others but does not apply itself.
        for key in [
            "ExposedPorts",
            "Healthcheck",
            "Labels",
            "OnBuild",
            "Shell",
            "StopSignal",
            "Volumes",
        ] {
            let value = &original["config"][key];
            if !value.is_null() {
                details["Config"][key] = value.clone();
            }
        }
        for (key, value) in [("Created", "created"), ("Variant", "variant")] {
            if original[value].is_string() {
                details[key] = original[value].clone();
            }
        }
        Ok(details)
    }
}

/// Local images only. `demo` also finds `demo:latest` and the reverse, but
/// never past an entry with the exact name, even a broken or pending one.
pub fn resolve(base: &Path, tag: &str) -> Result<Resolved> {
    let reference = match Reference::read(base, tag) {
        Err(e) if missing(&e) && !present(base, "pending", tag)? => {
            match name::alternate(tag).map(|other| Reference::read(base, &other)) {
                Some(Err(other)) if missing(&other) => return Err(e),
                Some(other) => other?,
                None => return Err(e),
            }
        }
        exact => exact?,
    };
    open(base, reference)
}

pub(crate) fn from_reference(base: &Path, reference: &str) -> Result<Resolved> {
    open(base, Reference::parse(reference.as_bytes())?)
}

fn open(base: &Path, reference: Reference) -> Result<Resolved> {
    Ok(Resolved {
        root: Root::open(&absolute(base)?, &reference.rootfs)?,
        reference,
    })
}

fn missing(e: &anyhow::Error) -> bool {
    e.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Even a dangling symlink counts as an existing entry.
pub(crate) fn present(base: &Path, directory: &str, tag: &str) -> Result<bool> {
    match fs::symlink_metadata(name::entry(base, directory, tag)?) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Whether a complete record has this name.
pub(crate) fn entry_is_file(base: &Path, tag: &str) -> Result<bool> {
    match name::entry(base, "tags", tag)?.symlink_metadata() {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The spelling under which a resolvable name is stored.
pub(crate) fn stored_name(base: &Path, tag: &str) -> Result<String> {
    if !present(base, "tags", tag)? {
        if let Some(other) = name::alternate(tag) {
            return Ok(name::canonical(&other)?.into_owned());
        }
    }
    Ok(name::canonical(tag)?.into_owned())
}

/// The image ID, if a name already refers to this registry digest and the
/// store has all of the image.
pub(crate) fn current(
    base: &Path,
    tag: &str,
    digest: &str,
    platform: &store::Platform,
) -> Result<Option<String>> {
    let Ok(reference) = Reference::read(base, tag) else {
        return Ok(None);
    };
    if reference.digest.as_deref() != Some(digest::parse(digest)?) {
        return Ok(None);
    }
    let id = reference.id();
    let Ok(bytes) = fs::read(store::blob(base, &id)) else {
        return Ok(None);
    };
    Ok(match store::Config::parse(bytes, platform) {
        Ok(config) if config.stored(base)? => Some(id),
        _ => None,
    })
}

pub fn list(base: &Path) -> Result<Vec<(String, String)>> {
    let tags = base.join("tags");
    if !tags.try_exists()? {
        return Ok(vec![]);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(tags)? {
        let name = name::from_entry(entry?.file_name())?;
        let digest = Reference::read(base, &name)?.id();
        result.push((name, digest));
    }
    result.sort_unstable();
    Ok(result)
}

// Allocate the private scratch directory on the same filesystem as the store.
// A killed importer can leave a directory behind, so tolerate PID reuse.
pub(crate) struct Stage(pub(crate) PathBuf);

impl Stage {
    fn new(base: &Path) -> io::Result<Self> {
        for n in 0u64.. {
            let path = base.join(format!(".import-{}-{n}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Hash decompressed bytes as tar consumes them, including any trailing
// padding. This avoids a second full gzip decode for a new compressed image.
struct HashReader<R> {
    inner: R,
    hash: Sha256,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

pub(crate) fn unpack(mut reader: impl Read, root: Option<&Path>, index: &Path) -> Result<()> {
    owners::extract(&mut reader, root, index)?;
    // tar may finish before the gzip checksum and length have been validated.
    io::copy(&mut reader, &mut io::sink())?;
    let Some(root) = root else {
        return Ok(());
    };
    ensure!(
        !root.join("manifest.json").is_file() || root.join("etc").exists(),
        "expected a root filesystem. Use bolt pull docker-archive:FILE for an archive from docker save"
    );
    // Images built from scratch have no mount points for the runtime.
    for name in ["proc", "dev", "sys"] {
        let path = root.join(name);
        match path.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_dir(), "invalid /{name} in rootfs"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&path)?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Import a local tar or tar.gz. The returned SHA-256 identifies the exact
/// archive bytes. The caller must keep the source unchanged during import.
#[cfg(test)]
pub fn import(base: &Path, tag: &str, archive: &Path) -> Result<String> {
    import_in(base, tag, archive, base, None)
}

// Pull helpers stage all unpublished content under a private directory
// owned by the daemon, so even an interrupted extraction can be cleaned up.
pub(crate) fn import_in(
    base: &Path,
    tag: &str,
    archive: &Path,
    scratch: &Path,
    config: Option<&Defaults>,
) -> Result<String> {
    import_archive(base, tag, archive, scratch, Import::Publish(config))
}

enum Import<'a> {
    Publish(Option<&'a Defaults>),
    Repair(&'a str),
}

/// Called before the Mac guest starts serving requests. Never retag a user's
/// image or take over a deferred pull. Old imports can lack the ownership
/// index required by mapped users even though the root filesystem is intact.
pub(crate) fn seed(base: &Path, tag: &str, archive: &Path) -> Result<()> {
    let _lock = crate::registry::lock(base, tag)?;
    if present(base, "pending", tag)? {
        return Ok(());
    }
    if !present(base, "tags", tag)? {
        return import_in(base, tag, archive, base, None).map(drop);
    }
    let Ok(reference) = Reference::read(base, tag) else {
        return Ok(());
    };
    if reference.config.is_some() {
        return Ok(());
    }
    let key = &reference.rootfs;
    let index = base.join("owners").join(key);
    match index.symlink_metadata() {
        Ok(meta) if !meta.is_file() || owners::current(&index) => return Ok(()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    import_archive(base, tag, archive, base, Import::Repair(key)).map(drop)
}

fn import_archive(
    base: &Path,
    tag: &str,
    archive: &Path,
    scratch: &Path,
    mode: Import<'_>,
) -> Result<String> {
    name::validate_new(tag)?;
    let mut input = BufReader::new(
        File::open(archive).with_context(|| format!("opening {}", archive.display()))?,
    );
    ensure!(
        input.get_ref().metadata()?.is_file(),
        "expected a regular archive file"
    );
    let mut hash = Sha256::new();
    io::copy(&mut input, &mut hash)?;
    let digest = format!("{:x}", hash.finalize());
    // Verify the exact archive before staging anything. A different version
    // of Alpine, even under the same tag, has its own ownership information.
    if let Import::Repair(expected) = &mode {
        if *expected != digest {
            return Ok(expected.to_string());
        }
    }

    let images = base.join("images");
    let tags = base.join("tags");
    let layers = base.join("layers");
    let owners = base.join("owners");
    for dir in [&images, &tags, &layers, &owners, &base.join("launch")] {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // Serialize writers so concurrent imports of one archive unpack it once.
    // SAFETY: lock owns the file descriptor until this function returns.
    let lock = File::open(&images)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let _lease = layers::lease(base)?;
    let stage = Stage::new(scratch)?;
    let destination = images.join(&digest);
    let layer_ref = layers.join(&digest);
    let new_tree = !destination.try_exists()?;
    let owner_ref = owners.join(&digest);
    if new_tree || !layer_ref.try_exists()? || !owners::current(&owner_ref) {
        let index = stage.0.join("owners");
        let dir = stage.0.join("rootfs");
        let root = new_tree.then_some(dir.as_path());
        input.rewind()?;
        let diff = if input.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
            let mut decoded = HashReader {
                inner: MultiGzDecoder::new(input),
                hash: Sha256::new(),
            };
            unpack(&mut decoded, root, &index).context("importing rootfs tar")?;
            format!("{:x}", decoded.hash.finalize())
        } else {
            unpack(input, root, &index).context("importing rootfs tar")?;
            digest.clone()
        };
        fs::write(stage.0.join("diff"), diff)?;
        fs::rename(stage.0.join("diff"), layer_ref)?;
        fs::rename(index, owner_ref)?;
        // Apply a rebuilt record on the next launch, even to an older tree.
        if let Err(e) = fs::remove_file(owners.join(format!("{digest}.applied"))) {
            ensure!(e.kind() == io::ErrorKind::NotFound, e);
        }
        if new_tree {
            usage::record(base, &stage.0, &digest, usage::space(&dir)?)?;
            fs::rename(dir, &destination)?;
        }
    }
    ensure!(
        destination.symlink_metadata()?.is_dir(),
        "invalid image directory"
    );
    let Import::Publish(config) = mode else {
        return Ok(digest);
    };
    let reference = Reference {
        version: 1,
        id: None,
        manifest: None,
        digest: None,
        rootfs: digest,
        config: config.cloned(),
    };
    let path = stage.0.join("tag");
    fs::write(&path, reference.bytes())?;
    fs::rename(path, name::entry(base, "tags", tag)?)?;
    Ok(reference.id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    use std::os::unix::fs::{symlink, MetadataExt};

    fn sample(dir: &Path) -> PathBuf {
        let root = dir.join("input");
        for name in ["bin", "dev", "proc", "tmp"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(root.join("bin/test"), "fixture").unwrap();
        let path = dir.join("image.tar");
        let mut tar = tar::Builder::new(File::create(&path).unwrap());
        tar.follow_symlinks(false);
        tar.append_dir_all(".", root).unwrap();
        tar.finish().unwrap();
        path
    }

    #[test]
    fn ownership_index_cannot_follow_a_symlinked_parent() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        fs::create_dir(base.join("owners"))?;
        let root = base.join("private");
        fs::create_dir(&root)?;
        fs::write(base.join("outside"), "untouched")?;
        symlink("..", root.join("redirect"))?;
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_uid(1001);
        header.set_gid(1002);
        header.set_mode(0o640);
        header.set_size(1);
        header.set_mtime(1);
        builder.append_data(&mut header, "redirect/outside", &b"x"[..])?;
        let data = builder.into_inner()?;
        let index = base.join("owners/example");
        owners::extract(&data[..], None, &index)?;
        fs::create_dir(base.join("images"))?;
        fs::rename(&root, base.join("images/example"))?;
        fs::set_permissions(
            base.join("images"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
        let restore = || claim_owners(base, "example", false);
        let error = restore().unwrap_err();
        assert_eq!(base.join("images").metadata()?.mode() & 0o777, 0o700);
        assert!(
            error.to_string().contains("opening image owner path"),
            "{error:#}"
        );
        let len = index.metadata()?.len();
        File::options().write(true).open(&index)?.set_len(len - 1)?;
        assert!(restore().is_err());
        assert!(!base.join("owners/example.applied").exists());
        Ok(())
    }

    #[test]
    fn tags_are_sorted_and_deduplicated() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        let tar = sample(base);
        assert!(list(base)?.is_empty());
        let id = import(base, "z", &tar)?;
        assert_eq!(id, format!("{:x}", Sha256::digest(fs::read(&tar)?)));
        let original = resolve(base, "z")?;
        let inode = original.root.metadata()?.ino();
        import(base, "a:latest", &tar)?;
        assert_eq!(original, resolve(base, "a:latest")?);
        assert_eq!(original.root.metadata()?.ino(), inode);
        assert_eq!(
            fs::read_to_string(original.root.join("bin/test"))?,
            "fixture"
        );
        assert_eq!(
            list(base)?,
            vec![("a:latest".into(), id.clone()), ("z".into(), id)]
        );
        Ok(())
    }

    #[test]
    fn bad_import_does_not_replace_tag() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        let tar = sample(base);
        let gzip = base.join("image.tgz");
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&fs::read(&tar)?)?;
        let bytes = gz.finish()?;
        fs::write(&gzip, &bytes)?;
        let id = import(base, "test", &gzip)?;
        let layer = base.join("layers").join(&id);
        let expected = format!("{:x}", Sha256::digest(fs::read(&tar)?));
        assert_eq!(fs::read_to_string(&layer)?, expected);
        fs::remove_file(&layer)?;
        assert_eq!(import(base, "test", &gzip)?, id);
        assert_eq!(fs::read_to_string(layer)?, expected);
        let original = resolve(base, "test")?;
        fs::write(&gzip, &bytes[..bytes.len() - 4])?;
        assert!(import(base, "test", &gzip).is_err());
        fs::remove_dir(base.join("input/proc"))?;
        symlink("/proc", base.join("input/proc"))?;
        let mut builder = tar::Builder::new(File::create(&tar)?);
        builder.follow_symlinks(false);
        builder.append_dir_all(".", base.join("input"))?;
        builder.finish()?;
        assert!(import(base, "test", &tar).is_err());
        assert_eq!(resolve(base, "test")?, original);
        assert_eq!(fs::read_dir(base.join("images"))?.count(), 1);
        Ok(())
    }

    #[test]
    fn configured_tags_share_trees_and_pin_their_settings() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        let tar = sample(base);
        let original = import(base, "raw", &tar)?;
        let first = Defaults::from_oci(&serde_json::json!({"Cmd":["one"]}))?;
        let second = Defaults::from_oci(&serde_json::json!({"Cmd":["two"]}))?;
        let id = import_in(base, "demo", &tar, base, Some(&first))?;
        let pinned = resolve(base, "demo")?;
        let updated = import_in(base, "demo", &tar, base, Some(&second))?;
        assert_ne!(id, original);
        assert_ne!(id, updated);
        assert_eq!(pinned.id(), id);
        assert_eq!(pinned.defaults(), Some(&first));
        let latest = resolve(base, "demo")?;
        assert_eq!(latest.root, pinned.root);
        assert_eq!(latest.defaults(), Some(&second));
        assert_eq!(fs::read_dir(base.join("images"))?.count(), 1);
        pinned.write_reference(&base.join("tags/clone"))?;
        assert_eq!(resolve(base, "clone")?, pinned);
        Ok(())
    }

    #[test]
    fn malformed_tag_never_downgrades_to_a_raw_import() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        let id = import(base, "demo", &sample(base))?;
        let path = base.join("tags/demo");
        let config = Defaults::default();
        for bad in [
            serde_json::json!({"version":2,"rootfs":id,"config":config}),
            serde_json::json!({"version":1,"rootfs":id,"config":null}),
            serde_json::json!({"version":1,"rootfs":"../","config":config}),
            serde_json::json!({"version":1,"rootfs":id,"config":{"Env":[1]}}),
        ] {
            fs::write(&path, serde_json::to_vec(&bad)?)?;
            assert!(resolve(base, "demo").is_err());
        }
        fs::write(&path, vec![b'a'; crate::config::MAX_CONFIG + 257])?;
        assert!(resolve(base, "demo").is_err());
        Ok(())
    }

    #[test]
    fn reject_digest_traversal() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        fs::create_dir(stage.0.join("tags"))?;
        fs::write(stage.0.join("tags/x"), "../".repeat(21) + "a")?;
        assert!(resolve(&stage.0, "x").is_err());
        Ok(())
    }
}
