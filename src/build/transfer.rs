//! Carry build steps to other machines and stores. A cache directory is an
//! OCI layout: one blob per layer, and a list that says which layer each
//! step's key stands for. Keys in it depend only on content, never on the
//! random names that layers have in one store.
use super::worker::{self, Worker};
use crate::image::{
    diff,
    digest::{self, Hasher},
    layers::{self, Layer},
    stacked, store, valid_digest,
};
use anyhow::{ensure, Context, Result};
use flate2::{write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::{self, BufWriter, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const CONFIG: &str = "application/vnd.bolt.build-cache.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const MAX_LIST: u64 = 64 << 20;
const MAX_WORKERS: usize = 4;

/// Where `--cache-from` reads and `--cache-to` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: PathBuf,
    /// Also keep stages whose layers are not part of the image.
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// Digest of the layer's tar form.
    pub layer: String,
    pub created: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Blob {
    digest: String,
    size: u64,
}

/// What a cache directory contains.
#[derive(Debug, Default, Serialize, Deserialize)]
struct List {
    steps: BTreeMap<String, Step>,
    /// By the digest of the uncompressed layer.
    blobs: BTreeMap<String, Blob>,
}

pub struct Import {
    path: PathBuf,
    list: List,
}

fn blob(path: &Path, hex: &str) -> PathBuf {
    path.join("blobs").join("sha256").join(hex)
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut bytes = Vec::new();
    file.take(MAX_LIST + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_LIST, "{path:?} is too large");
    Ok(Some(bytes))
}

fn checked(path: &Path, name: &Value) -> Result<Vec<u8>> {
    let hex = digest::parse(name.as_str().unwrap_or_default())?;
    let bytes = read(&blob(path, hex))?.with_context(|| format!("blob {hex} is missing"))?;
    ensure!(digest::of(&bytes) == hex, "blob {hex} is damaged");
    Ok(bytes)
}

/// The digest of the manifest and the list, or None without a cache.
fn load(path: &Path) -> Result<Option<(String, List)>> {
    let Some(index) = read(&path.join("index.json"))? else {
        return Ok(None);
    };
    let index: Value = serde_json::from_slice(&index)?;
    let name = &index["manifests"][0]["digest"];
    let manifest: Value = serde_json::from_slice(&checked(path, name)?)?;
    ensure!(
        manifest["config"]["mediaType"] == CONFIG,
        "this is not a build cache of Bolt"
    );
    let list: List = serde_json::from_slice(&checked(path, &manifest["config"]["digest"])?)?;
    for (layer, blob) in &list.blobs {
        ensure!(
            valid_digest(layer) && valid_digest(&blob.digest),
            "invalid layer name"
        );
    }
    let hex = digest::parse(name.as_str().unwrap_or_default())?;
    Ok(Some((hex.to_owned(), list)))
}

impl Import {
    /// A cache that is missing or damaged only makes the build slower.
    pub fn open(place: &Place) -> Option<Self> {
        match load(&place.path).with_context(|| format!("reading the cache in {:?}", place.path)) {
            Ok(Some((_, list))) => Some(Self {
                path: place.path.clone(),
                list,
            }),
            Ok(None) => {
                eprintln!("bolt: no build cache in {:?} yet", place.path);
                None
            }
            Err(error) => {
                eprintln!("bolt: continuing without a build cache: {error:#}");
                None
            }
        }
    }

    pub fn step(&self, key: &str) -> Option<&Step> {
        self.list
            .steps
            .get(key)
            .filter(|step| self.list.blobs.contains_key(&step.layer))
    }

    /// Bring one layer into the store. None means that it cannot lie on top of
    /// the layers below it.
    pub fn layer(&self, base: &Path, step: &Step, mode: u32) -> Result<Option<Layer>> {
        if let Some(layer) = layers::find(base, &step.layer)? {
            return Ok(Some(layer));
        }
        let name = &self.list.blobs[&step.layer].digest;
        let input = File::open(blob(&self.path, name)).context("opening a cached layer")?;
        // Extraction uses threads, which this process must not have.
        let worker = Worker::start(0, || {
            let stage = store::stage(base)?;
            stacked::restore(base, &stage.0, &step.layer, input, mode)
        })?;
        let (_, key): (_, Option<String>) = worker::wait_any(&mut vec![worker])?;
        key.map_or(Ok(None), |key| Layer::from_key(base, &key))
    }
}

/// Compress one layer. The same layer always gives the same blob.
fn compress(base: &Path, layer: &Layer, path: &Path) -> Result<Blob> {
    let staged = path.join(format!("blobs/.new-{}", std::process::id()));
    let mut output = GzEncoder::new(
        Digested {
            file: BufWriter::with_capacity(256 * 1024, File::create(&staged)?),
            hasher: Hasher::new(),
            size: 0,
        },
        Compression::fast(),
    );
    let result = diff::write(&layer.path(base), &mut output);
    if let Err(error) = result {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    let mut output = output.finish()?;
    output.file.flush()?;
    let done = Blob {
        digest: output.hasher.finish(),
        size: output.size,
    };
    fs::rename(staged, blob(path, &done.digest))?;
    Ok(done)
}

struct Digested {
    file: BufWriter<File>,
    hasher: Hasher,
    size: u64,
}

impl Write for Digested {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.file.write_all(data)?;
        self.hasher.update(data);
        self.size += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn put(path: &Path, bytes: &[u8]) -> Result<Blob> {
    let done = Blob {
        digest: digest::of(bytes),
        size: bytes.len() as u64,
    };
    replace(&blob(path, &done.digest), bytes)?;
    Ok(done)
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let staged = path.with_file_name(format!(".new-{}", std::process::id()));
    fs::write(&staged, bytes)?;
    Ok(fs::rename(staged, path)?)
}

fn descriptor(kind: &str, blob: &Blob) -> Value {
    json!({"mediaType": kind, "digest": format!("sha256:{}", blob.digest), "size": blob.size})
}

/// Every file that a list needs.
fn files(manifest: &str, config: &str, list: &List) -> BTreeSet<String> {
    let layers = list.blobs.values().map(|blob| blob.digest.clone());
    layers
        .chain([manifest.to_owned(), config.to_owned()])
        .collect()
}

/// Write the steps of one build. They replace what the directory had, and
/// layers that are already there are not written again.
pub fn export(base: &Path, place: &Place, steps: BTreeMap<String, (Step, Layer)>) -> Result<()> {
    let path = &place.path;
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(path.join("blobs/sha256"))?;
    let old = load(path).unwrap_or_default();
    let mut list = List::default();
    let mut missing: BTreeMap<String, Layer> = BTreeMap::new();
    for (key, (step, layer)) in steps {
        let known = old
            .as_ref()
            .and_then(|(_, old)| old.blobs.get(&step.layer))
            .filter(|known| blob(path, &known.digest).exists());
        match known {
            Some(known) => drop(list.blobs.insert(step.layer.clone(), known.clone())),
            None => drop(missing.insert(step.layer.clone(), layer)),
        }
        list.steps.insert(key, step);
    }
    let mut workers: Vec<Worker> = Vec::new();
    let names: Vec<String> = missing.keys().cloned().collect();
    let mut left = missing.values().enumerate();
    loop {
        while workers.len() < MAX_WORKERS {
            let Some((index, layer)) = left.next() else {
                break;
            };
            workers.push(Worker::start(index, || compress(base, layer, path))?);
        }
        if workers.is_empty() {
            break;
        }
        let (index, blob) = worker::wait_any(&mut workers)?;
        list.blobs.insert(names[index].clone(), blob);
    }
    let config = put(path, &serde_json::to_vec(&list)?)?;
    let layers: Vec<Value> = list
        .blobs
        .values()
        .map(|blob| descriptor(LAYER, blob))
        .collect();
    let manifest = put(
        path,
        &serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": descriptor(CONFIG, &config),
            "layers": layers,
        }))?,
    )?;
    replace(
        &path.join("oci-layout"),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    )?;
    let index = json!({"schemaVersion": 2, "manifests": [descriptor(MANIFEST, &manifest)]});
    replace(&path.join("index.json"), &serde_json::to_vec(&index)?)?;
    // Only files that the last export wrote, in case others share the place.
    if let Some((before, old)) = old {
        let keep = files(&manifest.digest, &config.digest, &list);
        let config = digest::of(&serde_json::to_vec(&old)?);
        for name in files(&before, &config, &old).difference(&keep) {
            let _ = fs::remove_file(blob(path, name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_caches_are_read() {
        let path = std::env::temp_dir().join(format!("bolt-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        assert!(load(&path).unwrap().is_none());
        let place = Place {
            path: path.clone(),
            all: false,
        };
        export(&path, &place, BTreeMap::new()).unwrap();
        let (first, list) = load(&path).unwrap().unwrap();
        assert!(list.steps.is_empty() && list.blobs.is_empty());
        // The same content has the same name, and nothing is left over.
        export(&path, &place, BTreeMap::new()).unwrap();
        assert_eq!(load(&path).unwrap().unwrap().0, first);
        assert_eq!(fs::read_dir(path.join("blobs/sha256")).unwrap().count(), 2);
        fs::write(blob(&path, &first), "{}").unwrap();
        assert!(load(&path).is_err());
        fs::write(
            path.join("index.json"),
            r#"{"manifests":[{"digest":"../x"}]}"#,
        )
        .unwrap();
        assert!(load(&path).is_err());
        fs::remove_dir_all(path).unwrap();
    }
}
