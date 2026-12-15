//! An unchanged clone is a new reference to immutable content. A successful
//! snapshot captures a flattened rootfs, never a process or its open devices.
use crate::{image, registry};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub fn branch(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .iter()
        .map(|s| s.to_str().context("expected UTF-8 tag"))
        .collect::<Result<Vec<_>>>()?;
    let (src, stem, count) = match args.as_slice() {
        [src, stem] => (*src, *stem, None),
        [src, stem, "--count", n] => (*src, *stem, Some(n.parse::<u32>()?)),
        _ => bail!("usage: bolt clone SOURCE NEW_TAG [--count N]"),
    };
    ensure!(
        (1..=10000).contains(&count.unwrap_or(1)),
        "count must be in 1..=10000"
    );
    image::validate_tag(stem)?;
    let tags = base.join("tags");
    let targets = if let Some(n) = count {
        (1..=n).map(|i| format!("{stem}-{i}")).collect::<Vec<_>>()
    } else {
        vec![stem.into()]
    };
    for tag in &targets {
        available(base, tag)?;
    }
    let resolved = registry::resolve(base, src)?;
    let digest = resolved.id();
    // Only hard-link the tiny metadata file. An import replaces a reference
    // via rename rather than modifying the shared inode.
    let tmp = Temp::new(base)?;
    resolved.write_reference(&tmp.0)?;
    for tag in targets {
        let _guard = registry::lock(base, &tag)?;
        available(base, &tag)?;
        fs::hard_link(&tmp.0, tags.join(&tag)).with_context(|| format!("creating {tag}"))?;
        println!("{tag} sha256:{digest}");
    }
    Ok(0)
}

fn available(base: &Path, tag: &str) -> Result<()> {
    image::validate_tag(tag)?;
    ensure!(
        !base.join("tags").join(tag).try_exists()?
            && !base.join("pending").join(tag).try_exists()?,
        "tag {tag} already exists"
    );
    Ok(())
}

pub struct Temp(PathBuf);
impl Temp {
    fn new(base: &Path) -> Result<Self> {
        for i in 0u64.. {
            let path = base.join(format!(".snapshot-{}-{i}", std::process::id()));
            match File::create_new(&path) {
                Ok(_) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn save(
    image: &image::Resolved,
    job: &crate::runtime::Job,
    tag: &str,
    session: &mut crate::network::Session,
) -> Result<i32> {
    let base = image
        .root
        .parent()
        .and_then(Path::parent)
        .context("invalid image path")?;
    available(base, tag)?;
    let tmp = Temp::new(base)?;
    let output = File::options().write(true).open(&tmp.0)?;
    let mut child = crate::runtime::spawn_snapshot(&image.root, job, output)?;
    let code = session.wait(&mut child)?;
    if code == 0 {
        let _guard = registry::lock(base, tag)?;
        available(base, tag)?;
        let digest = image::import_in(base, tag, &tmp.0, base, image.defaults())?;
        eprintln!("snapshot {tag} sha256:{digest}");
    }
    Ok(code)
}

fn append_tree(tar: &mut tar::Builder<File>, dir: &Path) -> Result<()> {
    let mut children = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        let p = entry.path();
        let rel = p.strip_prefix("/")?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            tar.append_dir(rel, &p)?;
            // These hold the kernel's mounts, never image content.
            if !["/proc", "/dev", "/sys"].iter().any(|m| p == Path::new(m)) {
                append_tree(tar, &p)?;
            }
        } else if kind.is_symlink() || kind.is_file() {
            if kind.is_file() {
                if let Some((key, value)) = image::archived_capability(&p)? {
                    tar.append_pax_extensions([(key, value.as_slice())])?;
                }
            }
            tar.append_path_with_name(&p, rel)?;
        } else {
            bail!("cannot snapshot special file {}", p.display());
        }
    }
    Ok(())
}

pub fn archive(file: File) -> Result<()> {
    let mut builder = tar::Builder::new(file);
    builder.follow_symlinks(false);
    append_tree(&mut builder, Path::new("/"))?;
    builder.finish()?;
    Ok(())
}
