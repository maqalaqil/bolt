//! Per-user store for trusted, flattened root filesystems. Imports publish a
//! complete tree first and atomically change the tag last. Readers never lock.
use anyhow::{ensure, Context, Result};
use flate2::read::MultiGzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{absolute, Path, PathBuf};

pub(crate) fn validate_tag(tag: &str) -> Result<()> {
    ensure!(
        tag.len() <= 128
            && tag.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)),
        "invalid local tag {tag:?}: start with a letter or digit, then use letters, digits, '_', '.', ':' or '-' (128 bytes max)"
    );
    Ok(())
}

pub(crate) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

fn digest_for(base: &Path, tag: &str) -> Result<String> {
    validate_tag(tag)?;
    let digest = fs::read_to_string(base.join("tags").join(tag))
        .with_context(|| format!("cannot read local image {tag:?}, import it first"))?;
    ensure!(valid_digest(&digest), "invalid image digest for {tag:?}");
    Ok(digest)
}

pub fn resolve(base: &Path, tag: &str) -> Result<PathBuf> {
    let path = absolute(base)?.join("images").join(digest_for(base, tag)?);
    ensure!(path.symlink_metadata()?.is_dir(), "invalid image directory");
    Ok(path)
}

pub fn list(base: &Path) -> Result<Vec<(String, String)>> {
    let tags = base.join("tags");
    if !tags.try_exists()? {
        return Ok(vec![]);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(tags)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid tag filename"))?;
        let digest = digest_for(base, &name)?;
        result.push((name, digest));
    }
    result.sort_unstable();
    Ok(result)
}

// Allocate the private scratch directory on the same filesystem as the store.
// A killed importer can leave a directory behind, so tolerate PID reuse.
struct Stage(PathBuf);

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

fn unpack(mut reader: impl Read, root: &Path) -> Result<()> {
    // Archive::unpack confines writes to the fresh destination. Leave setuid,
    // owner IDs and extended attributes disabled for this single-UID runner.
    tar::Archive::new(&mut reader).unpack(root)?;
    // tar may finish before the gzip checksum and length have been validated.
    io::copy(&mut reader, &mut io::sink())?;
    for name in ["proc", "dev", "tmp", "bin"] {
        let meta = root
            .join(name)
            .symlink_metadata()
            .with_context(|| format!("expected a flattened rootfs with /{name}"))?;
        ensure!(
            meta.is_dir() || (name == "bin" && meta.is_symlink()),
            "invalid /{name} in rootfs"
        );
    }
    Ok(())
}

/// Import a local tar or tar.gz. The returned SHA-256 identifies the exact
/// archive bytes. The caller must keep the source unchanged during import.
pub fn import(base: &Path, tag: &str, archive: &Path) -> Result<String> {
    import_in(base, tag, archive, base)
}

// Pull helpers stage all unpublished content under a private directory
// owned by the daemon, so even an interrupted extraction can be cleaned up.
pub(crate) fn import_in(base: &Path, tag: &str, archive: &Path, scratch: &Path) -> Result<String> {
    validate_tag(tag)?;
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

    let images = base.join("images");
    let tags = base.join("tags");
    let layers = base.join("layers");
    for dir in [&images, &tags, &layers, &base.join("launch")] {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // Serialize writers so concurrent imports of one archive unpack it once.
    // SAFETY: lock owns the file descriptor until this function returns.
    let lock = File::open(&images)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let stage = Stage::new(scratch)?;
    let destination = images.join(&digest);
    let layer_ref = layers.join(&digest);
    let new_tree = !destination.try_exists()?;
    if new_tree || !layer_ref.try_exists()? {
        let root = stage.0.join("rootfs");
        input.rewind()?;
        let diff = if input.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
            let mut decoded = HashReader {
                inner: MultiGzDecoder::new(input),
                hash: Sha256::new(),
            };
            if new_tree {
                unpack(&mut decoded, &root).context("importing rootfs tar")?;
            } else {
                io::copy(&mut decoded, &mut io::sink())?;
            }
            format!("{:x}", decoded.hash.finalize())
        } else {
            if new_tree {
                unpack(input, &root).context("importing rootfs tar")?;
            }
            digest.clone()
        };
        fs::write(stage.0.join("diff"), diff)?;
        fs::rename(stage.0.join("diff"), layer_ref)?;
        if new_tree {
            fs::rename(root, &destination)?;
        }
    }
    ensure!(
        destination.symlink_metadata()?.is_dir(),
        "invalid image directory"
    );
    let reference = stage.0.join("tag");
    fs::write(&reference, &digest)?;
    fs::rename(reference, tags.join(tag))?;
    Ok(digest)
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
    fn tags_are_sorted_and_deduplicated() -> Result<()> {
        let stage = Stage::new(&std::env::temp_dir())?;
        let base = &stage.0;
        let tar = sample(base);
        assert!(list(base)?.is_empty());
        let id = import(base, "z", &tar)?;
        assert_eq!(id, format!("{:x}", Sha256::digest(fs::read(&tar)?)));
        let original = resolve(base, "z")?;
        let inode = original.metadata()?.ino();
        import(base, "a:latest", &tar)?;
        assert_eq!(original, resolve(base, "a:latest")?);
        assert_eq!(original.metadata()?.ino(), inode);
        assert_eq!(fs::read_to_string(original.join("bin/test"))?, "fixture");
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
    fn reject_tag_and_digest_traversal() -> Result<()> {
        for tag in [
            "",
            ".",
            "..",
            "../x",
            "/tmp/foo",
            "a/b",
            "x\n",
            &"a".repeat(129),
        ] {
            assert!(validate_tag(tag).is_err());
        }
        let stage = Stage::new(&std::env::temp_dir())?;
        fs::create_dir(stage.0.join("tags"))?;
        fs::write(stage.0.join("tags/x"), "../".repeat(21) + "a")?;
        assert!(resolve(&stage.0, "x").is_err());
        Ok(())
    }
}
