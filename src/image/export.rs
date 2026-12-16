//! The portable form of a local image: its manifest, configuration and layer
//! files, for a registry or an archive.
use super::{
    diff,
    digest::{self, Hasher},
    layers::{of_root, ImageConfig},
    store::{self, Platform},
    Resolved,
};
use anyhow::{ensure, Context, Result};
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder, File},
    io::{self, BufReader, BufWriter, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
};

pub(crate) const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub(crate) const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

/// A file that is named by its digest.
#[derive(Clone, Debug)]
pub(crate) struct Blob {
    pub hex: String,
    pub size: u64,
    pub path: PathBuf,
    /// Makes the file again. Set if an earlier push told only its digest.
    source: Option<Source>,
}

/// What a compressed layer file is made from.
#[derive(Clone, Debug)]
enum Source {
    /// A directory in the store.
    Tree(PathBuf),
    /// A tar file in the store.
    Plain(PathBuf),
}

impl Blob {
    fn stored(base: &Path, descriptor: &Value) -> Option<Self> {
        let digest = descriptor["digest"].as_str().unwrap_or_default();
        let hex = digest::parse(digest).ok()?.to_owned();
        let path = store::blob(base, &hex);
        let size = path.metadata().ok()?.len();
        (descriptor["size"].as_u64() == Some(size)).then_some(Self {
            hex,
            size,
            path,
            source: None,
        })
    }

    fn document(work: &Path, bytes: &[u8]) -> Result<Self> {
        let hex = digest::of(bytes);
        let path = work.join(&hex);
        fs::write(&path, bytes)?;
        Ok(Self {
            hex,
            size: bytes.len() as u64,
            path,
            source: None,
        })
    }

    pub fn open(&self) -> Result<File> {
        match (File::open(&self.path), &self.source) {
            (Err(e), Some(source)) if e.kind() == io::ErrorKind::NotFound => {
                let (_, hex, _) = source.write(&self.path, true)?;
                ensure!(hex == self.hex, "layer {} changed", self.short());
                Ok(File::open(&self.path)?)
            }
            (file, _) => file.with_context(|| format!("opening layer {}", self.short())),
        }
    }

    /// How clients show a layer.
    pub fn short(&self) -> &str {
        &self.hex[..12]
    }

    pub fn digest(&self) -> String {
        format!("sha256:{}", self.hex)
    }

    fn descriptor(&self, kind: &str) -> Value {
        json!({"mediaType": kind, "digest": self.digest(), "size": self.size})
    }
}

impl Source {
    /// Write the layer file. Returns the digest of its tar stream, then the
    /// digest and size of the file.
    fn write(&self, path: &Path, compress: bool) -> Result<(String, String, u64)> {
        let content = |mut output: &mut dyn Write| -> Result<()> {
            match self {
                Self::Tree(tree) => diff::write(tree, output),
                Self::Plain(file) => {
                    let mut file = BufReader::with_capacity(256 * 1024, File::open(file)?);
                    io::copy(&mut file, &mut output)?;
                    Ok(())
                }
            }
        };
        let file = BufWriter::with_capacity(256 * 1024, File::create(path)?);
        let file = Hashed::new(file);
        let (diff, file) = if compress {
            let mut tar = Hashed::new(GzEncoder::new(file, Compression::fast()));
            content(&mut tar)?;
            let (encoder, diff, _) = tar.finish();
            (Some(diff), encoder.finish()?)
        } else {
            let mut tar = file;
            content(&mut tar)?;
            (None, tar)
        };
        let (mut output, hex, size) = file.finish();
        output.flush()?;
        Ok((diff.unwrap_or_else(|| hex.clone()), hex, size))
    }

    /// Other versions of the compressor can give other bytes.
    fn record(&self, base: &Path) -> Option<PathBuf> {
        let (Self::Tree(path) | Self::Plain(path)) = self;
        Some(base.join("compressed").join(path.file_name()?))
    }

    fn known(&self, base: &Path) -> Option<(String, String, u64)> {
        let text = fs::read_to_string(self.record(base)?).ok()?;
        let mut words = text.split(' ');
        let (version, diff, hex) = (words.next()?, words.next()?, words.next()?);
        let valid = version == env!("CARGO_PKG_VERSION")
            && super::valid_digest(diff)
            && super::valid_digest(hex);
        let size = words.next()?.parse().ok()?;
        valid.then(|| (diff.to_owned(), hex.to_owned(), size))
    }

    /// Returns the digest of the tar stream and the file that holds it. An
    /// unchanged layer is compressed once, unless its file is needed again.
    fn layer(self, base: &Path, work: &Path, compress: bool) -> Result<(String, Blob)> {
        let (Self::Tree(from) | Self::Plain(from)) = &self;
        let path = work.join(from.file_name().context("invalid layer")?);
        let known = compress.then(|| self.known(base)).flatten();
        let (diff, hex, size) = match known {
            Some(known) => known,
            None => {
                let made = self.write(&path, compress)?;
                if let Some(record) = self.record(base).filter(|_| compress) {
                    let (diff, hex, size) = &made;
                    let version = env!("CARGO_PKG_VERSION");
                    let temporary = path.with_extension("record");
                    fs::write(&temporary, format!("{version} {diff} {hex} {size}"))?;
                    DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(base.join("compressed"))?;
                    fs::rename(temporary, record)?;
                }
                made
            }
        };
        let source = Some(self);
        Ok((
            diff,
            Blob {
                hex,
                size,
                path,
                source,
            },
        ))
    }
}

/// Make layer files side by side, in the order of their sources.
fn layers(
    base: &Path,
    work: &Path,
    sources: Vec<Source>,
    compress: bool,
) -> Result<Vec<(String, Blob)>> {
    let count = sources.len();
    let queue = Mutex::new(sources.into_iter().enumerate());
    let done = Mutex::new(Vec::with_capacity(count));
    let one = || -> Result<()> {
        loop {
            let Some((index, source)) = queue.lock().unwrap().next() else {
                return Ok(());
            };
            let layer = source.layer(base, work, compress)?;
            done.lock().unwrap().push((index, layer));
        }
    };
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    thread::scope(|scope| {
        let running: Vec<_> = (0..workers.min(count)).map(|_| scope.spawn(one)).collect();
        running
            .into_iter()
            .map(|worker| worker.join().expect("a layer worker panicked"))
            .collect::<Result<Vec<_>>>()
    })?;
    let mut done = done.into_inner().unwrap();
    done.sort_unstable_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, layer)| layer).collect())
}

pub(crate) struct Export {
    pub manifest: Vec<u8>,
    /// The media type of the manifest.
    pub kind: String,
    pub config: Blob,
    /// From the bottom to the top. A layer can be listed twice.
    pub layers: Vec<Blob>,
}

impl Export {
    /// An image that came with its files keeps them and all its digests.
    fn original(base: &Path, image: &Resolved) -> Result<Option<Self>> {
        let Some(hex) = image.manifest() else {
            return Ok(None);
        };
        let manifest = match fs::read(store::blob(base, hex)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            bytes => bytes.context("reading the image manifest")?,
        };
        let json: Value = serde_json::from_slice(&manifest).context("invalid image manifest")?;
        let layers = json["layers"].as_array().context("missing layers")?;
        let layers: Option<Vec<_>> = layers.iter().map(|one| Blob::stored(base, one)).collect();
        let (Some(config), Some(layers)) = (Blob::stored(base, &json["config"]), layers) else {
            return Ok(None);
        };
        Ok(Some(Self {
            kind: json["mediaType"].as_str().unwrap_or(MANIFEST).to_owned(),
            manifest,
            config,
            layers,
        }))
    }

    /// `work` holds whatever has to be made, until the caller is done.
    /// Layers are made from files with the owners that containers see, so
    /// that needs the mapped user namespace.
    pub fn new(base: &Path, image: &Resolved, work: &Path, compress: bool) -> Result<Self> {
        if let Some(original) = Self::original(base, image)? {
            // What came from a registry goes to others with the same digest.
            let local = image.reference.digest.is_none();
            return match compress && local {
                true => original.compressed(base, work),
                false => Ok(original),
            };
        }
        crate::runtime::identity::enter(base)?;
        let mut sources = Vec::new();
        for layer in of_root(&image.root)? {
            super::claim_owners(base, layer.key(), false)?;
            sources.push(Source::Tree(layer.path(base)));
        }
        let made = layers(base, work, sources, compress)?;
        let diffs: Vec<_> = made.iter().map(|(diff, _)| diff.clone()).collect();
        let config = Blob::document(work, &config(image, &diffs)?)?;
        let layers: Vec<_> = made.into_iter().map(|(_, blob)| blob).collect();
        let suffix = if compress { "+gzip" } else { "" };
        let kind = format!("{LAYER}{suffix}");
        let manifest = manifest(&config, layers.iter().map(|blob| blob.descriptor(&kind)));
        Ok(Self {
            manifest,
            kind: MANIFEST.to_owned(),
            config,
            layers,
        })
    }

    /// Layers that an archive brought along are often plain tar files. A
    /// registry and everybody who pulls from it should not have to move those.
    /// The image ID does not change, because it depends on the content only.
    fn compressed(mut self, base: &Path, work: &Path) -> Result<Self> {
        let mut manifest: Value = serde_json::from_slice(&self.manifest)?;
        let entries = manifest["layers"].as_array_mut();
        let plain: Vec<_> = entries
            .context("missing layers")?
            .iter_mut()
            .zip(&mut self.layers)
            .filter(|(entry, _)| {
                let kind = entry["mediaType"].as_str().unwrap_or_default();
                kind.ends_with(".tar")
            })
            .collect();
        // The older manifest format has no place for another layer type.
        if plain.is_empty() || self.kind != MANIFEST {
            return Ok(self);
        }
        let mut seen = HashSet::new();
        let sources = plain.iter().filter(|(_, blob)| seen.insert(&blob.path));
        let sources = sources.map(|(_, blob)| Source::Plain(blob.path.clone()));
        let made: HashMap<_, _> = layers(base, work, sources.collect(), true)?
            .into_iter()
            .collect();
        for (entry, blob) in plain {
            *blob = made.get(&blob.hex).context("missing layer")?.clone();
            *entry = blob.descriptor(&format!("{LAYER}+gzip"));
        }
        self.manifest = manifest.to_string().into_bytes();
        Ok(self)
    }

    /// Every layer file once.
    pub fn unique_layers(&self) -> Vec<Blob> {
        let mut seen = HashSet::new();
        let layers = self.layers.iter();
        layers
            .filter(|blob| seen.insert(&blob.hex))
            .cloned()
            .collect()
    }
}

fn manifest(config: &Blob, layers: impl Iterator<Item = Value>) -> Vec<u8> {
    json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": config.descriptor(CONFIG),
        "layers": layers.collect::<Vec<_>>()
    })
    .to_string()
    .into_bytes()
}

/// A layer as an archive had it.
pub(super) struct LayerFile {
    pub hex: String,
    pub size: u64,
    /// The end of the media type, which names the compression.
    pub suffix: &'static str,
}

/// Describe layer files that an archive brought along, so that the image can
/// leave the store again unchanged.
pub(super) fn describe(config: &[u8], layers: &[LayerFile]) -> Vec<u8> {
    let config = Blob {
        hex: digest::of(config),
        size: config.len() as u64,
        path: PathBuf::new(),
        source: None,
    };
    let layers = layers.iter().map(|layer| {
        json!({
            "mediaType": format!("{LAYER}{}", layer.suffix),
            "digest": format!("sha256:{}", layer.hex),
            "size": layer.size
        })
    });
    manifest(&config, layers)
}

/// The original configuration if the layers still have the digests that it
/// lists. Trees of imports and of older versions get a new one.
fn config(image: &Resolved, diffs: &[String]) -> Result<Vec<u8>> {
    let digests: Vec<_> = diffs.iter().map(|diff| format!("sha256:{diff}")).collect();
    let original = image.config_bytes()?;
    if let Some(bytes) = &original {
        let json: Value = serde_json::from_slice(bytes)?;
        if json["rootfs"]["diff_ids"] == json!(digests) {
            return Ok(bytes.clone());
        }
    }
    let mut config = match &original {
        Some(bytes) => ImageConfig::from_parent(bytes)?,
        None => {
            let mut config = ImageConfig::new(&Platform::native().architecture);
            if let Some(defaults) = image.defaults() {
                config.value()["config"] = serde_json::to_value(defaults)?;
            }
            config
        }
    };
    config.value()["rootfs"]["diff_ids"] = json!([]);
    config.value()["history"] = json!([]);
    for diff in diffs {
        config.layer(diff, json!({"created_by": "bolt"}));
    }
    Ok(config.to_bytes())
}

struct Hashed<W> {
    output: W,
    hash: Hasher,
    size: u64,
}

impl<W: Write> Hashed<W> {
    fn new(output: W) -> Self {
        Self {
            output,
            hash: Hasher::new(),
            size: 0,
        }
    }

    fn finish(self) -> (W, String, u64) {
        (self.output, self.hash.finish(), self.size)
    }
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = self.output.write(data)?;
        self.hash.update(&data[..count]);
        self.size += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}
