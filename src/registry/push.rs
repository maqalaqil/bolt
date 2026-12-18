//! Upload one image: layers in parallel, then the configuration, and the
//! manifest last, so that a registry never lists an incomplete image.
use super::{
    auth::Credentials,
    client::{Denied, NotFound, Repository},
    http::{Body, Client, Response, Url},
    patience::Limited,
    pull::{Progress, ATTEMPTS},
};
use crate::image::{self, name::Remote, store};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};

/// Docker sends five at a time. A layer waits for a free slot, never for the
/// slowest one of a group.
const PARALLEL: usize = 8;

struct Blob {
    hex: String,
    size: u64,
    path: PathBuf,
}

impl Blob {
    fn find(base: &Path, descriptor: &Value) -> Result<Self> {
        let digest = descriptor["digest"].as_str().unwrap_or_default();
        let hex = image::digest::parse(digest)?.to_owned();
        let path = store::blob(base, &hex);
        let size = path
            .metadata()
            .with_context(|| format!("the store no longer has {digest}, pull the image again"))?
            .len();
        ensure!(
            descriptor["size"].as_u64() == Some(size),
            "stored blob {digest} is damaged, pull the image again"
        );
        Ok(Self { hex, size, path })
    }

    fn digest(&self) -> String {
        format!("sha256:{}", self.hex)
    }

    fn short(&self) -> &str {
        &self.hex[..12]
    }
}

/// Everything that a registry needs for one image.
struct Parts {
    manifest: Vec<u8>,
    kind: String,
    config: Blob,
    layers: Vec<Blob>,
}

impl Parts {
    /// A pulled image goes back exactly as it came, with the same digest.
    fn read(base: &Path, image: &image::Resolved) -> Result<Self> {
        let Some(hex) = image.manifest() else {
            bail!("only images that came from a registry can be pushed so far");
        };
        let manifest = fs::read(store::blob(base, hex)).context("reading the image manifest")?;
        let json: Value = serde_json::from_slice(&manifest)?;
        let kind = json["mediaType"]
            .as_str()
            .unwrap_or(super::client::MANIFEST[0])
            .to_owned();
        let mut seen = HashSet::new();
        let layers = json["layers"]
            .as_array()
            .context("missing layers")?
            .iter()
            .map(|layer| Blob::find(base, layer))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            kind,
            config: Blob::find(base, &json["config"])?,
            layers: layers
                .into_iter()
                .filter(|blob| seen.insert(blob.hex.clone()))
                .collect(),
            manifest,
        })
    }
}

struct Counted<'a> {
    file: File,
    blob: &'a Blob,
    done: u64,
    progress: &'a dyn Progress,
    stop: &'a AtomicBool,
}

impl Read for Counted<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) || self.progress.cancelled() {
            return Err(io::Error::other("the push was cancelled"));
        }
        let count = self.file.read(buffer)?;
        self.done += count as u64;
        self.progress
            .bytes(self.blob.short(), "Pushing", self.done, self.blob.size);
        Ok(count)
    }
}

/// Where an upload continues. Registries may send it to another host.
fn location(reply: &Response, asked: &Url) -> Result<Url> {
    let next = reply
        .header("location")
        .context("the registry sent no upload address")?;
    let next = asked.join(next)?;
    ensure!(
        next.origin.secure || !asked.origin.secure,
        "refusing to upload over plain HTTP to {next}"
    );
    Ok(next)
}

struct Uploader<'a> {
    repository: &'a Repository<'a>,
    progress: &'a dyn Progress,
    stop: &'a AtomicBool,
}

impl Uploader<'_> {
    fn send(&self, blob: &Blob) -> Result<()> {
        for attempt in 1.. {
            let result = self.once(blob);
            let Err(e) = &result else { return Ok(()) };
            let permanent = e.is::<Denied>()
                || e.is::<NotFound>()
                || e.is::<Limited>()
                || self.progress.cancelled();
            if permanent || attempt == ATTEMPTS || self.stop.load(Ordering::Relaxed) {
                return result;
            }
            self.progress.layer(blob.short(), "Retrying");
            thread::sleep(Duration::from_millis(250 << attempt));
        }
        unreachable!()
    }

    /// Whether the registry has the blob already, as it then says.
    fn exists(&self, blob: &Blob) -> Result<bool> {
        let repository = self.repository;
        let reply = repository.request(
            &format!("blobs/{}", blob.digest()),
            |client, url, headers| client.send("HEAD", url, headers, Body::None),
        )?;
        match reply.status {
            // Some registries redirect to the storage of an existing blob.
            200 | 302 | 303 | 307 | 308 => {
                self.progress.layer(blob.short(), "Layer already exists");
                Ok(true)
            }
            404 => Ok(false),
            _ => Err(repository.failure(reply, "upload")),
        }
    }

    fn once(&self, blob: &Blob) -> Result<()> {
        if self.exists(blob)? {
            return Ok(());
        }
        let repository = self.repository;
        let mut asked = None;
        let reply = repository.request("blobs/uploads/", |client, url, headers| {
            asked = Some(url.clone());
            client.send("POST", url, headers, Body::None)
        })?;
        if reply.status != 202 {
            return Err(repository.failure(reply, "upload"));
        }
        let at = location(&reply, &asked.context("no upload request")?)?;
        drop(reply);
        // One request with the content completes the upload, as the
        // distribution specification allows, instead of PATCH and PUT.
        let mut end = at;
        end.path
            .push(if end.path.contains('?') { '&' } else { '?' });
        end.path.push_str(&format!("digest=sha256%3A{}", blob.hex));
        let reply = repository.follow(&end, &mut |client, url, headers| {
            let mut source = Counted {
                file: File::open(&blob.path)?,
                blob,
                done: 0,
                progress: self.progress,
                stop: self.stop,
            };
            let mut headers = headers.to_vec();
            headers.push(("Content-Type", "application/octet-stream"));
            client.send("PUT", url, &headers, Body::Stream(&mut source, blob.size))
        })?;
        if !matches!(reply.status, 201 | 204) {
            return Err(repository.failure(reply, "upload"));
        }
        self.progress.layer(blob.short(), "Pushed");
        Ok(())
    }

    fn all(&self, layers: &[&Blob]) -> Result<()> {
        // An insecure registry is tried with HTTPS first. One question finds
        // its address, instead of a failed handshake on every connection.
        let mut layers = layers;
        if let Some((first, rest)) = layers.split_first().filter(|_| self.repository.unsettled()) {
            if matches!(self.exists(first), Ok(true)) {
                layers = rest;
            }
        }
        let next = AtomicUsize::new(0);
        let failure = Mutex::new(None);
        thread::scope(|scope| {
            for _ in 0..layers.len().min(PARALLEL) {
                scope.spawn(|| {
                    while let Some(&blob) = layers.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Err(e) = self.send(blob) else { continue };
                        // Later failures only follow from the first one.
                        if !self.stop.swap(true, Ordering::Relaxed) {
                            self.repository.patience.stop();
                            *failure.lock().unwrap() = Some(e);
                        }
                        return;
                    }
                });
            }
        });
        failure.into_inner().unwrap().map_or(Ok(()), Err)
    }
}

pub(crate) struct Pushed {
    pub digest: String,
    pub size: usize,
}

pub(crate) fn push(
    base: &Path,
    client: &Client,
    image: &image::Resolved,
    remote: &Remote,
    credentials: Option<Credentials>,
    progress: &dyn Progress,
) -> Result<Pushed> {
    ensure!(
        remote.digest.is_none(),
        "push a tag, a digest cannot be chosen"
    );
    let parts = Parts::read(base, image)?;
    let repository = Repository::new(client, remote, "pull,push", credentials, progress)?;
    progress.message(&format!(
        "The push refers to repository [{}]",
        remote.familiar()
    ));
    let stop = AtomicBool::new(false);
    let uploader = Uploader {
        repository: &repository,
        progress,
        stop: &stop,
    };
    for layer in &parts.layers {
        progress.layer(layer.short(), "Preparing");
    }
    // The configuration goes with the layers. The largest start first.
    let mut blobs: Vec<&Blob> = parts.layers.iter().chain([&parts.config]).collect();
    blobs.sort_by_key(|blob| std::cmp::Reverse(blob.size));
    uploader.all(&blobs)?;
    let reference = remote.reference();
    let reply = repository.request(&format!("manifests/{reference}"), |client, url, headers| {
        let mut headers = headers.to_vec();
        headers.push(("Content-Type", &parts.kind));
        client.send("PUT", url, &headers, Body::Bytes(&parts.manifest))
    })?;
    if !matches!(reply.status, 200..=204) {
        return Err(repository.failure(reply, "manifest"));
    }
    Ok(Pushed {
        digest: format!("sha256:{}", image::digest::of(&parts.manifest)),
        size: parts.manifest.len(),
    })
}
