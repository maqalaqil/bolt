//! Store the layers of an image apart from each other, so that images share
//! them. OverlayFS joins them at launch.
//!
//! The lowest layer is a complete tree by itself, the same one that an image
//! with only this layer has. The others carry OverlayFS markers.
use super::{
    digest, owners, store, stream,
    unpack::{Below, Loose, Tree, Umask},
    usage,
};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
    thread,
};

/// The kernel accepts at most 500 lower directories.
const MAX_LAYERS: usize = 500;
/// Each one also has a thread that decompresses and one that hashes.
const PARALLEL: usize = 4;

fn layer_key(content: &str) -> String {
    digest::of(format!("bolt-layer-1\n{content}").as_bytes())
}

fn tree(base: &Path, key: &str) -> PathBuf {
    base.join("images").join(key)
}

/// Only layers with overlay markers have this record.
pub(super) fn loose_path(base: &Path, key: &str) -> PathBuf {
    base.join("layers").join(format!("{key}.loose"))
}

fn stored(base: &Path, key: &str) -> Result<bool> {
    Ok(tree(base, key).try_exists()? && owners::current(&base.join("owners").join(key)))
}

/// The keys of an image's layers, lowest first. None if it has to be one tree.
fn keys(layers: &[String]) -> Option<Vec<String>> {
    if !(2..=MAX_LAYERS).contains(&layers.len()) {
        return None;
    }
    let lowest = store::tree_key(&layers[..1]);
    let above = layers[1..].iter().map(|content| layer_key(content));
    Some(std::iter::once(lowest).chain(above).collect())
}

/// True if the stored layers on top of each other show what extraction into
/// one tree would give.
fn fits(base: &Path, keys: &[String]) -> Result<bool> {
    let mut below = Vec::new();
    for key in keys {
        if !below.is_empty() {
            let record = fs::read(loose_path(base, key)).context("reading a layer record")?;
            let loose: Loose = serde_json::from_slice(&record)?;
            if !loose.fits(&below)? {
                return Ok(false);
            }
        }
        below.push(Below {
            root: File::open(tree(base, key))?,
            mode: owners::root_mode(&base.join("owners").join(key))?,
        });
    }
    Ok(true)
}

/// Layers that all have to be there already.
pub(crate) fn find(base: &Path, layers: &[String]) -> Result<Option<Vec<String>>> {
    let Some(keys) = keys(layers) else {
        return Ok(None);
    };
    for key in &keys {
        if !stored(base, key)? {
            return Ok(None);
        }
    }
    Ok(fits(base, &keys)?.then_some(keys))
}

/// Extract the layers that are missing, several at once. None means that this
/// image works only as one tree, which is rare.
pub(crate) fn add<R: Read + Send>(
    base: &Path,
    stage: &Path,
    layers: &[String],
    open: &(impl Fn(usize) -> Result<R> + Sync),
) -> Result<Option<Vec<String>>> {
    let Some(keys) = keys(layers) else {
        return Ok(None);
    };
    let mut missing = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        // An image can list the same layer twice.
        if !keys[..index].contains(key) && !stored(base, key)? {
            missing.push(index);
        }
    }
    let umask = Umask::clear();
    let complete = each(&missing, |index| {
        extract(
            base,
            stage,
            index,
            &keys[index],
            &layers[index],
            open(index)?,
        )
        .with_context(|| format!("extracting layer {}", index + 1))
    })?;
    drop(umask);
    Ok((complete && fits(base, &keys)?).then_some(keys))
}

/// Run `work` for every index, until one fails or returns false.
fn each(indexes: &[usize], work: impl Fn(usize) -> Result<bool> + Sync) -> Result<bool> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let failure = Mutex::new(None);
    let run = || {
        while !stop.load(Ordering::Relaxed) {
            let Some(index) = indexes.get(next.fetch_add(1, Ordering::Relaxed)) else {
                return;
            };
            match work(*index) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    failure.lock().unwrap().get_or_insert(e);
                }
            }
            stop.store(true, Ordering::Relaxed);
        }
    };
    let threads = thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(PARALLEL)
        .min(indexes.len());
    thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
        run();
        others.into_iter().try_for_each(|thread| {
            thread
                .join()
                .map_err(|_| anyhow!("a layer extraction failed unexpectedly"))
        })
    })?;
    match failure.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(!stop.into_inner()),
    }
}

fn extract(
    base: &Path,
    stage: &Path,
    index: usize,
    key: &str,
    content: &str,
    input: impl Read + Send,
) -> Result<bool> {
    let stage = stage.join(format!("layer-{index}"));
    let directory = stage.join("tree");
    DirBuilder::new().mode(0o700).create(&stage)?;
    DirBuilder::new().mode(0o755).create(&directory)?;
    let mut tree = match index {
        0 => Tree::new(&directory)?,
        _ => Tree::layer(&directory)?,
    };
    let (_, found) = stream::digested(input, |reader| tree.apply(reader))?;
    ensure!(
        found == *content,
        "the layer does not match the image configuration"
    );
    if index == 0 {
        tree.complete()?;
    }
    let size = tree.size();
    let owners = stage.join("index");
    let loose = tree.finish(&owners)?;
    if loose.incomplete() {
        return Ok(false);
    }
    if index > 0 {
        // Before the tree, so that a stored layer always has its records.
        write(&stage, &loose_path(base, key), &serde_json::to_vec(&loose)?)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(base.join("diffs"))?;
        write(&stage, &base.join("diffs").join(content), key.as_bytes())?;
    }
    usage::record(base, &stage, key, size)?;
    store::publish_tree(base, &stage, key, content, &directory, &owners)?;
    Ok(true)
}

/// Store one layer of a build cache. `mode` is that of the root below it. None
/// means that OverlayFS would show something else than in the first build.
pub(crate) fn restore(
    base: &Path,
    stage: &Path,
    content: &str,
    input: impl Read + Send,
    mode: u32,
) -> Result<Option<String>> {
    let key = layer_key(content);
    if stored(base, &key)? {
        return Ok(Some(key));
    }
    // The archive does not describe its root, and then it is always 0755.
    if mode & 0o7777 != 0o755 {
        return Ok(None);
    }
    store::prepare(base)?;
    let umask = Umask::clear();
    let complete = extract(base, stage, 1, &key, content, input)?;
    drop(umask);
    Ok(complete.then_some(key))
}

fn write(stage: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    let temporary = stage.join("record");
    fs::write(&temporary, data)?;
    fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Stage;

    struct Store(PathBuf);

    impl Store {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            store::prepare(&path).unwrap();
            Self(path)
        }

        fn add(&self, layers: &[Vec<u8>]) -> (Result<Option<Vec<String>>>, usize) {
            let ids: Vec<_> = layers.iter().map(|tar| digest::of(tar)).collect();
            self.add_as(&ids, layers)
        }

        fn add_as(
            &self,
            ids: &[String],
            layers: &[Vec<u8>],
        ) -> (Result<Option<Vec<String>>>, usize) {
            let stage = Stage::new(&self.0).unwrap();
            let opened = AtomicUsize::new(0);
            let result = add(&self.0, &stage.0, ids, &|index| {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok(&layers[index][..])
            });
            (result, opened.into_inner())
        }

        fn trees(&self) -> usize {
            fs::read_dir(self.0.join("images")).unwrap().count()
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn tar(files: &[(&str, &str)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            let directory = name.ends_with('/');
            header.set_entry_type(match directory {
                true => tar::EntryType::Directory,
                false => tar::EntryType::Regular,
            });
            header.set_mode(if directory { 0o755 } else { 0o644 });
            header.set_size(data.len() as u64);
            header.set_mtime(1);
            tar.append_data(&mut header, name, data.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap()
    }

    #[test]
    fn images_share_their_layers() -> Result<()> {
        let store = Store::new("stacked");
        let system = tar(&[("etc/", ""), ("etc/a", "1"), ("etc/b", "2")]);
        let change = tar(&[("etc/", ""), ("etc/.wh.a", ""), ("etc/c", "3")]);
        let other = tar(&[("opt/", ""), ("opt/d", "4")]);
        let (first, opened) = store.add(&[system.clone(), change.clone()]);
        let first = first?.context("expected layers")?;
        assert_eq!((opened, store.trees()), (2, 2));
        assert!(tree(&store.0, &first[0]).join("proc").is_dir());
        assert!(!tree(&store.0, &first[1]).join("proc").exists());

        // Only the new layer is read.
        let (second, opened) = store.add(&[system.clone(), change.clone(), other, change.clone()]);
        let second = second?.context("expected layers")?;
        assert_eq!((opened, store.trees()), (1, 3));
        assert_eq!(second[..2], first[..]);
        assert_eq!(second[3], second[1]);

        // Records lead from the content to the tree and back.
        let content = digest::of(&change);
        let read = |path: PathBuf| fs::read_to_string(path);
        assert_eq!(read(store.0.join("diffs").join(&content))?, first[1]);
        assert_eq!(read(store.0.join("layers").join(&first[1]))?, content);
        let ids = [digest::of(&system), content];
        assert_eq!(find(&store.0, &ids)?, Some(first.clone()));
        fs::remove_dir_all(tree(&store.0, &first[1]))?;
        assert_eq!(find(&store.0, &ids)?, None);
        Ok(())
    }

    #[test]
    fn unusual_images_stay_one_tree() -> Result<()> {
        let store = Store::new("stacked-not");
        let system = tar(&[("etc/", ""), ("etc/a", "1")]);
        for (name, above) in [
            ("parent without an entry", tar(&[("etc/b", "2")])),
            ("opaque root", tar(&[(".wh..wh..opq", "")])),
            ("no mount point", tar(&[(".wh.proc", "")])),
        ] {
            let (result, _) = store.add(&[system.clone(), above]);
            assert_eq!(result?, None, "{name}");
        }
        assert_eq!(store.add(&[system]).0?, None);
        Ok(())
    }

    #[test]
    fn damaged_layers_are_not_stored() {
        let store = Store::new("stacked-bad");
        let layers = [tar(&[("a", "1")]), tar(&[("b", "2")])];
        let ids = [digest::of(&layers[0]), digest::of(b"something else")];
        let error = format!("{:#}", store.add_as(&ids, &layers).0.unwrap_err());
        assert!(error.contains("extracting layer 2"), "{error}");
        assert!(!tree(&store.0, &layer_key(&ids[1])).exists());
    }
}
