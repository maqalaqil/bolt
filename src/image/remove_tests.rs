use super::*;
use crate::image::{self, digest, load, save, usage};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-rm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        store::prepare(&path).unwrap();
        Self(path)
    }

    fn load(&self, names: &[&str], layers: &[&[u8]]) -> String {
        load::load(&self.0, &archive(names, layers)[..], None).unwrap()[0]
            .id
            .clone()
    }

    fn names(&self) -> Vec<String> {
        names(&self.0).unwrap().into_keys().collect()
    }

    fn trees(&self) -> usize {
        let images = entries(&self.0.join("images")).unwrap();
        let stack = |name: &std::ffi::OsString| layers::is_stack(Path::new(name));
        images.iter().filter(|name| !stack(name)).count()
    }

    fn blobs(&self) -> usize {
        entries(&self.0.join("blobs/sha256")).unwrap().len()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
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
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap()
}

fn archive(names: &[&str], layers: &[&[u8]]) -> Vec<u8> {
    let diffs: Vec<_> = layers.iter().map(|layer| digest::of(layer)).collect();
    archive_with(names, layers, &diffs)
}

/// `diffs` are the digests of the uncompressed layers, which `layers` may compress.
fn archive_with(names: &[&str], layers: &[&[u8]], diffs: &[String]) -> Vec<u8> {
    let diffs: Vec<_> = diffs.iter().map(|hex| format!("sha256:{hex}")).collect();
    let config = json!({
        "architecture": store::Platform::native().architecture, "os": "linux",
        "created": "2026-03-01T00:00:00Z",
        "config": {"Cmd": ["/bin/x"], "Labels": {"kind": "test"}},
        "rootfs": {"type": "layers", "diff_ids": diffs},
        "history": [{"created_by": "a"}, {"created_by": "b", "empty_layer": true}, {"created_by": "c"}]
    })
    .to_string();
    let files: Vec<_> = (0..layers.len()).map(|n| format!("{n}.tar")).collect();
    let manifest = json!([{"Config": "config.json", "RepoTags": names, "Layers": files}]);
    let manifest = manifest.to_string();
    let mut members = vec![
        ("config.json", config.as_bytes()),
        ("manifest.json", manifest.as_bytes()),
    ];
    members.extend(files.iter().map(String::as_str).zip(layers.iter().copied()));
    tar(&members)
}

#[test]
fn single_docker_archive_preserves_foreign_linux_cpu_only() {
    let store = Store::new("foreign");
    let layer = system();
    let arch = if image::ARCH == "amd64" {
        "arm64"
    } else {
        "amd64"
    };
    let manifest = br#"[{"Config":"cfg","RepoTags":["foreign:test"],"Layers":["layer"]}]"#;
    for os in ["linux", "windows"] {
        let config = json!({
            "os":os, "architecture":arch, "config":{},
            "rootfs":{"type":"layers","diff_ids":[format!("sha256:{}",digest::of(&layer))]}
        })
        .to_string();
        let bytes = tar(&[
            ("cfg", config.as_bytes()),
            ("manifest.json", manifest),
            ("layer", &layer),
        ]);
        let result = load::load(&store.0, &bytes[..], None);
        if os == "linux" {
            assert_eq!(result.unwrap()[0].id, digest::of(config.as_bytes()));
        } else {
            assert!(result.is_err());
        }
    }
}

fn system() -> Vec<u8> {
    tar(&[("etc/", b""), ("etc/a", b"1")])
}

fn change(data: &[u8]) -> Vec<u8> {
    tar(&[("opt/", b""), ("opt/b", data)])
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn compressed_layers_are_checked_new_or_stored() {
    let store = Store::new("compressed");
    let (base, other) = (system(), change(b"2"));
    let diffs = [digest::of(&base), digest::of(&other)];
    let good = |name| {
        let archive = archive_with(&[name], &[&gzip(&base), &gzip(&other)], &diffs);
        load::load(&store.0, &archive[..], None).unwrap()[0]
            .id
            .clone()
    };
    assert_eq!(good("good:1"), good("again:1"));
    // The second layer claims to be `other`, which is stored, but is not.
    let lie = archive_with(&["lie:1"], &[&gzip(&base), &gzip(&change(b"3"))], &diffs);
    let error = load::load(&store.0, &lie[..], None).unwrap_err();
    assert!(format!("{error:#}").contains("does not match"), "{error:#}");
    // The same lie about a layer that is new.
    let diffs = [digest::of(&base), digest::of(&change(b"4"))];
    let lie = archive_with(&["new:1"], &[&gzip(&base), &gzip(&change(b"5"))], &diffs);
    let error = load::load(&store.0, &lie[..], None).unwrap_err();
    assert!(format!("{error:#}").contains("does not match"), "{error:#}");
    assert!(!store
        .names()
        .iter()
        .any(|name| name.contains("lie") || name.contains("new")));
}

#[test]
fn shared_layers_stay_until_the_last_image_goes() {
    let store = Store::new("shared");
    let system = system();
    let first = store.load(&["one:1"], &[&system, &change(b"first")]);
    store.load(&["two:1"], &[&system, &change(b"second")]);
    assert_eq!((store.trees(), store.blobs()), (3, 7));

    let removed = remove(&store.0, "one:1", false, &[]).unwrap();
    assert_eq!(removed.untagged, ["one:1"]);
    assert_eq!(removed.deleted[0], first);
    assert_eq!(removed.deleted[1..], [digest::of(&change(b"first"))]);
    assert!(removed.space > 0);
    assert_eq!((store.trees(), store.blobs()), (2, 4));
    assert!(image::resolve(&store.0, "two:1").is_ok());

    remove(&store.0, "two:1", false, &[]).unwrap();
    assert_eq!((store.trees(), store.blobs()), (0, 0));
    for directory in [
        "images", "owners", "layers", "diffs", "holds", "sizes", TRASH,
    ] {
        assert!(
            entries(&store.0.join(directory)).unwrap().is_empty(),
            "{directory}"
        );
    }
    let error = remove(&store.0, "two:1", false, &[]).unwrap_err();
    assert!(error.is::<crate::registry::client::NotFound>(), "{error:#}");
    // Nothing of the removal is in the way of another start.
    store.load(&["one:1"], &[&system, &change(b"first")]);
    assert_eq!(store.trees(), 2);
}

#[test]
fn names_and_ids_follow_docker() {
    let store = Store::new("names");
    let id = store.load(&["a/one:1", "two:1"], &[&system()]);
    let removed = remove(&store.0, "two:1", false, &[]).unwrap();
    assert_eq!((removed.untagged.len(), removed.deleted.len()), (1, 0));
    store.load(&["two:1"], &[&system()]);
    let error = remove(&store.0, &id[..12], false, &[]).unwrap_err();
    assert!(error.is::<Conflict>() && error.to_string().contains("multiple repositories"));
    let removed = remove(&store.0, &format!("sha256:{id}"), true, &[]).unwrap();
    assert_eq!(removed.untagged, ["a/one:1", "two:1"]);
    assert_eq!((store.names().len(), store.trees()), (0, 0));
}

#[test]
fn images_in_use_keep_their_files() {
    let store = Store::new("used");
    let id = store.load(&["one:1"], &[&system(), &change(b"x")]);
    let container = image::resolve(&store.0, "one:1").unwrap().root;
    let error = remove(&store.0, "one:1", false, &[]).unwrap_err();
    assert!(error.is::<Conflict>(), "{error:#}");

    let user = |running| User {
        container: "0123456789abcdef".into(),
        image: id.clone(),
        running,
    };
    let error = remove(&store.0, "one:1", true, &[user(true)]).unwrap_err();
    assert!(error.to_string().contains("running container 0123456789ab"));
    assert_eq!(
        prune(&store.0, Some(&|_| Ok(true))).unwrap(),
        Removed::default()
    );
    assert_eq!(store.names(), ["one:1"]);

    let removed = remove(&store.0, "one:1", true, &[user(false)]).unwrap();
    assert_eq!(removed.untagged, ["one:1"]);
    assert_eq!(store.trees(), 2);
    assert!(container.exists());
    let copy = container.clone();
    drop(container);
    prune(&store.0, None).unwrap();
    assert_eq!(store.trees(), 2);
    drop(copy);
    assert_eq!(prune(&store.0, None).unwrap().deleted.len(), 2);
    assert_eq!(store.trees(), 0);
}

#[test]
fn prune_frees_only_what_nobody_needs() {
    let store = Store::new("prune");
    store.load(&["one:1"], &[&system(), &change(b"x")]);
    let partial = store.0.join("blobs/partial/abc");
    fs::write(&partial, "half").unwrap();
    let old = store.0.join(TRASH).join("old/below");
    fs::create_dir_all(&old).unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o0)).unwrap();
    prune(&store.0, None).unwrap();
    assert!(!partial.exists() && !old.exists());
    assert_eq!((store.names().len(), store.trees()), (1, 2));

    // A build cache keeps its layers without an image.
    let root = image::resolve(&store.0, "one:1").unwrap().root;
    let bottom = layers::of_root(&root).unwrap().remove(0);
    drop(root);
    layers::pin(&store.0, "cache", &[bottom]).unwrap();
    let wrong = |document: &Value| Ok(document["config"]["Labels"]["kind"] == "other");
    assert!(prune(&store.0, Some(&wrong)).unwrap().untagged.is_empty());
    let right = |document: &Value| Ok(document["config"]["Labels"]["kind"] == "test");
    assert_eq!(prune(&store.0, Some(&right)).unwrap().untagged, ["one:1"]);
    assert_eq!(store.trees(), 1);
    layers::unpin(&store.0, "cache").unwrap();
    prune(&store.0, None).unwrap();
    assert_eq!(store.trees(), 0);
}

#[test]
fn running_writers_and_damaged_names_stop_a_prune() {
    let store = Store::new("busy");
    store.load(&["one:1"], &[&system()]);
    let work = store::work(&store.0, &store.0).unwrap();
    assert!(prune(&store.0, None).unwrap_err().is::<Conflict>());
    // A name can go at once. Its files follow later.
    remove(&store.0, "one:1", false, &[]).unwrap();
    assert_eq!((store.names().len(), store.trees()), (0, 1));
    drop(work);
    store.load(&["two:1"], &[&change(b"x")]);
    fs::write(store.0.join("tags/bad"), "{").unwrap();
    assert!(prune(&store.0, None).is_err());
    assert_eq!(store.trees(), 2);
}

#[test]
fn saved_images_are_the_same_elsewhere() {
    let (store, other) = (Store::new("save"), Store::new("save-to"));
    let id = store.load(&["team/one:1", "two"], &[&system(), &change(b"x")]);
    let images = save::select(&store.0, &["team/one".into(), id[..12].into()]).unwrap();
    assert_eq!(
        (images.len(), images[0].1.clone()),
        (1, vec!["team/one:1".to_owned()])
    );
    let mut archive = Vec::new();
    save::save(&store.0, &images, &mut archive).unwrap();
    let loaded = load::load(&other.0, &archive[..], None).unwrap();
    assert_eq!(
        (loaded[0].id.as_str(), &loaded[0].names[..]),
        (&id[..], &["team/one:1".to_owned()][..])
    );
    let manifest = |store: &Store| {
        let image = image::resolve(&store.0, "team/one:1").unwrap();
        image.manifest().unwrap().to_owned()
    };
    assert_eq!(manifest(&store), manifest(&other));
    // Into a file the layers move inside the kernel; the bytes are the same.
    let path = store.0.join("saved.tar");
    let file = std::fs::File::create(&path).unwrap();
    save::save(&store.0, &images, std::io::BufWriter::new(file)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), archive);
    let entries: Vec<_> = tar::Archive::new(&archive[..])
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().display().to_string())
        .collect();
    assert!(entries.contains(&"index.json".to_owned()), "{entries:?}");
    let unknown = save::select(&store.0, &["three".into()]);
    assert!(unknown
        .unwrap_err()
        .is::<crate::registry::client::NotFound>());
}

#[test]
fn history_and_usage_know_layers() {
    let store = Store::new("usage");
    let big = vec![7; 100_000];
    let id = store.load(&["one:1"], &[&system(), &change(&big)]);
    store.load(&["two:1"], &[&system(), &change(b"x")]);
    let steps = usage::history(&store.0, "one:1").unwrap();
    let made: Vec<_> = steps
        .iter()
        .map(|step| step["CreatedBy"].as_str().unwrap())
        .collect();
    assert_eq!(made, ["c", "b", "a"]);
    assert_eq!(steps[0]["Id"], format!("sha256:{id}"));
    assert_eq!(
        (&steps[0]["Tags"], &steps[1]["Size"]),
        (&json!(["one:1"]), &json!(0))
    );
    assert!(steps[0]["Size"].as_u64().unwrap() >= 100_000);
    let (total, images) = usage::images(&store.0, &[(id.clone(), 2)].into()).unwrap();
    let one = images
        .iter()
        .find(|image| image["Id"] == format!("sha256:{id}"))
        .unwrap();
    assert_eq!(
        (&one["Containers"], &one["Created"]),
        (&json!(2), &json!(1_772_323_200))
    );
    let sum = |key: &str| {
        images
            .iter()
            .map(|image| image[key].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(sum("Size") - sum("SharedSize") / 2, total);
}
