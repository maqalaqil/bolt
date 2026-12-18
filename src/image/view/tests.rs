use super::*;
use crate::image::{layers, stacked, Stage};
use std::os::unix::fs::MetadataExt;

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-view-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        store::prepare(&path).unwrap();
        Self(path)
    }

    /// The layer list of an image made of these archives.
    fn list(&self, archives: &[Vec<u8>]) -> PathBuf {
        let ids: Vec<_> = archives.iter().map(|tar| digest::of(tar)).collect();
        let stage = Stage::new(&self.0).unwrap();
        let keys = stacked::add(&self.0, &stage.0, &ids, &|index| Ok(&archives[index][..]))
            .unwrap()
            .expect("expected layers");
        let layers: Vec<_> = keys
            .iter()
            .map(|key| layers::Layer::from_key(&self.0, key).unwrap().unwrap())
            .collect();
        layers::stack(&self.0, &layers).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Entries as (name, content, owner). A name ending in `/` is a directory.
fn tar(files: &[(&str, &str, u64)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data, owner) in files {
        let mut header = tar::Header::new_gnu();
        let directory = name.ends_with('/');
        header.set_entry_type(match directory {
            true => tar::EntryType::Directory,
            false => tar::EntryType::Regular,
        });
        header.set_mode(if directory { 0o755 } else { 0o644 });
        header.set_uid(*owner);
        header.set_gid(*owner);
        header.set_size(data.len() as u64);
        header.set_mtime(1);
        tar.append_data(&mut header, name, data.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap()
}

#[test]
fn a_flat_tree_shows_what_overlayfs_shows() -> Result<()> {
    let store = Store::new("merge");
    let bottom = tar(&[
        ("etc/", "", 0),
        ("etc/a", "1", 0),
        ("etc/b", "2", 5),
        ("opt/", "", 0),
        ("opt/x", "1", 7),
        ("opt/y/", "", 0),
        ("opt/y/z", "1", 0),
    ]);
    let top = tar(&[
        ("etc/", "", 0),
        ("etc/.wh.a", "", 0),
        ("etc/b", "22", 0),
        ("etc/c", "3", 1000),
        ("opt/", "", 0),
        ("opt/.wh..wh..opq", "", 0),
        ("opt/n", "new", 0),
    ]);
    let list = store.list(&[bottom, top]);
    let before = layers::of_root(&list)?;
    let mounted = layers::lowers(&list)?;
    assert_eq!(layers::view(&list)?, None);

    let key = build(&store.0, &list)?;
    let tree = store.0.join("images").join(&key);
    assert_eq!(layers::view(&list)?, Some(tree.clone()));
    // The list still names the same layers.
    assert_eq!(layers::of_root(&list)?, before);
    assert_eq!(layers::lowers(&list)?, mounted);
    // Building again changes nothing.
    assert_eq!(build(&store.0, &list)?, key);

    let read = |path: &str| fs::read_to_string(tree.join(path)).ok();
    assert_eq!(read("etc/a"), None);
    assert_eq!(read("etc/b").as_deref(), Some("22"));
    assert_eq!(read("etc/c").as_deref(), Some("3"));
    assert_eq!(read("opt/n").as_deref(), Some("new"));
    assert!(!tree.join("opt/x").exists() && !tree.join("opt/y").exists());
    // The bottom layer brings the mount points.
    assert!(tree.join("proc").is_dir());
    // Contents are shared, not copied.
    let same = |a: &Path, b: &Path| a.metadata().unwrap().ino() == b.metadata().unwrap().ino();
    assert!(same(&tree.join("etc/c"), &mounted[0].join("etc/c")));
    // Hidden and replaced files lose their owners.
    let (_, owners) = owners::read_index(&store.0.join("owners").join(&key))?;
    let paths: Vec<_> = owners.keys().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(paths, ["etc/c"]);
    assert_eq!(owners[Path::new("etc/c")].0, 1000);
    Ok(())
}

#[test]
fn lists_name_their_tree_on_the_first_line() {
    let line = format!("{PREFIX}{}\n{}\n", "a".repeat(64), "b".repeat(64));
    assert_eq!(named(&line), Some(&*"a".repeat(64)));
    assert_eq!(named(&format!("{}\n", "b".repeat(64))), None);
    assert_eq!(named("view ../x\n"), None);
}

#[test]
fn links_inside_a_layer_stay_links_and_contents_are_shared() -> Result<()> {
    let store = Store::new("links");
    let mut tar = tar::Builder::new(Vec::new());
    let mut directory = tar::Header::new_gnu();
    directory.set_entry_type(tar::EntryType::Directory);
    directory.set_mode(0o755);
    directory.set_size(0);
    tar.append_data(&mut directory, "bin/", &b""[..])?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o755);
    header.set_size(4);
    header.set_mtime(1);
    tar.append_data(&mut header, "bin/tool", &b"tool"[..])?;
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Link);
    link.set_mode(0o755);
    link.set_size(0);
    tar.append_link(&mut link, "bin/alias", "bin/tool")?;
    let mut symbolic = tar::Header::new_gnu();
    symbolic.set_entry_type(tar::EntryType::Symlink);
    symbolic.set_mode(0o777);
    symbolic.set_size(0);
    tar.append_link(&mut symbolic, "bin/sh", "tool")?;
    let bottom = tar.into_inner()?;
    let list = store.list(&[bottom, self::tar(&[("etc/", "", 0), ("etc/x", "x", 0)])]);
    let tree = store.0.join("images").join(build(&store.0, &list)?);
    let (tool, alias) = (
        tree.join("bin/tool").metadata()?,
        tree.join("bin/alias").metadata()?,
    );
    assert_eq!(tool.ino(), alias.ino());
    assert_eq!(fs::read(tree.join("bin/alias"))?, b"tool");
    assert_eq!(tool.mode() & 0o777, 0o755);
    let layer = &layers::lowers(&list)?[1];
    let original = layer.join("bin/tool").metadata()?;
    // A hard link to the layer, or a clone with its own inode.
    assert!(
        original.ino() == tool.ino() || original.nlink() == 2,
        "{original:?}"
    );
    Ok(())
}
