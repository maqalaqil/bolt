//! Containers on images with several layers. Uses the Alpine fixture.
use flate2::read::MultiGzDecoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-layers-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn load(&self, name: &str, config: serde_json::Value, layers: &[Vec<u8>]) {
        let path = self.0.join("image.tar");
        archive(&path, name, config, layers);
        self.ok(&["load", "-i", path.to_str().unwrap()]);
    }
}

impl Store {
    /// The only layer list in the store.
    fn list(&self) -> PathBuf {
        let mut lists = fs::read_dir(self.0.join("store/images"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "stack"));
        let list = lists.next().expect("a layer list");
        assert!(lists.next().is_none(), "several layer lists");
        list
    }

    /// Wait until a detached process has linked the layers into one tree.
    fn flat(&self) -> PathBuf {
        let list = self.list();
        for _ in 0..300 {
            let text = fs::read_to_string(&list).unwrap();
            if let Some(key) = text.lines().next().unwrap().strip_prefix("view ") {
                let tree = self.0.join("store/images").join(key);
                assert!(tree.join("proc").is_dir());
                return tree;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let log = fs::read_to_string(self.0.join("store/run/views.log"));
        panic!("no flat tree for {list:?}: {log:?}");
    }

    /// Make containers mount the layers again.
    fn layered(&self) {
        let list = self.list();
        let text = fs::read_to_string(&list).unwrap();
        let rest: String = text
            .lines()
            .filter(|l| !l.starts_with("view "))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(&list, rest).unwrap();
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let path = self.0.to_str().unwrap().to_owned();
        self.output(&["unshare", "rm", "-rf", &path]);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn alpine() -> Vec<u8> {
    let bytes = fs::read(env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS")).unwrap();
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return bytes;
    }
    let mut tar = Vec::new();
    MultiGzDecoder::new(&bytes[..])
        .read_to_end(&mut tar)
        .unwrap();
    tar
}

/// Entries are a name, a mode, an owner and content. A name with a slash at
/// its end is a directory.
fn layer(entries: &[(&str, u32, u64, &str)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, mode, owner, data) in entries {
        let mut header = tar::Header::new_gnu();
        if name.ends_with('/') {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_mode(*mode);
        header.set_uid(*owner);
        header.set_gid(*owner);
        header.set_size(data.len() as u64);
        header.set_mtime(1);
        tar.append_data(&mut header, name, data.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap()
}

fn archive(path: &Path, name: &str, config: serde_json::Value, layers: &[Vec<u8>]) {
    let digests: Vec<_> = layers
        .iter()
        .map(|data| format!("sha256:{:x}", Sha256::digest(data)))
        .collect();
    let arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    };
    let config = json!({
        "architecture": arch, "os": "linux", "config": config,
        "rootfs": {"type": "layers", "diff_ids": digests}
    });
    let names: Vec<_> = (0..layers.len()).map(|n| format!("{n}.tar")).collect();
    let manifest = json!([{"Config": "config.json", "RepoTags": [name], "Layers": names}]);
    let mut files = vec![
        (
            "manifest.json".to_owned(),
            manifest.to_string().into_bytes(),
        ),
        ("config.json".to_owned(), config.to_string().into_bytes()),
    ];
    files.extend(names.into_iter().zip(layers.iter().cloned()));
    let mut tar = tar::Builder::new(fs::File::create(path).unwrap());
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        tar.append_data(&mut header, name, &data[..]).unwrap();
    }
    tar.finish().unwrap();
}

fn changes() -> Vec<Vec<u8>> {
    vec![
        alpine(),
        layer(&[
            ("etc/", 0o755, 0, ""),
            ("etc/motd", 0o600, 0, "second"),
            ("data/", 0o750, 0, ""),
            ("data/old", 0o644, 0, "x"),
            ("data/gone", 0o644, 0, "x"),
            ("full/", 0o755, 0, ""),
            ("full/below", 0o644, 0, "x"),
            ("kind", 0o644, 0, "a file"),
        ]),
        layer(&[
            ("etc/", 0o755, 0, ""),
            ("etc/motd", 0o640, 0, "third"),
            ("etc/.wh.issue", 0o644, 0, ""),
            ("data/", 0o755, 0, ""),
            ("data/.wh.gone", 0o644, 0, ""),
            ("full/", 0o755, 0, ""),
            ("full/.wh..wh..opq", 0o644, 0, ""),
            ("full/above", 0o644, 0, "y"),
            (".wh.kind", 0o644, 0, ""),
            ("kind/", 0o755, 0, ""),
        ]),
    ]
}

const CHECK: &str = r#"set -e
    test "$(cat /etc/motd)" = third
    test "$(stat -c %a /etc/motd) $(stat -c %a /data)" = "640 755"
    test ! -e /etc/issue
    test "$(ls /data)" = old
    test "$(ls /full)" = above
    test -d /kind
    ls -a / | { ! grep -F .wh; }
    test -d /proc/self/fd"#;

/// Several lines with WORKDIR give the same empty layer several times.
#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn images_can_repeat_layers() {
    let store = Store::new("repeated");
    let empty = layer(&[]);
    let one = layer(&[("data/", 0o755, 0, ""), ("data/a", 0o644, 0, "one")]);
    let two = layer(&[
        ("data/", 0o755, 0, ""),
        ("data/a", 0o644, 0, "two"),
        ("data/b", 0o644, 0, "b"),
    ]);
    let layers = [alpine(), one.clone(), empty.clone(), two, empty, one];
    store.load("repeated", json!({}), &layers);
    let script = "cat /data/a /data/b && echo c > /data/c && cat /data/c";
    let shown = store.ok(&["run", "--rm", "repeated", "/bin/sh", "-c", script]);
    assert_eq!(shown, "onebc\n");
    let args = ["run", "--rm", "--read-only", "repeated", "/bin/ls", "/data"];
    assert_eq!(store.ok(&args), "a\nb\n");
    let details: serde_json::Value =
        serde_json::from_str(&store.ok(&["image", "inspect", "repeated"])).unwrap();
    let listed = details["RootFS"]["Layers"].as_array().unwrap();
    assert_eq!(listed.len(), layers.len());
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn containers_see_all_layers_as_one_tree() {
    let store = Store::new("tree");
    store.load("app:1", json!({}), &changes());
    let stacks = fs::read_dir(store.0.join("store/images"))
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_str().unwrap().ends_with(".stack")
        });
    assert_eq!(stacks.count(), 1);
    // The same with the layers and with their flat tree.
    store.flat();
    for flat in [true, false] {
        for options in [&[][..], &["--read-only"], &["--network", "none"]] {
            store.ok(&[&["run"], options, &["app:1", "sh", "-c", CHECK]].concat());
        }
        if flat {
            store.layered();
        }
    }
    // Every container starts from the image again.
    store.ok(&[
        "run",
        "app:1",
        "sh",
        "-c",
        "rm -r /data /etc/motd; echo > /kind/x",
    ]);
    store.ok(&["run", "app:1", "sh", "-c", CHECK]);
    assert_eq!(store.ok(&["run", "app:1", "ls", "/kind"]), "");
    // Copies and tags of a layered image work like the image.
    store.ok(&["tag", "app:1", "copy"]);
    store.ok(&["clone", "app:1", "clone"]);
    for name in ["copy", "clone"] {
        store.ok(&["run", name, "sh", "-c", CHECK]);
    }
    let script = "echo fourth > /etc/motd";
    store.ok(&["snapshot", "app:1", "changed", "/bin/sh", "-c", script]);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn a_new_volume_starts_with_the_files_of_all_layers() {
    let store = Store::new("volume");
    let mut layers = changes();
    layers.push(layer(&[
        ("data/", 0o755, 0, ""),
        ("data/new", 0o640, 0, "z"),
    ]));
    store.load("app:1", json!({}), &layers);
    for (volume, target, files) in [
        ("data", "/data", "new\nold\n"),
        ("full", "/full", "above\n"),
    ] {
        store.ok(&["volume", "create", volume]);
        let mount = format!("{volume}:{target}");
        store.ok(&["run", "-v", &mount, "app:1", "true"]);
        // Seen from elsewhere, it holds the files and no marks of removed ones.
        let mount = format!("{volume}:/mnt");
        assert_eq!(
            store.ok(&["run", "-v", &mount, "app:1", "ls", "-A", "/mnt"]),
            files
        );
    }
    let script = "stat -c %a /mnt/new; cat /mnt/old /mnt/new";
    assert_eq!(
        store.ok(&["run", "-v", "data:/mnt", "app:1", "sh", "-c", script]),
        "640\nxz"
    );
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn users_from_an_upper_layer_start_the_program() {
    let store = Store::new("user");
    let accounts = "root:x:0:0:root:/root:/bin/sh\napp:x:0:0:app:/home/app:/bin/sh\n";
    store.load(
        "app:1",
        json!({"User": "app", "Cmd": ["sh", "-c", "echo $HOME"]}),
        &[
            alpine(),
            layer(&[
                ("etc/", 0o755, 0, ""),
                ("etc/passwd", 0o644, 0, accounts),
                ("home/", 0o755, 0, ""),
                ("home/app/", 0o755, 0, ""),
            ]),
        ],
    );
    assert_eq!(
        store
            .ok(&["image", "check", "app:1"])
            .matches("unsupported_user")
            .count(),
        0
    );
    assert_eq!(store.ok(&["run", "app:1"]), "/home/app\n");
}

#[test]
#[ignore = "requires Linux namespaces, delegated IDs and BOLT_TEST_USERMAP"]
fn owners_of_every_layer_are_restored() {
    if env::var_os("BOLT_TEST_USERMAP").is_none() {
        return;
    }
    let store = Store::new("owners");
    store.load(
        "app:1",
        json!({}),
        &[
            alpine(),
            layer(&[("data/", 0o750, 33, ""), ("data/file", 0o4755, 33, "x")]),
            layer(&[("data/", 0o700, 44, ""), ("data/new", 0o644, 55, "x")]),
        ],
    );
    let script = "stat -c '%u:%g %a' /data /data/file /data/new";
    store.flat();
    for flat in [true, false] {
        assert_eq!(
            store.ok(&["run", "app:1", "sh", "-c", script]),
            "44:44 700\n33:33 4755\n55:55 644\n"
        );
        if flat {
            store.layered();
        }
    }
}

const GRYPE: &str = r#"#!/bin/sh
[ "$1" = --version ] && exit 0
cd "${1#oci-dir:}/blobs/sha256"
for blob in *; do
    [ "$(sha256sum < "$blob" | cut -d' ' -f1)" = "$blob" ] || echo "bad digest"
    tar tf "$blob" 2>/dev/null | grep -E '^(etc/motd|etc/.wh.issue|full/.wh..wh..opq)$'
done | LC_ALL=C sort
grep -l '"layers"' * | xargs grep -o '"size"' | wc -l
"#;

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn a_scan_receives_every_layer_with_its_removals() {
    let store = Store::new("scan");
    store.load("app:1", json!({}), &changes());
    let bin = store.0.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("grype"), GRYPE).unwrap();
    fs::set_permissions(
        bin.join("grype"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    // The same with the flat tree that starts use, and without it.
    store.flat();
    for flat in [true, false] {
        let output = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", store.0.join("store"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .args(["scan", "app:1"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        // Three layers and the configuration have a size in the manifest.
        let expected = "etc/.wh.issue\netc/motd\netc/motd\netc/motd\nfull/.wh..wh..opq\n4\n";
        assert_eq!(text, expected, "flat tree: {flat}");
        if flat {
            store.layered();
        }
    }
}

/// A build reads images whose layers repeat, as a base and as a source.
#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn builds_use_images_that_repeat_layers() {
    let store = Store::new("build");
    let empty = layer(&[]);
    let one = layer(&[("data/", 0o755, 0, ""), ("data/a", 0o644, 0, "one")]);
    let layers = [alpine(), one.clone(), empty.clone(), empty, one];
    store.load("repeated", json!({}), &layers);
    // Builds read the layers, also once starts use the flat tree.
    store.flat();
    let context = store.0.join("ctx");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM repeated AS base\nRUN cat /data/a > /seen\n\
         FROM repeated\nCOPY --from=repeated /data /copied\nCOPY --from=base /seen /seen\n",
    )
    .unwrap();
    let context = context.to_str().unwrap();
    store.ok(&["build", "--builder", "native", "-t", "built", context]);
    let shown = store.ok(&["run", "--rm", "built", "/bin/cat", "/copied/a", "/seen"]);
    assert_eq!(shown, "oneone");
    let details: serde_json::Value =
        serde_json::from_str(&store.ok(&["image", "inspect", "built"])).unwrap();
    let listed = details["RootFS"]["Layers"].as_array().unwrap();
    assert_eq!(listed.len(), layers.len() + 2);
    // The store keeps the same layers, not the base's flat tree as one.
    let root = details["BoltRootFSDigest"].as_str().unwrap();
    let list = store
        .0
        .join("store/images")
        .join(format!("{}.stack", &root[7..]));
    let text = fs::read_to_string(list).unwrap();
    let stored = text.lines().filter(|line| !line.starts_with("view "));
    assert_eq!(stored.count(), layers.len() + 2);
}
