use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-layers-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn layer(&self, fill: impl Fn(&Path)) -> Layer {
        let snapshot = Snapshot::create(&self.0, &[]).unwrap();
        fill(&snapshot.upper());
        snapshot.commit().unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fill(root: &Path) {
    fs::create_dir(root.join("d")).unwrap();
    fs::write(root.join("d/a"), "a").unwrap();
    fs::hard_link(root.join("d/a"), root.join("d/b")).unwrap();
    symlink("a", root.join("d/link")).unwrap();
    let long = format!("{}/{}", "x".repeat(90), "y".repeat(90));
    fs::create_dir(root.join("x".repeat(90))).unwrap();
    fs::write(root.join(&long), "long").unwrap();
    for (path, mode) in [
        ("d/a", 0o644),
        ("d", 0o755),
        (&long, 0o644),
        (&"x".repeat(90), 0o755),
    ] {
        // Another test may have changed the umask of this process.
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(5, 7);
        File::open(root.join(path))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    let path = CString::new(root.join("d/link").to_str().unwrap()).unwrap();
    let times = [libc::timespec {
        tv_sec: 5,
        tv_nsec: 0,
    }; 2];
    // SAFETY: a live path and both times.
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
}

#[test]
fn equal_trees_have_one_diff_id_and_unpack_again() {
    let store = Store::new("diff");
    let (a, b) = (store.layer(fill), store.layer(fill));
    assert_ne!(a.key(), b.key());
    let id = a.diff_id(&store.0).unwrap();
    assert_eq!(id, b.diff_id(&store.0).unwrap());
    let found = find(&store.0, &id).unwrap().unwrap();
    assert_eq!(found.diff_id(&store.0).unwrap(), id);
    let mut bytes = Vec::new();
    diff::write(&a.path(&store.0), &mut bytes).unwrap();
    assert_eq!(digest::of(&bytes), id);
    let names: Vec<String> = tar::Archive::new(&bytes[..])
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().display().to_string())
        .collect();
    assert_eq!(names[..4], ["d/", "d/a", "d/b", "d/link"]);
    assert_eq!(names[5], format!("{}/{}", "x".repeat(90), "y".repeat(90)));
    let out = store.0.join("out");
    tar::Archive::new(&bytes[..]).unpack(&out).unwrap();
    assert_eq!(fs::read_to_string(out.join("d/b")).unwrap(), "a");
    assert_eq!(fs::metadata(out.join("d/a")).unwrap().nlink(), 2);
}

#[test]
fn publishing_needs_matching_layers_and_names_them_last() {
    let store = Store::new("publish");
    let base = &store.0;
    let layers = [store.layer(fill), store.layer(|_| {})];
    let mut config = ImageConfig::new("arm64");
    config.value()["config"] = json!({"Cmd":["/x"]});
    config.layer(&layers[0].diff_id(base).unwrap(), json!({"created_by":"a"}));
    assert!(publish(base, &config.to_bytes(), &layers, &["t"]).is_err());
    assert!(!base.join("tags/t").exists());
    config.empty_layer(json!({"created_by":"b"}));
    config.layer(&layers[1].diff_id(base).unwrap(), json!({"created_by":"c"}));
    let id = publish(base, &config.to_bytes(), &layers, &["t", "u"]).unwrap();
    let image = super::super::resolve(base, "t").unwrap();
    assert_eq!(image.id(), id);
    assert_eq!(of_root(&image.root).unwrap(), layers);
    assert_eq!(image, super::super::resolve(base, "u").unwrap());
    assert!(image.defaults().is_some());
}

#[test]
fn abandoned_snapshots_are_removed_and_live_ones_stay() {
    let store = Store::new("snapshots");
    let first = Snapshot::create(&store.0, &[]).unwrap();
    fs::create_dir(store.0.join("snapshots/left-over")).unwrap();
    let second = Snapshot::create(&store.0, &[]).unwrap();
    assert!(first.upper().is_dir() && second.upper().is_dir());
    assert!(!store.0.join("snapshots/left-over").exists());
    let path = first.upper();
    drop(first);
    assert!(!path.exists());
}

#[test]
fn a_deleted_account_file_hides_the_one_below() {
    let store = Store::new("accounts");
    let read = |fill: &dyn Fn(&Path)| {
        let layer = store.layer(fill);
        let root = File::open(layer.path(&store.0)).unwrap();
        super::super::owners::account_file_in_layer(&root, c"etc/passwd").unwrap()
    };
    assert_eq!(read(&|_| ()), None);
    assert_eq!(
        read(&|root| fs::create_dir(root.join("etc")).unwrap()),
        None
    );
    let write = |root: &Path, text: &str| {
        fs::create_dir(root.join("etc")).unwrap();
        fs::write(root.join("etc/passwd"), text).unwrap();
    };
    assert_eq!(read(&|root| write(root, "x")), Some(b"x".to_vec()));
    assert_eq!(read(&|root| write(root, "")), Some(Vec::new()));
    let opaque = |root: &Path| {
        fs::create_dir(root.join("etc")).unwrap();
        let path = CString::new(root.join("etc").to_str().unwrap()).unwrap();
        // SAFETY: live strings and one readable byte.
        let result = unsafe {
            libc::setxattr(
                path.as_ptr(),
                c"user.overlay.opaque".as_ptr(),
                c"y".as_ptr().cast(),
                1,
                0,
            )
        };
        assert_eq!(result, 0);
    };
    assert_eq!(read(&opaque), Some(Vec::new()));
}

#[test]
fn only_plain_and_short_paths_go_into_mount_options() {
    let paths = |count: usize, name: &str| vec![PathBuf::from(name); count];
    let writable = Some((Path::new("launch"), "volatile"));
    assert_eq!(
        plain_options(&paths(2, "images/a"), writable).unwrap(),
        "lowerdir=images/a:images/a,upperdir=launch/upper,workdir=launch/work,volatile,userxattr"
    );
    for name in ["a:b", "a,b", "a\\b", "a b", "\u{e9}"] {
        assert_eq!(plain_options(&paths(1, name), None), None, "{name}");
    }
    let key = "images/".to_owned() + &"a".repeat(64);
    assert!(plain_options(&paths(50, &key), writable).is_some());
    for count in [56, 57, 500] {
        let options = plain_options(&paths(count, &key), writable);
        assert!(options.is_none_or(|text| text.len() < MAX_OPTIONS));
    }
    assert_eq!(plain_options(&paths(500, &key), writable), None);
}

#[test]
fn empty_and_repeated_layers_are_kept_but_not_mounted() {
    let store = Store::new("unmounted");
    let base = &store.0;
    let write = |name: &'static str| move |root: &Path| fs::write(root.join(name), name).unwrap();
    let (a, b) = (store.layer(write("a")), store.layer(write("b")));
    let empty = store.layer(|_| ());
    let closed = store.layer(|root| {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    });
    let check = |layers: &[&Layer], mounted: &[&Layer]| {
        let layers: Vec<_> = layers.iter().map(|l| (*l).clone()).collect();
        let root = stack(base, &layers).unwrap();
        assert_eq!(of_root(&root).unwrap(), layers);
        let paths: Vec<_> = mounted.iter().rev().map(|l| l.path(base)).collect();
        assert_eq!(lowers(&root).unwrap(), paths);
        assert_eq!(visible(base, &layers).unwrap(), paths);
    };
    check(&[&a, &b], &[&a, &b]);
    check(&[&a, &empty, &b, &empty], &[&a, &b]);
    // The upper one shows everything that the lower one would.
    check(&[&a, &b, &a], &[&b, &a]);
    // Its mode is the one of the merged root.
    check(&[&a, &closed], &[&a, &closed]);
    check(&[&a, &closed, &empty], &[&a, &closed, &empty]);
    check(&[&empty, &empty], &[&empty]);
}
