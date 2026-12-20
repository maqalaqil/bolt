//! Pull one image. Layers download in parallel while the first of them is
//! already being extracted from its growing file.
use super::{
    auth::Credentials,
    client::{Manifest, Repository, INDEX, MANIFEST},
    http::Client,
};
use crate::image::{
    self, digest,
    name::{self, Remote},
    store::{self, Config, Loaded, Origin, Platform},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex,
    },
    thread,
    time::Duration,
};

const PARALLEL: usize = 6;
pub(super) const ATTEMPTS: u32 = 6;
const MAX_CONFIG: usize = 16 * 1024 * 1024;
const MAX_LAYERS: usize = 512;

/// What a pull reports while it runs. Called from several threads.
pub(crate) trait Progress: Sync {
    /// A line about the whole image.
    fn message(&self, text: &str);
    /// Why nothing happens for a while.
    fn waiting(&self, reason: &str) {
        self.message(reason);
    }
    /// A layer, by the short form of its digest, reached a new state.
    fn layer(&self, id: &str, state: &str);
    fn bytes(&self, id: &str, state: &str, done: u64, total: u64);
    /// Nobody waits for the result any more.
    fn cancelled(&self) -> bool {
        false
    }
}

pub(crate) struct Request<'a> {
    pub remote: &'a Remote,
    pub platform: Platform,
    /// The local name.
    pub tag: &'a str,
    pub credentials: Option<Credentials>,
}

pub(crate) struct Pulled {
    pub image: Loaded,
    /// The digest that the registry has under the requested name.
    pub digest: String,
    /// False if the local image was up to date.
    pub changed: bool,
}

struct Layer {
    hex: String,
    size: u64,
}

impl Layer {
    fn short(&self) -> &str {
        &self.hex[..12]
    }
}

#[derive(Default)]
struct Status {
    written: u64,
    done: bool,
    failed: bool,
}

/// A download that others can read from before it is complete.
#[derive(Default)]
struct Download {
    file: Mutex<Option<File>>,
    status: Mutex<Status>,
    changed: Condvar,
}

impl Download {
    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap());
        self.changed.notify_all();
    }
}

struct Follow<'a> {
    download: &'a Download,
    file: Option<File>,
    at: u64,
}

impl Read for Follow<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let status = self
            .download
            .changed
            .wait_while(self.download.status.lock().unwrap(), |s| {
                // The decompressor sniffs up to four bytes. A short first
                // network read must not turn a gzip or zstd layer into tar.
                let need = if self.at == 0 { 4 } else { self.at + 1 };
                s.written < need && !s.done && !s.failed
            })
            .unwrap();
        if status.failed {
            return Err(io::Error::other("the download failed"));
        }
        let ready = status.written - self.at;
        drop(status);
        if ready == 0 {
            return Ok(0);
        }
        if self.file.is_none() {
            self.file = self
                .download
                .file
                .lock()
                .unwrap()
                .as_ref()
                .map(File::try_clone)
                .transpose()?;
        }
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| io::Error::other("missing download"))?;
        let want = buffer
            .len()
            .min(usize::try_from(ready).unwrap_or(usize::MAX));
        let count = file.read_at(&mut buffer[..want], self.at)?;
        self.at += count as u64;
        Ok(count)
    }
}

struct Fetcher<'a> {
    base: &'a Path,
    repository: &'a Repository<'a>,
    progress: &'a dyn Progress,
    stop: &'a AtomicBool,
}

impl Fetcher<'_> {
    /// Complete one blob. Interrupted downloads continue where they ended,
    /// even in a later pull.
    fn fetch(&self, layer: &Layer, download: &Download) -> Result<()> {
        let path = store::blob(self.base, &layer.hex);
        if let Ok(file) = File::open(&path) {
            return self.complete(layer, download, file);
        }
        let partial = self.base.join("blobs/partial").join(&layer.hex);
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&partial)?;
        // SAFETY: the file owns the descriptor. Another pull of the same
        // layer finishes first, and this one then uses its result.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let result = match File::open(&path) {
            Ok(file) => {
                // The other pull ended between the two opens above, so this
                // one made a new and empty file. Nobody needs it.
                let _ = fs::remove_file(&partial);
                self.complete(layer, download, file)
            }
            Err(_) => self.download(layer, download, &mut file, &partial, &path),
        };
        // Readers keep copies of this descriptor, and with it the lock. An
        // image can list one layer twice, so release it here.
        // SAFETY: as above.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        result
    }

    fn download(
        &self,
        layer: &Layer,
        download: &Download,
        file: &mut File,
        partial: &Path,
        path: &Path,
    ) -> Result<()> {
        let (mut hasher, mut at) = resume(file, layer.size)?;
        *download.file.lock().unwrap() = Some(file.try_clone()?);
        // An interrupted write can leave an invalid prefix on disk. If tar
        // sees it first, extraction can abort every pull before the digest
        // check ever gets a chance to reject it. Only pipeline fresh bytes.
        let mut resumed = at != 0;
        let mut attempt = 0;
        loop {
            while at < layer.size {
                let before = at;
                let live = (!resumed).then_some(download);
                let result = self.receive(layer, live, file, &mut hasher, &mut at);
                let Err(e) = result else { continue };
                ensure!(!self.stop.load(Ordering::Relaxed), "stopped");
                let permanent = e.is::<super::client::Denied>()
                    || e.is::<super::client::NotFound>()
                    || e.is::<super::patience::Limited>()
                    || e.downcast_ref::<io::Error>().is_some_and(|err| {
                        matches!(err.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
                    });
                attempt = if at > before { 1 } else { attempt + 1 };
                if permanent || attempt == ATTEMPTS {
                    return Err(e);
                }
                self.progress.layer(layer.short(), "Retrying");
                thread::sleep(Duration::from_millis(250 << attempt));
            }
            if hasher.finish() == layer.hex {
                break;
            }
            if !resumed {
                let _ = fs::remove_file(partial);
                bail!("layer {} is damaged, pull again", layer.short());
            }
            // Retry once under the same exclusive lock. No reader has
            // observed the rejected prefix.
            file.set_len(0)?;
            at = 0;
            hasher = digest::Hasher::new();
            resumed = false;
            attempt = 0;
            self.progress.layer(layer.short(), "Retrying");
        }
        fs::rename(partial, path)?;
        download.update(|s| {
            s.written = at;
            s.done = true;
        });
        self.progress.layer(layer.short(), "Download complete");
        Ok(())
    }

    fn complete(&self, layer: &Layer, download: &Download, file: File) -> Result<()> {
        let size = file.metadata()?.len();
        if size != layer.size {
            let _ = fs::remove_file(store::blob(self.base, &layer.hex));
            bail!("stored layer {} was damaged, pull again", layer.short());
        }
        *download.file.lock().unwrap() = Some(file);
        download.update(|s| {
            s.written = size;
            s.done = true;
        });
        self.progress.layer(layer.short(), "Already exists");
        Ok(())
    }

    fn receive(
        &self,
        layer: &Layer,
        download: Option<&Download>,
        file: &mut File,
        hasher: &mut digest::Hasher,
        at: &mut u64,
    ) -> Result<()> {
        let digest = format!("sha256:{}", layer.hex);
        let (mut body, ranged) = self.repository.blob(&digest, *at)?;
        if *at > 0 && !ranged {
            // This server cannot resume. Skip what is already here.
            let skipped = io::copy(&mut body.by_ref().take(*at), &mut io::sink())?;
            ensure!(skipped == *at, "registry closed the connection early");
        }
        let mut buffer = vec![0; 256 * 1024];
        while *at < layer.size {
            ensure!(!self.stop.load(Ordering::Relaxed), "stopped");
            if self.progress.cancelled() {
                return Err(super::client::Denied("the client cancelled the pull".into()).into());
            }
            let want = buffer
                .len()
                .min(usize::try_from(layer.size - *at).unwrap_or(usize::MAX));
            let count = body.read(&mut buffer[..want])?;
            ensure!(count > 0, "registry closed the connection early");
            // A failed write may have advanced the offset by only part of
            // the chunk. Retries must overwrite that tail, never append to it.
            file.write_all_at(&buffer[..count], *at)
                .context("writing image layer")?;
            hasher.update(&buffer[..count]);
            *at += count as u64;
            if let Some(download) = download {
                download.update(|s| s.written = *at);
            }
            self.progress
                .bytes(layer.short(), "Downloading", *at, layer.size);
        }
        // Read the end marker, so that the connection can be used again.
        ensure!(
            body.read(&mut buffer[..1])? == 0,
            "layer {} is longer than its manifest says",
            layer.short()
        );
        Ok(())
    }
}

/// Hash what an earlier attempt left behind.
fn resume(file: &mut File, size: u64) -> Result<(digest::Hasher, u64)> {
    let mut hasher = digest::Hasher::new();
    if file.metadata()?.len() > size {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::Start(0))?;
    let mut buffer = vec![0; 256 * 1024];
    let mut at = 0;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok((hasher, at));
        }
        hasher.update(&buffer[..count]);
        at += count as u64;
    }
}

/// After a failed extraction, forget layers that changed on disk, so that
/// the next pull downloads them again.
fn discard_damaged(base: &Path, layers: &[Layer]) {
    for layer in layers {
        let path = store::blob(base, &layer.hex);
        let intact = File::open(&path)
            .map_err(anyhow::Error::from)
            .and_then(|mut file| resume(&mut file, u64::MAX))
            .is_ok_and(|(hasher, _)| hasher.finish() == layer.hex);
        if !intact {
            let _ = fs::remove_file(path);
        }
    }
}

/// Follow an index to the manifest of one platform.
fn select(repository: &Repository, top: Manifest, platform: &Platform) -> Result<Manifest> {
    let mut manifest = top;
    for _ in 0..4 {
        if manifest.json["layers"].is_array() && !INDEX.contains(&manifest.kind.as_str()) {
            ensure!(
                manifest.kind.is_empty() || MANIFEST.contains(&manifest.kind.as_str()),
                "unsupported manifest type {:?}",
                manifest.kind
            );
            return Ok(manifest);
        }
        let entries = manifest.json["manifests"]
            .as_array()
            .context("unsupported image manifest, it may use the retired schema 1")?;
        let entry = entries
            .iter()
            .find(|entry| platform.matches(&entry["platform"]))
            .ok_or_else(|| {
                super::client::NotFound(format!(
                    "no matching manifest for {platform} in the manifest list entries"
                ))
            })?;
        let digest = entry["digest"].as_str().unwrap_or_default();
        digest::parse(digest)?;
        manifest = repository.manifest(digest)?;
    }
    bail!("image indexes are nested too deeply")
}

fn layers(manifest: &Value) -> Result<Vec<Layer>> {
    let entries = manifest["layers"].as_array().context("missing layers")?;
    ensure!(entries.len() <= MAX_LAYERS, "too many layers");
    entries
        .iter()
        .map(|layer| {
            Ok(Layer {
                hex: digest::parse(layer["digest"].as_str().unwrap_or_default())?.to_owned(),
                size: layer["size"].as_u64().context("invalid layer size")?,
            })
        })
        .collect()
}

fn config(
    base: &Path,
    stage: &Path,
    repository: &Repository,
    descriptor: &Value,
    platform: &Platform,
) -> Result<Config> {
    let digest = descriptor["digest"].as_str().unwrap_or_default();
    let hex = digest::parse(digest)?;
    let bytes = match fs::read(store::blob(base, hex)) {
        Ok(bytes) if digest::of(&bytes) == hex => bytes,
        _ => {
            let bytes = repository.small_blob(digest, MAX_CONFIG)?;
            store::write_blob(base, stage, &bytes)?;
            bytes
        }
    };
    Config::parse(bytes, platform)
}

/// Ask mirrors first, for images of Docker Hub. The registry itself answers
/// if no mirror does.
fn locate<'a>(
    client: &'a Client,
    request: &Request,
    progress: &'a dyn Progress,
) -> Result<(Repository<'a>, Manifest)> {
    let reference = request.remote.reference();
    if request.remote.registry == "docker.io" {
        for address in client.settings().mirrors() {
            let found = Repository::mirror(client, address, request.remote)
                .and_then(|mirror| Ok((mirror.manifest(reference)?, mirror)));
            match found {
                Ok((manifest, mut mirror)) => {
                    mirror.patience.wait_with(progress);
                    return Ok((mirror, manifest));
                }
                Err(e) => progress.message(&format!("Mirror {address} failed: {e:#}")),
            }
        }
    }
    let credentials = request.credentials.clone();
    let repository = Repository::new(client, request.remote, "pull", credentials, progress)?;
    let manifest = repository.manifest(reference)?;
    Ok((repository, manifest))
}

/// The caller holds the lock of the local name.
pub(crate) fn pull(
    base: &Path,
    scratch: &Path,
    client: &Client,
    request: &Request,
    progress: &dyn Progress,
) -> Result<Pulled> {
    store::prepare(base)?;
    let name = name::canonical(request.tag)?.into_owned();
    progress.message(&format!(
        "{}: Pulling from {}",
        request.remote.reference(),
        request.remote.path
    ));
    let (repository, top) = locate(client, request, progress)?;
    let digest = top.digest.clone();
    let done = |id: String, changed| Pulled {
        image: Loaded {
            id,
            names: vec![name.clone()],
        },
        digest: digest.clone(),
        changed,
    };
    if let Some(id) = image::current(base, &name, &digest, &request.platform)? {
        return Ok(done(id, false));
    }
    let work = store::work(base, scratch)?;
    let stage = &work.stage;
    let manifest = select(&repository, top, &request.platform)?;
    let reference = fetch(
        base,
        &stage.0,
        &repository,
        &manifest,
        &digest,
        request,
        progress,
    )?;
    store::assign(base, &stage.0, &reference, &name)?;
    Ok(done(reference.id(), true))
}

fn fetch(
    base: &Path,
    stage: &Path,
    repository: &Repository,
    manifest: &Manifest,
    digest: &str,
    request: &Request,
    progress: &dyn Progress,
) -> Result<image::Reference> {
    let layers = layers(&manifest.json)?;
    let downloads: Vec<_> = layers.iter().map(|_| Download::default()).collect();
    let stop = AtomicBool::new(false);
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let fetcher = Fetcher {
        base,
        repository,
        progress,
        stop: &stop,
    };
    let work = || {
        while let Some(layer) = layers.get(next.fetch_add(1, Ordering::Relaxed)) {
            let index = layers.iter().position(|l| std::ptr::eq(l, layer)).unwrap();
            let result = if stop.load(Ordering::Relaxed) {
                Err(anyhow!("stopped"))
            } else {
                fetcher.fetch(layer, &downloads[index])
            };
            if let Err(e) = result {
                // Later failures only follow from the first one.
                if !stop.swap(true, Ordering::Relaxed) {
                    *failure.lock().unwrap() = Some(e);
                    repository.patience.stop();
                }
                downloads[index].update(|s| s.failed = true);
            }
        }
    };
    let result = thread::scope(|scope| {
        let start = || {
            for layer in &layers {
                progress.layer(layer.short(), "Pulling fs layer");
            }
            for _ in 0..layers.len().min(PARALLEL) {
                scope.spawn(work);
            }
        };
        // An unknown configuration means an unknown image. Do not wait for
        // the configuration before starting on the layers.
        let digest_of_config = manifest.json["config"]["digest"]
            .as_str()
            .unwrap_or_default();
        let known = store::blob(base, digest::parse(digest_of_config)?).try_exists()?;
        if !known {
            start();
        }
        let result = (|| {
            let config = config(
                base,
                stage,
                repository,
                &manifest.json["config"],
                &request.platform,
            )?;
            ensure!(
                config.layers.len() == layers.len(),
                "the manifest lists {} layers, the image configuration {}",
                layers.len(),
                config.layers.len()
            );
            if known && !config.stored(base)? {
                start();
            }
            let origin = Origin {
                manifest: Some(store::write_blob(base, stage, &manifest.bytes)?),
                digest: Some(digest.trim_start_matches("sha256:").to_owned()),
            };
            store::add(base, stage, &config, origin, |index| {
                progress.layer(layers[index].short(), "Extracting");
                Ok(Follow {
                    download: &downloads[index],
                    file: None,
                    at: 0,
                })
            })
        })();
        // After a success only downloads that nobody needs are left.
        stop.store(true, Ordering::Relaxed);
        repository.patience.stop();
        result
    });
    if let Some(e) = failure.into_inner().unwrap() {
        return Err(e);
    }
    if result.is_err() {
        discard_damaged(base, &layers);
        return result;
    }
    for layer in &layers {
        progress.layer(layer.short(), "Pull complete");
    }
    result
}
