//! Bring images from Bolt's store into the node. The archive goes straight
//! from one process to the other, so it never takes space of its own.
//!
//! Bolt keeps an image as one unpacked tree. A helper in the user namespace of
//! the containers writes that tree as a layer, once to learn its size and
//! digest and once into the archive, because a tar header comes before the
//! data that it describes.
use super::{Cluster, NAME, STOPPED};
use crate::{image, runtime::identity};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    process::{Child, ChildStdin, Output, Stdio},
    thread,
};

/// The containerd namespace that Kubernetes reads.
const IMPORT: [&str; 6] = ["ctr", "--namespace", "k8s.io", "images", "import", "-"];
/// The hidden command of the helper that writes a layer.
pub(super) const LAYER: &str = "__layer";

fn complaint(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    text.trim().trim_start_matches("bolt: ").to_owned()
}

/// Kubernetes asks the registry again for these unless the pod says otherwise.
fn always_pulled(name: &str) -> bool {
    let last = name.rsplit('/').next().unwrap_or(name);
    !name.contains('@') && last.split_once(':').is_none_or(|(_, tag)| tag == "latest")
}

/// Counts and hashes what passes through.
struct Hashing<R> {
    inner: R,
    hash: Sha256,
    size: u64,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hash.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }
}

impl<R> Hashing<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            size: 0,
        }
    }

    fn digest(&self) -> String {
        format!("{:x}", self.hash.clone().finalize())
    }
}

/// One image as Docker's archive describes it.
struct Entry {
    name: String,
    digest: String,
    layer: (String, u64),
    config: String,
}

impl Entry {
    fn config_name(&self) -> String {
        format!("{:x}.json", Sha256::digest(self.config.as_bytes()))
    }

    fn layer_name(&self) -> String {
        format!("{}/layer.tar", self.layer.0)
    }
}

/// True if the pipe to the node broke, which a refusal of the node causes.
fn broken(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    })
}

impl Cluster<'_> {
    fn helper(&self, digest: &str) -> Result<Child> {
        let mut command = if identity::mapped() {
            let program = std::env::current_exe()?;
            let program = program.to_str().context("the path of bolt is not UTF-8")?;
            self.bolt(&["unshare", program, "k8s", LAYER, digest])?
        } else {
            self.bolt(&["k8s", LAYER, digest])?
        };
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(child)
    }

    /// Read the layer once to learn what the archive must announce.
    fn measure(&self, name: &str) -> Result<Entry> {
        let resolved = image::resolve(self.store, name)?;
        let digest = resolved
            .root
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid image directory")?
            .to_owned();
        let mut child = self.helper(&digest)?;
        let mut stdout = child.stdout.take().context("no output")?;
        let mut hashing = Hashing::new(&mut stdout);
        io::copy(&mut hashing, &mut io::sink())?;
        let layer = (hashing.digest(), hashing.size);
        let output = child.wait_with_output()?;
        ensure!(output.status.success(), "{}", complaint(&output));
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "amd64",
        };
        let config = json!({
            "architecture": arch,
            "os": "linux",
            "config": resolved.defaults().cloned().unwrap_or_default(),
            "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{}", layer.0)]},
            "history": [{"created_by": "bolt k8s load"}],
        })
        .to_string();
        Ok(Entry {
            name: name.to_owned(),
            digest,
            layer,
            config,
        })
    }

    /// Write the archive: layers first, the manifest last. containerd keeps
    /// every file and reads the manifest at the end.
    fn send(&self, entries: &[Entry], node: ChildStdin) -> Result<()> {
        let mut tar = tar::Builder::new(node);
        let mut manifest = Vec::new();
        for entry in entries {
            let mut child = self.helper(&entry.digest)?;
            let stdout = child.stdout.take().context("no output")?;
            let mut hashing = Hashing::new(stdout);
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(entry.layer.1);
            let limited = (&mut hashing).take(entry.layer.1);
            let appended = tar.append_data(&mut header, entry.layer_name(), limited);
            let copied = (hashing.size, hashing.digest());
            // Close the pipe first: a helper that the node stopped reading
            // would otherwise wait for us forever.
            drop(hashing);
            let output = child.wait_with_output()?;
            appended?;
            ensure!(output.status.success(), "{}", complaint(&output));
            ensure!(
                copied == (entry.layer.1, entry.layer.0.clone()),
                "{} changed while it was copied. Try again",
                entry.name
            );
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(entry.config.len() as u64);
            tar.append_data(&mut header, entry.config_name(), entry.config.as_bytes())?;
            manifest.push(json!({
                "Config": entry.config_name(),
                "RepoTags": [image_name(&entry.name)],
                "Layers": [entry.layer_name()],
            }));
        }
        let manifest = serde_json::to_vec(&manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(manifest.len() as u64);
        tar.append_data(&mut header, "manifest.json", &manifest[..])?;
        tar.into_inner()?.flush()?;
        Ok(())
    }

    pub(super) fn load(&self, images: &[String]) -> Result<()> {
        ensure!(self.running()?, STOPPED);
        let entries = images
            .iter()
            .map(|name| self.measure(name))
            .collect::<Result<Vec<_>>>()?;
        let mut command = vec!["exec", "-i", NAME];
        command.extend(IMPORT);
        let mut receiver = self
            .bolt(&command)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let node = receiver.stdin.take().context("no input")?;
        let (sent, received) = thread::scope(|scope| {
            let sent = scope.spawn(|| self.send(&entries, node));
            let received = receiver.wait_with_output();
            (sent.join().expect("the writer does not panic"), received)
        });
        let received = received?;
        match sent {
            Err(e) if received.status.success() || !broken(&e) => return Err(e),
            _ if !received.status.success() => {
                bail!("the node refused the images: {}", complaint(&received))
            }
            _ => {}
        }
        report(images)
    }
}

/// The name that Kubernetes looks for. containerd stores `app:v1` as
/// `docker.io/library/app:v1`, as a pull would.
fn image_name(name: &str) -> String {
    let first = name.split('/').next().unwrap_or(name);
    let has_host = name.contains('/') && (first.contains(['.', ':']) || first == "localhost");
    match (has_host, name.contains('/')) {
        (true, _) => name.to_owned(),
        (false, true) => format!("docker.io/{name}"),
        (false, false) => format!("docker.io/library/{name}"),
    }
}

fn report(images: &[String]) -> Result<()> {
    let mut output = io::stdout().lock();
    for image in images {
        writeln!(output, "Loaded {image}")?;
        if always_pulled(image) {
            eprintln!(
                "bolt: Kubernetes looks for {image} in its registry unless the pod sets imagePullPolicy: IfNotPresent"
            );
        }
    }
    Ok(())
}

/// The helper: write the tree of one image as a tar layer to stdout. It runs
/// as root of the containers' user namespace, so owners are the image's own.
pub(super) fn layer(store: &Path, digest: &str) -> Result<i32> {
    ensure!(image::valid_digest(digest), "invalid image digest");
    let mapped = identity::mapped();
    if mapped {
        image::claim_owners(store, digest, true)?;
    }
    let root = store.join("images").join(digest);
    let stdout = io::stdout().lock();
    let mut tar = tar::Builder::new(io::BufWriter::with_capacity(1 << 20, stdout));
    add(&mut tar, &root, Path::new(""), mapped)?;
    tar.into_inner()?.flush()?;
    Ok(0)
}

/// Sorted, so that both readings give the same bytes.
fn add(tar: &mut tar::Builder<impl Write>, dir: &Path, at: &Path, mapped: bool) -> Result<()> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let inside = at.join(&name);
        let meta = fs::symlink_metadata(&path)?;
        let kind = meta.file_type();
        if kind.is_socket() {
            // A socket only means something to the process that made it.
            continue;
        }
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&meta, tar::HeaderMode::Complete);
        if !mapped {
            // Without delegated IDs every file of an image belongs to root.
            header.set_uid(0);
            header.set_gid(0);
        }
        if kind.is_symlink() {
            tar.append_link(&mut header, &inside, fs::read_link(&path)?)?;
        } else if kind.is_file() {
            tar.append_data(&mut header, &inside, File::open(&path)?)?;
        } else if kind.is_dir() {
            header.set_size(0);
            tar.append_data(&mut header, &inside, io::empty())?;
            add(tar, &path, &inside, mapped)?;
        } else {
            header.set_size(0);
            header.set_device_major(libc::major(meta.rdev()))?;
            header.set_device_minor(libc::minor(meta.rdev()))?;
            tar.append_data(&mut header, &inside, io::empty())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{always_pulled, image_name};

    #[test]
    fn tags_that_kubernetes_pulls_again_are_known() {
        for name in [
            "app",
            "app:latest",
            "host:5000/team/app",
            "host:5000/app:latest",
        ] {
            assert!(always_pulled(name), "{name}");
        }
        for name in ["app:v1", "host:5000/app:v1", "app@sha256:00"] {
            assert!(!always_pulled(name), "{name}");
        }
    }

    #[test]
    fn names_are_spelled_as_a_pull_would() {
        assert_eq!(image_name("app:v1"), "docker.io/library/app:v1");
        assert_eq!(image_name("team/app:v1"), "docker.io/team/app:v1");
        assert_eq!(image_name("host:5000/app:v1"), "host:5000/app:v1");
        assert_eq!(image_name("ghcr.io/a/b:1"), "ghcr.io/a/b:1");
        assert_eq!(image_name("localhost/app:1"), "localhost/app:1");
    }
}
