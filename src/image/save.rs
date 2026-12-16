//! Write images as an archive that Docker and every OCI tool can load.
use super::{
    export::Export,
    find::{find, names, Match},
    name, store, Resolved,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::Path,
};

const BUFFER: usize = 256 * 1024;

struct Archive<W: Write> {
    tar: tar::Builder<W>,
    written: HashSet<String>,
}

fn header(size: u64, kind: tar::EntryType) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
    header.set_size(size);
    header.set_mtime(0);
    header
}

impl<W: Write> Archive<W> {
    fn directory(&mut self, name: &str) -> Result<()> {
        let mut header = header(0, tar::EntryType::Directory);
        Ok(self.tar.append_data(&mut header, name, io::empty())?)
    }

    fn bytes(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let mut header = header(data.len() as u64, tar::EntryType::Regular);
        Ok(self.tar.append_data(&mut header, name, data)?)
    }

    /// Images often share files, and an archive needs each only once.
    fn blob(&mut self, hex: &str, size: u64, path: &Path) -> Result<()> {
        if !self.written.insert(hex.to_owned()) {
            return Ok(());
        }
        let file = File::open(path).context("opening a layer file")?;
        let mut header = header(size, tar::EntryType::Regular);
        let name = format!("blobs/sha256/{hex}");
        let data = BufReader::with_capacity(BUFFER, file);
        Ok(self.tar.append_data(&mut header, name, data)?)
    }
}

/// The images that a request means, each once, with the names to keep. A
/// repository without a tag stands for all its tags.
pub(crate) fn select(base: &Path, wanted: &[String]) -> Result<Vec<(Resolved, Vec<String>)>> {
    let names = names(base)?;
    let mut images: Vec<(Resolved, Vec<String>)> = Vec::new();
    for text in wanted {
        let text = &*name::canonical(text)?;
        let tags: Vec<_> = names
            .keys()
            .filter(|name| name::repository(name) == text)
            .cloned()
            .collect();
        let (source, keep) = match tags.first() {
            Some(first) if name::is_repository(text) => (first.clone(), tags),
            _ => match find(base, &names, text)? {
                Match::Name(name) => (name.clone(), vec![name]),
                Match::Id(all) => (all[0].clone(), Vec::new()),
            },
        };
        // Tags of one repository can be different images.
        let all = if keep.is_empty() {
            vec![source]
        } else {
            keep.clone()
        };
        for name in all {
            let image = super::resolve(base, &name)?;
            let named = keep.contains(&name).then_some(name);
            match images
                .iter_mut()
                .find(|(other, _)| other.id() == image.id())
            {
                Some((_, names)) => names.extend(named.filter(|name| !names.contains(name))),
                None => images.push((image, named.into_iter().collect())),
            }
        }
    }
    Ok(images)
}

/// `images` are the ones to write, with the names that the archive gives them.
pub(crate) fn save(
    base: &Path,
    images: &[(Resolved, Vec<String>)],
    output: impl Write,
) -> Result<()> {
    let mut archive = Archive {
        tar: tar::Builder::new(output),
        written: HashSet::new(),
    };
    archive.directory("blobs/")?;
    archive.directory("blobs/sha256/")?;
    let mut entries = Vec::new();
    let mut legacy = Vec::new();
    for (image, names) in images {
        let work = store::stage(base)?;
        let export = Export::new(base, image, &work.0, false)?;
        for blob in export.layers.iter().chain([&export.config]) {
            archive.blob(&blob.hex, blob.size, &blob.path)?;
        }
        let hex = super::digest::of(&export.manifest);
        if archive.written.insert(hex.clone()) {
            archive.bytes(&format!("blobs/sha256/{hex}"), &export.manifest)?;
        }
        entries.extend(index(&export, &hex, names));
        let file = |hex: &str| format!("blobs/sha256/{hex}");
        let layers: Vec<_> = export.layers.iter().map(|blob| file(&blob.hex)).collect();
        legacy.push(json!({
            "Config": file(&export.config.hex), "RepoTags": names, "Layers": layers
        }));
    }
    let index = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": entries
    });
    archive.bytes("index.json", index.to_string().as_bytes())?;
    archive.bytes("manifest.json", Value::Array(legacy).to_string().as_bytes())?;
    archive.bytes("oci-layout", br#"{"imageLayoutVersion": "1.0.0"}"#)?;
    archive.tar.into_inner()?.flush()?;
    Ok(())
}

fn full(name: &str) -> String {
    name::Remote::parse(name).map_or_else(
        |_| name.to_owned(),
        |remote| format!("{}/{}:{}", remote.registry, remote.path, remote.reference()),
    )
}

/// One entry for every name, as Docker does it.
fn index(export: &Export, hex: &str, names: &[String]) -> Vec<Value> {
    let entry = json!({
        "mediaType": export.kind,
        "digest": format!("sha256:{hex}"),
        "size": export.manifest.len()
    });
    if names.is_empty() {
        return vec![entry];
    }
    let named = |name: &String| {
        let mut entry = entry.clone();
        let tag = name.rsplit_once(':').map_or("latest", |(_, tag)| tag);
        entry["annotations"] = json!({
            "io.containerd.image.name": full(name),
            "org.opencontainers.image.ref.name": tag
        });
        entry
    };
    names.iter().map(named).collect()
}

/// `bolt save [-o FILE] IMAGE...`, to standard output by default.
pub(crate) fn command(base: &Path, args: &[&str]) -> Result<i32> {
    const USAGE: &str = "usage: bolt save [-o FILE] IMAGE...";
    let (file, names) = match args {
        ["-o" | "--output", file, names @ ..] => (Some(*file), names),
        [first, names @ ..] if first.starts_with("--output=") => {
            (first.strip_prefix("--output="), names)
        }
        names => (None, names),
    };
    let flag = names.iter().any(|name| name.starts_with('-'));
    ensure!(!names.is_empty() && !flag, "{USAGE}");
    let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
    let images = select(base, &names)?;
    crate::runtime::identity::enter(base)?;
    let Some(file) = file else {
        let output = io::stdout();
        ensure!(
            !io::IsTerminal::is_terminal(&output),
            "choose a file with -o or redirect the output"
        );
        save(base, &images, output.lock())?;
        return Ok(0);
    };
    // An interrupted save must not look like a finished one.
    let partial = format!("{file}.partial-{}", std::process::id());
    let write = || -> Result<()> {
        let output = File::create_new(&partial).with_context(|| format!("creating {file}"))?;
        save(base, &images, io::BufWriter::with_capacity(BUFFER, output))?;
        Ok(fs::rename(&partial, file)?)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    Ok(0)
}
