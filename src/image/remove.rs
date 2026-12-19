//! Remove names, and then the files that no name, container or build needs.
use super::{
    find::{entries, find, names, Conflict, Match},
    hold, layers, name, stacked, store, usage, Reference,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, DirBuilder},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Mutex,
};

const TRASH: &str = ".trash";

/// Set while an API client waits: the trash is emptied after the answer.
static LATER: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// Empty the trash only when `empty_later` is called, after the answer.
pub(crate) fn defer_trash() {
    *LATER.lock().unwrap() = Some(None);
}

/// Start the deferred emptying, if a removal left trash.
pub(crate) fn empty_later() {
    let pending = LATER.lock().unwrap().take().flatten();
    if let Some(base) = pending {
        detach_empty(&base);
    }
}

fn detach_empty(base: &Path) {
    if let Ok(base) = std::ffi::CString::new(base.as_os_str().as_bytes()) {
        super::view::detach(&[c"bolt", c"__empty-trash", &base]);
    }
}

/// What happened, in Docker's terms.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Removed {
    pub untagged: Vec<String>,
    /// Digests of image configurations and layers.
    pub deleted: Vec<String>,
    /// Disk space, in bytes.
    pub space: u64,
}

impl Removed {
    pub fn items(&self) -> Vec<Value> {
        let untagged = self.untagged.iter().map(|name| json!({"Untagged": name}));
        let deleted = self
            .deleted
            .iter()
            .map(|digest| json!({"Deleted": format!("sha256:{digest}")}));
        untagged.chain(deleted).collect()
    }
}

/// Containers of the server. Others are known from their locks alone.
#[derive(Debug)]
pub(crate) struct User {
    pub container: String,
    pub image: String,
    pub running: bool,
}

/// Why the last name of an image has to stay, in Docker's words.
fn conflict(image: &str, id: &str, users: &[User], locked: bool, force: bool) -> Option<Conflict> {
    let short = &id[..12];
    let users = || users.iter().filter(|user| user.image == id);
    let container = |user: &User| user.container.chars().take(12).collect::<String>();
    if let Some(user) = users().find(|user| user.running) {
        return Some(Conflict(format!(
            "conflict: unable to delete {image} (cannot be forced) - image is being used by running container {}",
            container(user)
        )));
    }
    if force || !(locked || users().next().is_some()) {
        return None;
    }
    let user = users().next().map(container);
    let user = user.map_or_else(|| "a container".into(), |id| format!("container {id}"));
    Some(Conflict(format!(
        "conflict: unable to remove repository reference \"{image}\" (must force) - {user} is using its referenced image {short}"
    )))
}

/// Remove one image or only one of its names. `force` also removes an image
/// with several names, and the names of one that stopped containers use.
pub(crate) fn remove(base: &Path, image: &str, force: bool, users: &[User]) -> Result<Removed> {
    let names = names(base)?;
    let selected = match find(base, &names, image)? {
        Match::Name(name) => vec![name],
        Match::Id(selected) => {
            ensure!(
                force || selected.len() == 1,
                Conflict(format!(
                    "conflict: unable to delete {image} (must be forced) - image is referenced in multiple repositories"
                ))
            );
            selected
        }
    };
    let reference = &names[&selected[0]];
    let id = reference.id();
    let last = names
        .iter()
        .all(|(name, other)| other.id() != id || selected.contains(name));
    if last {
        let locked = hold::busy(base, &reference.rootfs)?;
        if let Some(conflict) = conflict(image, &id, users, locked, force) {
            return Err(conflict.into());
        }
    }
    let mut removed = untag(base, &selected, |current| current.id() == id)?;
    if last {
        removed.deleted.push(id);
    }
    // A pull or build may run. A later removal frees what this one cannot.
    if let Some(freed) = collect(base)? {
        removed.deleted.extend(freed.deleted);
        removed.space = freed.space;
    }
    Ok(removed)
}

fn untag(base: &Path, names: &[String], expected: impl Fn(&Reference) -> bool) -> Result<Removed> {
    let mut removed = Removed::default();
    for name in names {
        let _lock = crate::registry::lock(base, name)?;
        // It may name another image by now.
        match Reference::read(base, name) {
            Ok(current) if expected(&current) => {
                fs::remove_file(name::entry(base, "tags", name)?)?;
                removed.untagged.push(name.clone());
            }
            Ok(_) => {}
            Err(e) if super::missing(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
}

/// Whether an image configuration is selected.
pub(crate) type Filter<'a> = &'a dyn Fn(&Value) -> Result<bool>;

/// Remove unused files and the names of images that nothing uses at the
/// moment, if `selected` accepts their configuration. Without it every name
/// stays.
pub(crate) fn prune(base: &Path, selected: Option<Filter>) -> Result<Removed> {
    let mut removed = Removed::default();
    if let Some(selected) = selected {
        let mounted = hold::mounted();
        let mut unused = Vec::new();
        for (name, reference) in names(base)? {
            if !mounted.contains(&reference.rootfs)
                && hold::exclusive(base, &reference.rootfs)?.is_some()
                && selected(&reference.document(base)?)?
            {
                unused.push((name, reference));
            }
        }
        for (name, reference) in unused {
            let id = reference.id();
            let one = untag(base, &[name], |current| current.id() == id)?;
            removed.untagged.extend(one.untagged);
            if !removed.deleted.contains(&id) {
                removed.deleted.push(id);
            }
        }
    }
    let freed = collect(base)?.ok_or_else(|| {
        Conflict("a pull, load or build is running, prune again when it has finished".into())
    })?;
    removed.deleted.extend(freed.deleted);
    removed.space = freed.space;
    Ok(removed)
}

/// What names, build caches and running programs need.
#[derive(Default)]
struct Needed {
    /// Entries of `images`.
    files: BTreeSet<String>,
    blobs: HashSet<String>,
}

impl Needed {
    fn root(&mut self, base: &Path, root: &str) -> Result<()> {
        if !self.files.insert(root.to_owned()) {
            return Ok(());
        }
        let path = base.join("images").join(root);
        if layers::is_stack(&path) {
            for layer in layers::of_root(&path)? {
                self.files.insert(layer.key().to_owned());
            }
            // Its flat tree goes with it.
            if let Some(view) = layers::view(&path)? {
                self.files
                    .extend(view.file_name().and_then(|n| n.to_str()).map(str::to_owned));
            }
        }
        Ok(())
    }

    fn reference(&mut self, base: &Path, reference: &Reference) -> Result<()> {
        self.root(base, &reference.rootfs)?;
        self.blobs.extend(reference.id.clone());
        let Some(manifest) = &reference.manifest else {
            return Ok(());
        };
        self.blobs.insert(manifest.clone());
        let bytes = match fs::read(store::blob(base, manifest)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        let manifest: Value = serde_json::from_slice(&bytes).context("invalid stored manifest")?;
        let parts = manifest["layers"].as_array().into_iter().flatten();
        let digests = parts.filter_map(|part| part["digest"].as_str());
        self.blobs.extend(
            digests
                .filter_map(|digest| digest.strip_prefix("sha256:"))
                .map(str::to_owned),
        );
        Ok(())
    }

    fn pins(&mut self, base: &Path) -> Result<()> {
        let pins = base.join("pins");
        for name in entries(&pins)? {
            for key in fs::read_to_string(pins.join(name))?.lines() {
                self.files.insert(key.to_owned());
            }
        }
        Ok(())
    }
}

/// Remove every file without a user. None if another process is adding some.
fn collect(base: &Path) -> Result<Option<Removed>> {
    let Some(_alone) = layers::exclusive(base)? else {
        return Ok(None);
    };
    let mut needed = Needed::default();
    for reference in names(base)?.values() {
        needed.reference(base, reference)?;
    }
    needed.pins(base)?;
    needed.files.extend(hold::mounted());
    let (stacks, trees): (Vec<_>, Vec<_>) = entries(&base.join("images"))?
        .into_iter()
        .filter_map(|name| name.into_string().ok())
        .filter(|name| layers::valid_root(name))
        .partition(|name| layers::is_stack(Path::new(name)));
    // Nobody can start to use these until they are out of the store.
    let mut old = Vec::new();
    for names in [stacks, trees] {
        for name in names {
            if needed.files.contains(&name) {
                continue;
            }
            match hold::exclusive(base, &name)? {
                Some(unused) => old.push((name, unused)),
                // Its layers come later in this loop.
                None => needed.root(base, &name)?,
            }
        }
    }
    let mut removed = Removed::default();
    let trash = Trash::new(base)?;
    for (name, unused) in old {
        trash.image(&name, &mut removed)?;
        unused.remove(base, &name)?;
    }
    trash.blobs(&needed.blobs, &mut removed)?;
    trash.empty();
    Ok(Some(removed))
}

/// Files leave the store in one step and are deleted afterwards. A prune that
/// was interrupted is finished by the next one.
struct Trash<'a> {
    base: &'a Path,
    path: PathBuf,
}

impl<'a> Trash<'a> {
    fn new(base: &'a Path) -> Result<Self> {
        let path = base.join(TRASH);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        Ok(Self { base, path })
    }

    fn image(&self, name: &str, removed: &mut Removed) -> Result<()> {
        let from = self.base.join("images").join(name);
        if layers::is_stack(&from) {
            return Ok(fs::remove_file(from)?);
        }
        let record = |directory: &str, name: &str| self.base.join(directory).join(name);
        let content = fs::read_to_string(record("layers", name)).unwrap_or_default();
        // The tree is deleted in the background, so take its size now. A
        // flat tree shares its files with the layers, which count them.
        removed.space += match usage::recorded(self.base, name) {
            Some(size) => size,
            None if content.is_empty() => 0,
            None => usage::space(&from)?,
        };
        if super::valid_digest(&content) {
            let link = record("diffs", &content);
            if fs::read_to_string(&link).is_ok_and(|key| key == name) {
                fs::remove_file(link)?;
            }
            removed.deleted.push(content);
        }
        let target = self.path.join(name);
        if target.try_exists()? {
            delete(&target)?;
        }
        fs::rename(from, target)?;
        for path in [
            record("layers", name),
            stacked::loose_path(self.base, name),
            record("sizes", name),
            record("owners", name),
            record("owners", &format!("{name}.applied")),
            record("compressed", name),
        ] {
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    fn blobs(&self, needed: &HashSet<String>, removed: &mut Removed) -> Result<()> {
        for directory in ["blobs/sha256", "blobs/partial"] {
            let directory = self.base.join(directory);
            for name in entries(&directory)? {
                let used = name.to_str().is_some_and(|name| needed.contains(name));
                if !used {
                    let record = self.base.join("compressed").join(&name);
                    match fs::remove_file(record) {
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    }
                    removed.space += delete(&directory.join(name))?;
                }
            }
        }
        Ok(())
    }

    /// Delete the trees in a detached process: a removal need not wait for
    /// thousands of files. The next prune finishes what it leaves.
    fn empty(&self) {
        if cfg!(test) {
            let _ = empty_trash(self.base);
            return;
        }
        match &mut *LATER.lock().unwrap() {
            Some(pending) => *pending = Some(self.base.to_owned()),
            None => detach_empty(self.base),
        }
    }
}

/// Delete a file or tree and return the space that it used. Hard links count
/// once, with their last name.
fn delete(path: &Path) -> Result<u64> {
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let meta = match path.symlink_metadata() {
        Err(e) if gone(&e) => return Ok(0),
        meta => meta?,
    };
    if !meta.is_dir() {
        // Another process that empties the trash may have been first.
        match fs::remove_file(path) {
            Err(e) if gone(&e) => return Ok(0),
            result => result.with_context(|| format!("removing {path:?}"))?,
        }
        return Ok(if meta.nlink() == 1 {
            meta.blocks() * 512
        } else {
            0
        });
    }
    if meta.permissions().mode() & 0o700 != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let mut space = meta.blocks() * 512;
    for name in entries(path)? {
        space += delete(&path.join(name))?;
    }
    match fs::remove_dir(path) {
        Err(e) if gone(&e) => {}
        result => result.with_context(|| format!("removing {path:?}"))?,
    }
    Ok(space)
}

/// Entry point of `bolt __empty-trash STORE`.
pub(crate) fn run_empty(mut args: impl Iterator<Item = String>) -> Result<i32> {
    let (Some(base), None) = (args.next(), args.next()) else {
        anyhow::bail!("usage: bolt __empty-trash STORE");
    };
    super::view::idle();
    let base = Path::new(&base);
    // Files in the trash have the owners of the mapped account.
    crate::runtime::identity::enter(base)?;
    empty_trash(base)
}

fn empty_trash(base: &Path) -> Result<i32> {
    let trash = base.join(TRASH);
    for name in entries(&trash)? {
        delete(&trash.join(name))?;
    }
    Ok(0)
}

const USAGE: &str = "usage: bolt rmi [-f] IMAGE..., or bolt image prune [-a]";

/// `bolt rmi`, `bolt image rm` and `bolt image prune`.
pub(crate) fn command(base: &Path, prunes: bool, args: &[&str]) -> Result<i32> {
    let (mut force, mut all) = (false, false);
    let mut images = Vec::new();
    for arg in args {
        match *arg {
            "-f" | "--force" => force = true,
            "-a" | "--all" if prunes => all = true,
            arg if arg.starts_with('-') => anyhow::bail!("{USAGE}"),
            arg => images.push(arg),
        }
    }
    ensure!(images.is_empty() == prunes, "{USAGE}");
    // Files of other container users can only be removed with their mapping.
    crate::runtime::identity::enter(base)?;
    if prunes {
        let removed = prune(base, all.then_some(&|_: &Value| Ok(true)))?;
        print(&removed);
        println!("Total reclaimed space: {}", usage::readable(removed.space));
        return Ok(0);
    }
    let mut code = 0;
    for image in images {
        match remove(base, image, force, &[]) {
            Ok(removed) => print(&removed),
            Err(e) => {
                eprintln!("bolt: {e:#}");
                code = 1;
            }
        }
    }
    Ok(code)
}

fn print(removed: &Removed) {
    for name in &removed.untagged {
        println!("Untagged: {name}");
    }
    for digest in &removed.deleted {
        println!("Deleted: sha256:{digest}");
    }
}

#[cfg(test)]
#[path = "remove_tests.rs"]
mod tests;
