//! Images as stacks of immutable layers. Builds add layers by writing into an
//! overlay's upper directory and renaming it into the store, so a layer is
//! never packed, unpacked or copied to become part of an image.
use super::{diff, digest, store, valid_digest, view, Reference};
use crate::runtime::scratch::Directory;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::{CStr, CString},
    fs::{self, DirBuilder, File},
    io::{self, BufWriter, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
};

const STACK: &str = ".stack";
/// Follows the name of a layer that a mount can leave out.
const UNMOUNTED: &str = " -";
/// Mount options have to fit into one page of at least this size.
const MAX_OPTIONS: usize = 4096;
/// The kernel accepts at most 500 lower layers.
pub const MAX_LAYERS: usize = 500;

/// A published layer. Its content never changes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Layer {
    key: String,
}

fn private(path: &Path) -> Result<()> {
    Ok(DirBuilder::new().recursive(true).mode(0o700).create(path)?)
}

/// Replace a small record in one step.
fn record(path: &Path, bytes: &[u8]) -> Result<()> {
    let staged = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&staged, bytes)?;
    fs::rename(&staged, path).with_context(|| format!("writing {path:?}"))
}

fn digest_file(path: &Path) -> Result<Option<String>> {
    let mut text = String::new();
    match File::open(path) {
        Ok(file) => file.take(65).read_to_string(&mut text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(valid_digest(&text), "invalid digest in {path:?}");
    Ok(Some(text))
}

struct Hasher(digest::Hasher);

impl Write for Hasher {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Layer {
    pub fn from_key(base: &Path, key: &str) -> Result<Option<Self>> {
        ensure!(valid_digest(key), "invalid layer name");
        let path = base.join("images").join(key);
        Ok(path
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir())
            .then(|| Self { key: key.into() }))
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn path(&self, base: &Path) -> PathBuf {
        base.join("images").join(&self.key)
    }

    /// The digest of the layer's tar form. It is computed once, and can be
    /// computed by several processes at the same time.
    pub fn diff_id(&self, base: &Path) -> Result<String> {
        let saved = base.join("layers").join(&self.key);
        if let Some(digest) = digest_file(&saved)? {
            return Ok(digest);
        }
        let mut output = BufWriter::with_capacity(256 * 1024, Hasher(digest::Hasher::new()));
        diff::write(&self.path(base), &mut output)?;
        let hasher = output.into_inner().map_err(|error| error.into_error())?;
        let digest = hasher.0.finish();
        if digest != self.key {
            private(&base.join("diffs"))?;
            record(&base.join("diffs").join(&digest), self.key.as_bytes())?;
        }
        private(&base.join("layers"))?;
        record(&saved, digest.as_bytes())?;
        Ok(digest)
    }
}

/// Find a layer by its content.
#[allow(dead_code)]
pub fn find(base: &Path, diff_id: &str) -> Result<Option<Layer>> {
    ensure!(valid_digest(diff_id), "invalid diff ID");
    if let Some(key) = digest_file(&base.join("diffs").join(diff_id))? {
        if let Some(layer) = Layer::from_key(base, &key)? {
            return Ok(Some(layer));
        }
    }
    // A key can also be an archive digest. Only its record proves the content.
    match digest_file(&base.join("layers").join(diff_id))? {
        Some(content) if content == diff_id => Layer::from_key(base, diff_id),
        _ => Ok(None),
    }
}

/// A writable directory above a chain of layers, as OverlayFS uses it.
pub struct Snapshot {
    base: PathBuf,
    directory: Rc<Directory>,
    lowers: Vec<Layer>,
}

impl Snapshot {
    /// The chain starts with its bottom layer.
    pub fn create(base: &Path, lowers: &[Layer]) -> Result<Self> {
        ensure!(lowers.len() < MAX_LAYERS, "too many image layers");
        for name in ["images", "owners", "layers", "launch"] {
            private(&base.join(name))?;
        }
        let directory = Directory::create(&base.join("snapshots"))?;
        // The merged root takes its attributes from the upper directory.
        let mode = match lowers.last() {
            Some(top) => top.path(base).metadata()?.mode() & 0o7777,
            None => 0o755,
        };
        fs::set_permissions(
            directory.path().join("upper"),
            fs::Permissions::from_mode(mode),
        )?;
        Ok(Self {
            base: base.to_owned(),
            directory: Rc::new(directory),
            lowers: lowers.to_vec(),
        })
    }

    /// Where a container launch finds the writable layer.
    pub fn directory(&self) -> Rc<Directory> {
        self.directory.clone()
    }

    pub fn upper(&self) -> PathBuf {
        self.directory.path().join("upper")
    }

    /// Mount the merged tree in the caller's private mount namespace and
    /// return its root. Close everything below it before a commit.
    pub fn open(&self, mount_point: &Path) -> Result<File> {
        let mut paths = visible(&self.base, &self.lowers)?;
        if paths.is_empty() {
            // OverlayFS needs a lower layer, even if it is empty.
            let empty = self.directory.path().join("empty");
            private(&empty)?;
            paths.push(empty);
        }
        let writable = (self.directory.path(), "volatile");
        mount(&paths, Some(writable), mount_point, 0)?;
        detach(mount_point)
    }

    /// Change the merged tree before a launch uses the same directory.
    pub fn edit(&self, mount_point: &Path, change: impl FnOnce(&File) -> Result<()>) -> Result<()> {
        let root = self.open(mount_point)?;
        change(&root)?;
        drop(root);
        // A volatile overlay marks its directory, so that nobody mistakes it
        // for one that survived a crash. This process just wrote it.
        let mark = self.directory.path().join("work/work/incompat");
        match fs::remove_dir_all(mark) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Publish the upper directory as a layer. Nothing may have it mounted.
    pub fn commit(self) -> Result<Layer> {
        let mut bytes = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let key: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        // Files already have their real owners. An empty account text means
        // that a launch looks the user up itself.
        let marker = self.base.join("owners").join(format!("{key}.applied"));
        symlink("-", marker).context("recording the layer's owners")?;
        let target = self.base.join("images").join(&key);
        fs::rename(self.upper(), &target).context("publishing the layer")?;
        Ok(Layer { key })
    }
}

/// Mount layers, top first, with a writable directory and its extra mount
/// options, or read-only.
pub(crate) fn mount(
    lowers: &[PathBuf],
    writable: Option<(&Path, &str)>,
    target: &Path,
    flags: u64,
) -> Result<()> {
    if let Some(options) = plain_options(lowers, writable) {
        let target = CString::new(target.as_os_str().as_encoded_bytes())?;
        return overlay(&target, flags, options);
    }
    // Paths go through open descriptors: their short names keep hundreds of
    // layers within one page, and no path needs quoting.
    let open = |path: &Path| -> Result<File> {
        File::open(path).with_context(|| format!("opening layer {path:?}"))
    };
    let lowers = lowers.iter().map(|p| open(p)).collect::<Result<Vec<_>>>()?;
    let target = open(target)?;
    let here = open(Path::new("."))?;
    let names: Vec<String> = lowers
        .iter()
        .map(|file| file.as_raw_fd().to_string())
        .collect();
    let mut options = format!("lowerdir={},userxattr", names.join(":"));
    let mut held = Vec::new();
    if let Some((directory, extra)) = writable {
        for (option, name) in [("upperdir", "upper"), ("workdir", "work")] {
            let file = open(&directory.join(name))?;
            options.push_str(&format!(",{option}={}", file.as_raw_fd()));
            held.push(file);
        }
        if !extra.is_empty() {
            options.push(',');
            options.push_str(extra);
        }
    }
    let target = CString::new(target.as_raw_fd().to_string())?;
    std::env::set_current_dir("/proc/self/fd")?;
    let result = overlay(&target, flags, options);
    // SAFETY: a live descriptor of the previous directory.
    if unsafe { libc::fchdir(here.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error()).context("returning to the working directory");
    }
    result
}

fn overlay(target: &CStr, flags: u64, options: String) -> Result<()> {
    let options = CString::new(options)?;
    // SAFETY: every pointer is a live, NUL-terminated string.
    let result = unsafe {
        libc::mount(
            c"overlay".as_ptr(),
            target.as_ptr(),
            c"overlay".as_ptr(),
            flags as libc::c_ulong,
            options.as_ptr().cast(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error()).context("mounting image layers");
    }
    Ok(())
}

/// The options with the paths as they are, which saves several system calls
/// for every layer of a starting container. None if a path needs quoting or
/// if they do not fit into the page that the kernel reads.
fn plain_options(lowers: &[PathBuf], writable: Option<(&Path, &str)>) -> Option<String> {
    fn add(options: &mut String, path: &Path) -> Option<()> {
        let path = path.to_str()?;
        let plain = |c: u8| c.is_ascii_alphanumeric() || b"/._-".contains(&c);
        options.push_str(path.bytes().all(plain).then_some(path)?);
        Some(())
    }
    let mut options = String::with_capacity(MAX_OPTIONS);
    for (index, path) in lowers.iter().enumerate() {
        if options.len() + path.as_os_str().len() > MAX_OPTIONS {
            return None;
        }
        options.push_str(if index == 0 { "lowerdir=" } else { ":" });
        add(&mut options, path)?;
    }
    if let Some((directory, extra)) = writable {
        options.push_str(",upperdir=");
        add(&mut options, &directory.join("upper"))?;
        options.push_str(",workdir=");
        add(&mut options, &directory.join("work"))?;
        if !extra.is_empty() {
            options.push(',');
            options.push_str(extra);
        }
    }
    options.push_str(",userxattr");
    (options.len() < MAX_OPTIONS).then_some(options)
}

/// Open the merged files of a chain, bottom layer first, for reading. The
/// mount lives as long as the returned descriptor.
pub fn open(base: &Path, layers: &[Layer], mount_point: &Path) -> Result<File> {
    if attach(base, layers, mount_point)? {
        detach(mount_point)
    } else {
        Ok(File::open(layers[0].path(base))?)
    }
}

/// Mount the merged files of a chain. False means that the first layer holds
/// all files and needs no mount.
pub fn attach(base: &Path, layers: &[Layer], mount_point: &Path) -> Result<bool> {
    ensure!(!layers.is_empty(), "no layers to open");
    // Whiteouts of a single layer hide nothing and must stay invisible.
    if layers.len() == 1 && !has_parents(base, &layers[0])? {
        return Ok(false);
    }
    let mut paths = visible(base, layers)?;
    if paths.len() == 1 {
        // A read-only overlay needs two layers.
        let empty = base.join("empty");
        private(&empty)?;
        paths.push(empty);
    }
    mount(&paths, None, mount_point, libc::MS_RDONLY)?;
    Ok(true)
}

// Imported trees and the lowest layer of a pulled image are complete. Others
// can contain overlay markers, and their digest is that of this one layer.
fn has_parents(base: &Path, layer: &Layer) -> Result<bool> {
    Ok(!base.join("owners").join(&layer.key).try_exists()?
        || super::stacked::loose_path(base, &layer.key).try_exists()?)
}

/// Keep a mount only through a descriptor, so it disappears by itself.
fn detach(mount_point: &Path) -> Result<File> {
    let root = File::open(mount_point)?;
    let path = CString::new(mount_point.as_os_str().as_encoded_bytes())?;
    // SAFETY: a live path. The descriptor above keeps the files reachable.
    if unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) } < 0 {
        return Err(io::Error::last_os_error()).context("detaching image layers");
    }
    Ok(root)
}

/// Which layers of a chain, bottom layer first, have to be mounted. OverlayFS
/// refuses a directory that is listed twice, and the upper one hides the
/// other completely. An empty layer would only make every start slower.
fn needed(base: &Path, layers: &[Layer]) -> Result<Vec<bool>> {
    let mut below = None;
    let mut needed = Vec::with_capacity(layers.len());
    for (index, layer) in layers.iter().enumerate() {
        let path = layer.path(base);
        // The root directory has the mode of the topmost layer.
        let mode = Some(match base.join("owners").join(&layer.key) {
            record if super::owners::current(&record) => super::owners::root_mode(&record)?,
            _ => path.metadata()?.mode() & 0o777,
        });
        let empty = || anyhow::Ok(fs::read_dir(&path)?.next().is_none());
        let keep = !layers[index + 1..].contains(layer) && (mode != below || !empty()?);
        if keep {
            below = mode;
        }
        needed.push(keep);
    }
    Ok(needed)
}

/// The directories to mount for a chain of layers, top layer first.
fn visible(base: &Path, layers: &[Layer]) -> Result<Vec<PathBuf>> {
    let needed = needed(base, layers)?;
    let needed = layers.iter().zip(needed).filter(|(_, needed)| *needed);
    Ok(needed.rev().map(|(layer, _)| layer.path(base)).collect())
}

/// Name a chain of layers as the root of an image. One layer needs no file.
pub fn stack(base: &Path, layers: &[Layer]) -> Result<PathBuf> {
    named_stack(base, layers, true)
}

/// The same for one build step. Its chain is used once, so no flat tree is
/// made for it. Should an image keep this chain, `stack` makes the tree then.
pub fn chain(base: &Path, layers: &[Layer]) -> Result<PathBuf> {
    named_stack(base, layers, false)
}

fn named_stack(base: &Path, layers: &[Layer], flat: bool) -> Result<PathBuf> {
    let images = base.join("images");
    match layers {
        [] => bail!("an image needs at least one layer"),
        [only] => Ok(only.path(base)),
        _ => {
            ensure!(layers.len() <= MAX_LAYERS, "too many image layers");
            let names: String = layers.iter().rev().map(|l| l.key.clone() + "\n").collect();
            let name = format!("{}{STACK}", digest::of(names.as_bytes()));
            let path = images.join(name);
            let existing = match fs::read_to_string(&path) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            if existing
                .as_deref()
                .is_some_and(|text| view::named(text).is_none())
            {
                // An earlier attempt did not finish.
                if flat {
                    view::schedule(base, &path);
                }
            }
            if existing.is_none() {
                // Find this out once, not at every start.
                let needed = needed(base, layers)?;
                let lines = layers.iter().zip(needed).rev();
                let text: String = lines
                    .map(|(layer, needed)| {
                        let mark = if needed { "" } else { UNMOUNTED };
                        format!("{}{mark}\n", layer.key)
                    })
                    .collect();
                record(&path, text.as_bytes())?;
                if flat {
                    view::schedule(base, &path);
                }
            }
            Ok(path)
        }
    }
}

/// The digest in the name of an image's root, with one layer or several.
pub(crate) fn root_digest(name: &str) -> &str {
    name.strip_suffix(STACK).unwrap_or(name)
}

pub(crate) fn valid_root(name: &str) -> bool {
    valid_digest(root_digest(name))
}

pub(crate) fn is_stack(root: &Path) -> bool {
    root.extension()
        .is_some_and(|extension| extension == "stack")
}

/// The directories that a container mounts as its root, top layer first.
pub(crate) fn lowers(root: &Path) -> Result<Vec<PathBuf>> {
    if !is_stack(root) {
        return Ok(vec![root.to_owned()]);
    }
    let images = root.parent().context("invalid image path")?;
    let text = list(root)?;
    let mounted = layer_lines(&text).filter(|line| !line.ends_with(UNMOUNTED));
    let lowers = mounted
        .map(|key| {
            ensure!(valid_digest(key), "invalid layer list");
            Ok(images.join(key))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        (1..=MAX_LAYERS).contains(&lowers.len()),
        "invalid layer list"
    );
    Ok(lowers)
}

/// The lines of a layer list that name layers, top layer first.
fn layer_lines(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.lines().filter(|line| !line.starts_with(view::PREFIX))
}

/// The flat tree of a layer list, once it exists.
pub(crate) fn view(root: &Path) -> Result<Option<PathBuf>> {
    let text = list(root)?;
    let images = root.parent().context("invalid image path")?;
    Ok(view::named(&text).map(|key| images.join(key)))
}

fn list(root: &Path) -> Result<String> {
    // One read is enough for most images.
    let mut text = String::with_capacity(2048);
    File::open(root)?
        .take((MAX_LAYERS * 67 + 71) as u64)
        .read_to_string(&mut text)?;
    Ok(text)
}

/// All layers of an image, bottom layer first.
pub fn of_root(root: &Path) -> Result<Vec<Layer>> {
    let name = root.file_name().and_then(|name| name.to_str());
    let text = match is_stack(root) {
        true => list(root)?,
        false => name.context("invalid layer name")?.to_owned(),
    };
    let layers = layer_lines(&text).rev().map(|line| {
        let key = line.strip_suffix(UNMOUNTED).unwrap_or(line);
        ensure!(valid_digest(key), "invalid layer list");
        Ok(Layer { key: key.into() })
    });
    layers.collect()
}

/// An OCI image config that is always consistent with its layers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImageConfig(Value);

impl ImageConfig {
    pub fn new(architecture: &str) -> Self {
        Self(json!({
            "architecture": architecture,
            "os": "linux",
            "config": {},
            "rootfs": {"type": "layers", "diff_ids": []},
            "history": []
        }))
    }

    pub fn from_parent(bytes: &[u8]) -> Result<Self> {
        let mut value: Value = serde_json::from_slice(bytes).context("reading the image config")?;
        ensure!(
            value.is_object() && value["rootfs"]["diff_ids"].is_array(),
            "invalid image config"
        );
        if !value["history"].is_array() {
            value["history"] = json!([]);
        }
        Ok(Self(value))
    }

    pub fn value(&mut self) -> &mut Value {
        &mut self.0
    }

    pub fn layer(&mut self, diff_id: &str, history: Value) {
        if let Some(list) = self.0["rootfs"]["diff_ids"].as_array_mut() {
            list.push(json!(format!("sha256:{diff_id}")));
        }
        self.add(history);
    }

    pub fn empty_layer(&mut self, mut history: Value) {
        history["empty_layer"] = json!(true);
        self.add(history);
    }

    fn add(&mut self, history: Value) {
        if let Some(list) = self.0["history"].as_array_mut() {
            list.push(history);
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_string().into_bytes()
    }
}

/// Store a config blob and point all names at the new image. The ID is the
/// digest of exactly these bytes.
pub fn publish(base: &Path, config: &[u8], layers: &[Layer], names: &[&str]) -> Result<String> {
    let value: Value = serde_json::from_slice(config)?;
    let wanted = value["rootfs"]["diff_ids"]
        .as_array()
        .context("missing layer digests in the image config")?;
    ensure!(
        !layers.is_empty() && wanted.len() >= layers.len(),
        "the image config lists {} layers instead of {}",
        wanted.len(),
        layers.len()
    );
    for (wanted, layer) in wanted.iter().rev().zip(layers.iter().rev()) {
        // A pulled image has all its layers in one tree, at the bottom.
        ensure!(
            !has_parents(base, layer)?
                || wanted.as_str() == Some(&format!("sha256:{}", layer.diff_id(base)?)),
            "the image config does not match its layers"
        );
    }
    let defaults = crate::config::Defaults::from_oci(&value["config"])?;
    let root = stack(base, layers)?;
    store::prepare(base)?;
    let work = store::work(base, base)?;
    let stage = &work.stage;
    let id = store::write_blob(base, &stage.0, config)?;
    let reference = Reference {
        version: 2,
        id: Some(id.clone()),
        manifest: None,
        digest: None,
        rootfs: root
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid image root")?
            .to_owned(),
        config: Some(defaults),
    };
    for name in names {
        super::name::validate_new(name)?;
        let _guard = crate::registry::lock(base, name)?;
        store::assign(base, &stage.0, &reference, name)?;
    }
    Ok(id)
}

/// Keep these layers from being pruned, under one name per owner.
pub fn pin(base: &Path, name: &str, layers: &[Layer]) -> Result<()> {
    crate::mounts::validate_name(name)?;
    private(&base.join("pins"))?;
    let text: String = layers.iter().map(|l| l.key.clone() + "\n").collect();
    record(&base.join("pins").join(name), text.as_bytes())
}

#[allow(dead_code)]
pub fn unpin(base: &Path, name: &str) -> Result<()> {
    crate::mounts::validate_name(name)?;
    match fs::remove_file(base.join("pins").join(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Held while files are used without a name that protects them.
pub struct Lease(#[allow(dead_code)] File);

pub fn lease(base: &Path) -> Result<Lease> {
    lease_with(base, libc::LOCK_SH)?.context("protecting image layers")
}

/// The same, but None instead of waiting for a removal to finish.
pub(crate) fn try_lease(base: &Path) -> Result<Option<Lease>> {
    lease_with(base, libc::LOCK_SH | libc::LOCK_NB)
}

/// None while anybody has a lease.
pub(super) fn exclusive(base: &Path) -> Result<Option<Lease>> {
    lease_with(base, libc::LOCK_EX | libc::LOCK_NB)
}

fn lease_with(base: &Path, kind: i32) -> Result<Option<Lease>> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join("layers.lock"))?;
    // SAFETY: the descriptor stays open in the returned value.
    if unsafe { libc::flock(file.as_raw_fd(), kind) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error).context("protecting image layers");
    }
    Ok(Some(Lease(file)))
}

#[cfg(test)]
#[path = "layers_tests.rs"]
mod tests;
