//! Load images from `docker save` and OCI layout archives. Archives come from
//! pipes too, so each file waits in a private directory until the index, which
//! is usually last, says what it is.
use super::{
    digest,
    export::{self, LayerFile},
    name,
    store::{self, Config, Loaded, Origin, Platform},
    stream, Reference,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const MAX_DOCUMENT: u64 = 16 * 1024 * 1024;
/// Stored layers compared with their digest at once.
const CHECKS: usize = 4;

/// The archive's files by name. Contents wait in numbered files, so names in
/// the archive never become paths.
struct Members {
    directory: PathBuf,
    files: HashMap<PathBuf, u64>,
    links: HashMap<PathBuf, PathBuf>,
}

fn normalize(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut clean, part| {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::ParentDir => {
                clean.pop();
            }
            _ => {}
        }
        clean
    })
}

impl Members {
    fn read(directory: &Path, input: impl Read) -> Result<Self> {
        let mut members = Self {
            directory: directory.to_owned(),
            files: HashMap::new(),
            links: HashMap::new(),
        };
        let mut archive = tar::Archive::new(input);
        for (number, entry) in (0u64..).zip(archive.entries()?) {
            let mut entry = entry.context("reading image archive")?;
            let path = normalize(&entry.path()?);
            let kind = entry.header().entry_type();
            if kind.is_file() {
                let mut file = File::create_new(directory.join(format!("file-{number}")))?;
                let size = io::copy(&mut entry, &mut file).context("reading image archive")?;
                ensure!(size == entry.size(), "image archive ends early");
                members.files.insert(path, number);
            } else if kind.is_symlink() || kind.is_hard_link() {
                // Old archives store a layer once and link to it.
                let target = entry.link_name()?.context("link without a target")?;
                let target = if kind.is_symlink() {
                    normalize(&path.parent().unwrap_or(Path::new("")).join(target))
                } else {
                    normalize(&target)
                };
                members.links.insert(path, target);
            }
        }
        // Let a compressed stream report a damaged end.
        io::copy(&mut archive.into_inner(), &mut io::sink()).context("reading image archive")?;
        Ok(members)
    }

    fn find(&self, path: &str) -> Result<PathBuf> {
        let mut path = normalize(Path::new(path));
        for _ in 0..8 {
            if let Some(number) = self.files.get(&path) {
                return Ok(self.directory.join(format!("file-{number}")));
            }
            match self.links.get(&path) {
                Some(target) => path.clone_from(target),
                None => break,
            }
        }
        bail!("image archive has no {}", path.display())
    }

    fn open(&self, path: &str) -> Result<File> {
        Ok(File::open(self.find(path)?)?)
    }

    fn has(&self, path: &str) -> bool {
        self.files.contains_key(Path::new(path))
    }

    fn document(&self, path: &str) -> Result<Vec<u8>> {
        let file = self.open(path)?;
        ensure!(
            file.metadata()?.len() <= MAX_DOCUMENT,
            "{path} in the image archive is too large"
        );
        let mut bytes = Vec::new();
        file.take(MAX_DOCUMENT).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn json(&self, path: &str) -> Result<Value> {
        serde_json::from_slice(&self.document(path)?)
            .with_context(|| format!("invalid {path} in the image archive"))
    }

    /// A document of an OCI layout, checked against its digest.
    fn blob(&self, descriptor: &Value) -> Result<(String, Vec<u8>)> {
        let hex = digest::parse(descriptor["digest"].as_str().unwrap_or_default())?;
        let bytes = self.document(&format!("blobs/sha256/{hex}"))?;
        ensure!(
            digest::of(&bytes) == hex,
            "damaged blob {hex} in the image archive"
        );
        Ok((hex.to_owned(), bytes))
    }
}

/// One image of an archive, before its layers are read.
struct Found {
    config: Vec<u8>,
    layers: Vec<String>,
    manifest: Option<Vec<u8>>,
    names: Vec<String>,
}

fn strings(value: &Value, what: &str) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    value
        .as_array()
        .and_then(|list| list.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .with_context(|| format!("invalid {what} in manifest.json"))
}

fn docker(members: &Members) -> Result<Vec<Found>> {
    let manifest = members.json("manifest.json")?;
    let images = manifest.as_array().context("invalid manifest.json")?;
    images
        .iter()
        .map(|image| {
            let config = image["Config"].as_str().context("missing image config")?;
            Ok(Found {
                config: members.document(config)?,
                layers: strings(&image["Layers"], "Layers")?,
                manifest: None,
                names: strings(&image["RepoTags"], "RepoTags")?,
            })
        })
        .collect()
}

/// Find this platform's manifest below an index entry.
fn select(
    members: &Members,
    descriptor: &Value,
    platform: &Platform,
    depth: u32,
) -> Result<Option<Vec<u8>>> {
    ensure!(depth < 4, "image indexes are nested too deeply");
    if !descriptor["platform"].is_null() && !platform.matches(&descriptor["platform"]) {
        return Ok(None);
    }
    let (_, bytes) = members.blob(descriptor)?;
    let json: Value = serde_json::from_slice(&bytes).context("invalid image manifest")?;
    let Some(entries) = json["manifests"].as_array() else {
        return Ok(Some(bytes));
    };
    for entry in entries {
        if entry["platform"].is_null() || platform.matches(&entry["platform"]) {
            if let Some(found) = select(members, entry, platform, depth + 1)? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn oci(members: &Members, platform: &Platform) -> Result<Vec<Found>> {
    let index = members.json("index.json")?;
    let entries = index["manifests"]
        .as_array()
        .context("invalid index.json")?;
    let mut images: Vec<Found> = Vec::new();
    for entry in entries {
        let Some(manifest) = select(members, entry, platform, 0)? else {
            continue;
        };
        let notes = &entry["annotations"];
        // Docker writes the full name. The OCI key often has just a tag.
        let name = notes["io.containerd.image.name"]
            .as_str()
            .or_else(|| {
                notes["org.opencontainers.image.ref.name"]
                    .as_str()
                    .filter(|name| name.contains(['/', ':']))
            })
            .map(str::to_owned);
        if let Some(same) = images
            .iter_mut()
            .find(|image| image.manifest.as_ref() == Some(&manifest))
        {
            same.names.extend(name);
            continue;
        }
        let json: Value = serde_json::from_slice(&manifest)?;
        let layers = json["layers"]
            .as_array()
            .context("unsupported manifest in the image archive")?
            .iter()
            .map(|layer| {
                let hex = digest::parse(layer["digest"].as_str().unwrap_or_default())?;
                Ok(format!("blobs/sha256/{hex}"))
            })
            .collect::<Result<_>>()?;
        images.push(Found {
            config: members.blob(&json["config"])?.1,
            layers,
            manifest: Some(manifest),
            names: name.into_iter().collect(),
        });
    }
    ensure!(
        !images.is_empty(),
        "the image archive has nothing for {platform}"
    );
    Ok(images)
}

/// Store every image of an archive without changing any name yet.
fn add(
    base: &Path,
    stage: &Path,
    input: impl Read + Send,
    as_name: Option<&str>,
) -> Result<Vec<(Reference, Vec<String>)>> {
    let platform = Platform::native();
    let members = Members::read(stage, stream::decompress(input)?)?;
    let images = if members.has("manifest.json") {
        docker(&members)?
    } else if members.has("index.json") {
        oci(&members, &platform)?
    } else {
        bail!("expected a docker save or OCI image archive, use bolt import for a root filesystem");
    };
    // A single Docker archive (e.g. Jib's dockerBuild) can be loaded
    // and pushed without executing it. Keep its declared Linux CPU. OCI
    // indices and multi-image archives still select the host platform.
    let platform = if let [Found {
        config,
        manifest: None,
        ..
    }] = images.as_slice()
    {
        let json: Value = serde_json::from_slice(config).context("invalid image configuration")?;
        let arch = json["architecture"]
            .as_str()
            .context("missing image architecture")?;
        Platform::parse(&format!("linux/{arch}"))?
    } else {
        platform
    };
    ensure!(
        as_name.is_none() || images.len() == 1,
        "expected a single image, the archive has {}",
        images.len()
    );
    images
        .into_iter()
        .enumerate()
        .map(|(number, image)| {
            let work = stage.join(format!("image-{number}"));
            fs::create_dir(&work)?;
            add_one(base, &work, &members, image, as_name, &platform)
        })
        .collect()
}

/// The digest of every layer file, which is not always in the archive.
fn files(members: &Members, layers: &[String], diffs: &[String]) -> Result<Vec<LayerFile>> {
    layers
        .iter()
        .zip(diffs)
        .map(|(path, diff)| {
            let mut file = members.open(path)?;
            let mut hash = digest::Hasher::new();
            let mut buffer = vec![0; 256 * 1024];
            let (mut size, mut suffix) = (0, "");
            loop {
                let count = file.read(&mut buffer)?;
                if size == 0 {
                    suffix = stream::suffix(&buffer[..count]);
                }
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
                size += count as u64;
            }
            let hex = hash.finish();
            let intact = match path.strip_prefix("blobs/sha256/") {
                Some(name) => name == hex,
                None => !suffix.is_empty() || hex == *diff,
            };
            ensure!(
                intact,
                "damaged archive: layer {path} does not match its digest"
            );
            Ok(LayerFile { hex, size, suffix })
        })
        .collect()
}

/// Compressed layers that were not extracted, because they are stored
/// already, were never compared with their digest. Nobody else would notice a
/// damaged file, so decompress them here, several at once. Extracted layers
/// were compared then.
fn check_skipped(
    members: &Members,
    layers: &[String],
    diffs: &[String],
    files: &[LayerFile],
    extracted: &[AtomicBool],
) -> Result<()> {
    let skipped: Vec<_> = (0..layers.len())
        .filter(|&index| {
            !extracted[index].load(Ordering::Relaxed)
                && !layers[index].starts_with("blobs/sha256/")
                && !files[index].suffix.is_empty()
        })
        .collect();
    let check = |index: usize| {
        let path = &layers[index];
        let sink = |reader: &mut dyn Read| Ok(io::copy(reader, &mut io::sink())?);
        ensure!(
            stream::digested(members.open(path)?, sink)?.1 == diffs[index],
            "damaged archive: layer {path} does not match its digest"
        );
        Ok(())
    };
    skipped.chunks(CHECKS).try_for_each(|group| {
        thread::scope(|scope| {
            let running: Vec<_> = group
                .iter()
                .map(|&i| scope.spawn(move || check(i)))
                .collect();
            running.into_iter().try_for_each(|thread| {
                thread
                    .join()
                    .map_err(|_| anyhow!("checking a layer failed"))?
            })
        })
    })
}

/// Keep the layer files, so that the image can be saved and pushed unchanged.
/// Another image of the archive may still need them here.
fn keep(base: &Path, members: &Members, paths: &[String], files: &[LayerFile]) -> Result<()> {
    for (path, file) in paths.iter().zip(files) {
        match fs::hard_link(members.find(path)?, store::blob(base, &file.hex)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                return Err(e).context("keeping a layer file");
            }
            _ => {}
        }
    }
    Ok(())
}

fn add_one(
    base: &Path,
    stage: &Path,
    members: &Members,
    image: Found,
    as_name: Option<&str>,
    platform: &Platform,
) -> Result<(Reference, Vec<String>)> {
    let names: Vec<_> = match as_name {
        Some(name) => vec![name::canonical(name)?.into_owned()],
        None => image
            .names
            .iter()
            .map(|name| {
                name::validate_new(name)?;
                Ok(name::canonical(name)?.into_owned())
            })
            .collect::<Result<_>>()?,
    };
    ensure!(
        !names.is_empty(),
        "an image in the archive has no name, choose one"
    );
    let config = Config::parse(image.config, platform)?;
    ensure!(
        config.layers.len() == image.layers.len(),
        "the image archive lists {} layers, its configuration {}",
        image.layers.len(),
        config.layers.len()
    );
    let extracted: Vec<_> = image
        .layers
        .iter()
        .map(|_| AtomicBool::new(false))
        .collect();
    let (files, reference) = thread::scope(|scope| {
        let files = scope.spawn(|| files(members, &image.layers, &config.layers));
        let reference = store::add(base, stage, &config, Origin::default(), |index| {
            extracted[index].store(true, Ordering::Relaxed);
            members.open(&image.layers[index])
        });
        let files = files.join().map_err(|_| anyhow!("reading layers failed"))?;
        anyhow::Ok((files?, reference?))
    })?;
    check_skipped(members, &image.layers, &config.layers, &files, &extracted)?;
    let manifest = image
        .manifest
        .unwrap_or_else(|| export::describe(&config.bytes, &files));
    keep(base, members, &image.layers, &files)?;
    let reference = Reference {
        manifest: Some(store::write_blob(base, stage, &manifest)?),
        ..reference
    };
    Ok((reference, names))
}

/// Load every image of an archive, compressed or not. `as_name` replaces the
/// names in an archive with a single image. All content is checked and stored
/// before the first name changes.
pub(crate) fn load(
    base: &Path,
    input: impl Read + Send,
    as_name: Option<&str>,
) -> Result<Vec<Loaded>> {
    as_name.map_or(Ok(()), name::validate_new)?;
    store::prepare(base)?;
    let work = store::work(base, base)?;
    let stage = &work.stage;
    let images = add(base, &stage.0, input, as_name)?;
    for (reference, names) in &images {
        for name in names {
            let _lock = crate::registry::lock(base, name)?;
            store::assign(base, &stage.0, reference, name)?;
        }
    }
    Ok(images
        .into_iter()
        .map(|(reference, names)| Loaded {
            id: reference.id(),
            names,
        })
        .collect())
}

/// Load a single image under a name whose lock the caller holds.
pub(crate) fn load_as(base: &Path, input: impl Read + Send, tag: &str) -> Result<Loaded> {
    name::validate_new(tag)?;
    store::prepare(base)?;
    let work = store::work(base, base)?;
    let stage = &work.stage;
    let (reference, names) = add(base, &stage.0, input, Some(tag))?
        .pop()
        .context("the image archive is empty")?;
    store::assign(base, &stage.0, &reference, tag)?;
    Ok(Loaded {
        id: reference.id(),
        names,
    })
}
