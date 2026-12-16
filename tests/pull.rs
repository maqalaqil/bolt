//! Pulls from a small registry on loopback. No namespaces, no internet.
use serde_json::json;
use std::{fs, io::Write, process::Stdio};

#[path = "common/registry.rs"]
mod registry;
use registry::{gzip, noise, sha, tar, Registry, Server, Store, ARCH};

#[test]
fn pull_stores_layers_settings_and_digests_once() {
    let (store, registry) = (Store::new(), Registry::new());
    let empty = tar(&[]);
    let id = registry.image(
        "team/app",
        "v1",
        &[
            tar(&[("bin/hello", b"one"), ("etc/old", b"x")]),
            // One layer may appear several times.
            empty.clone(),
            tar(&[("bin/hello", b"two"), ("etc/.wh.old", b"")]),
            empty,
        ],
    );
    let name = format!("{}/team/app:v1", registry.host);
    assert_eq!(store.ok(&["pull", &name]), format!("{name} {id}\n"));
    let root = store.root(&name);
    assert_eq!(fs::read(root.join("bin/hello")).unwrap(), b"two");
    assert!(!root.join("etc/old").exists());
    let details = store.inspect(&name);
    assert_eq!(details["Id"], id);
    assert_eq!(details["Config"]["Cmd"], json!(["/bin/hello"]));
    assert_eq!(details["RootFS"]["Layers"].as_array().unwrap().len(), 4);
    let digest = details["RepoDigests"][0].as_str().unwrap().to_owned();
    assert!(digest.starts_with(&format!("{}/team/app@sha256:", registry.host)));

    // A repeated pull asks for nothing but the tag.
    registry.log();
    assert_eq!(store.ok(&["pull", &name]), format!("{name} {id}\n"));
    assert_eq!(registry.log().len(), 1);
    // A second name downloads no layer, and a digest works as a name.
    assert_eq!(store.ok(&["pull", &name, "local"]), format!("local {id}\n"));
    store.ok(&["pull", &digest]);
    assert!(registry.log().iter().all(|line| !line.contains("/blobs/")));
    assert_eq!(store.inspect(&digest)["Id"], id);
    let left = fs::read_dir(store.0.join("store/blobs/partial")).unwrap();
    assert_eq!(left.count(), 0);
}

#[test]
fn images_share_layers_and_download_them_once() {
    let (store, registry) = (Store::new(), Registry::new());
    let system = tar(&[("system", &noise(100_000))]);
    registry.image("app", "1", &[system.clone(), tar(&[("app", b"1")])]);
    registry.image("app", "2", &[system.clone(), tar(&[("app", b"2")])]);
    registry.image("system", "1", &[system]);
    let name = |image: &str| format!("{}/{image}", registry.host);
    store.ok(&["pull", &name("app:1"), "one"]);
    registry.log();
    store.ok(&["pull", &name("app:2"), "two"]);
    let blobs = |log: Vec<String>| log.iter().filter(|l| l.contains("/blobs/")).count();
    // The configuration and the new layer.
    assert_eq!(blobs(registry.log()), 2);
    let (one, two) = (store.layers("one"), store.layers("two"));
    assert_eq!((one.len(), two.len()), (2, 2));
    assert_eq!(one[1], two[1]);
    assert_eq!(fs::read(one[0].join("app")).unwrap(), b"1");
    assert_eq!(fs::read(two[0].join("app")).unwrap(), b"2");
    // An image with only the shared layer uses the same tree.
    store.ok(&["pull", &name("system:1"), "system"]);
    assert_eq!(store.root("system"), one[1]);
}

#[test]
fn a_layer_damaged_on_disk_is_downloaded_again() {
    let (store, registry) = (Store::new(), Registry::new());
    let id = registry.image("app", "1", &[tar(&[("data", &noise(50_000))])]);
    let name = format!("{}/app:1", registry.host);
    store.ok(&["pull", &name]);
    let root = store.root(&name);
    for (short, position) in [(false, 20_000), (true, 100)] {
        // Force a new extraction from the stored layer.
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(store.0.join("store/tags")).unwrap();
        let blob = fs::read_dir(store.0.join("store/blobs/sha256"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.metadata().unwrap().len() > 40_000)
            .unwrap();
        let mut data = fs::read(&blob).unwrap();
        data[position] ^= 1;
        if short {
            data.truncate(45_000);
        }
        fs::write(&blob, data).unwrap();
        store.fails(&["pull", &name]);
        assert_eq!(store.ok(&["pull", &name]), format!("{name} {id}\n"));
        assert_eq!(fs::read(root.join("data")).unwrap(), noise(50_000));
    }
}

#[test]
fn interrupted_layers_resume_and_damaged_ones_are_refused() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("big", "1", &[tar(&[("data", &noise(900_000))])]);
    registry.content.lock().unwrap().cut = Some(300_000);
    let name = format!("{}/big:1", registry.host);
    store.ok(&["pull", &name, "big"]);
    let root = store.root("big");
    assert_eq!(fs::read(root.join("data")).unwrap(), noise(900_000));
    let ranges: Vec<_> = registry
        .log()
        .into_iter()
        .filter(|line| line.contains("bytes=300000-"))
        .collect();
    assert_eq!(ranges.len(), 1, "{ranges:?}");

    // Change a layer behind its digest. The old image must stay.
    let before = store.ok(&["images"]);
    registry.image("big", "1", &[tar(&[("data", &noise(500_000))])]);
    for (path, (_, data)) in &mut registry.content.lock().unwrap().paths {
        if path.contains("/blobs/") && data.len() > 100_000 {
            data[70_000] ^= 1;
        }
    }
    let error = store.fails(&["pull", &name, "big"]);
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(store.ok(&["images"]), before);
    assert_eq!(
        fs::read_dir(store.0.join("store/images")).unwrap().count(),
        1
    );
}

#[test]
fn credentials_come_from_the_docker_configuration() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("private", "1", &[tar(&[("a", b"b")])]);
    registry.content.lock().unwrap().password = Some("secret");
    let name = format!("{}/private:1", registry.host);
    let error = store.fails(&["pull", &name, "p"]);
    assert!(error.contains("authentication required"), "{error}");

    let docker = store.0.join("home/.docker");
    fs::create_dir(&docker).unwrap();
    let write = |auth: &str| {
        let config = json!({"auths": {registry.host.clone(): {"auth": auth}}});
        fs::write(docker.join("config.json"), config.to_string()).unwrap();
    };
    write("bWU6d3Jvbmc=");
    let error = store.fails(&["pull", &name, "p"]);
    assert!(error.contains("incorrect username or password"), "{error}");
    assert!(
        !error.contains("wrong") && !error.contains("bWU6"),
        "{error}"
    );
    write("bWU6c2VjcmV0");
    store.ok(&["pull", &name, "p"]);

    // A helper replaces the file's entry. Its secret arrives on a pipe.
    fs::remove_dir_all(store.0.join("store")).unwrap();
    let helper = store.0.join("docker-credential-test");
    fs::write(
        &helper,
        "#!/bin/sh\nread host\necho \"$1 $host\" > \"$0.log\"\necho '{\"Username\":\"me\",\"Secret\":\"secret\"}'\n",
    )
    .unwrap();
    fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let config = json!({"credHelpers": {registry.host.clone(): "test"}});
    fs::write(docker.join("config.json"), config.to_string()).unwrap();
    let path = format!("{}:{}", store.0.display(), std::env::var("PATH").unwrap());
    let out = store
        .command(&["pull", &name, "p"])
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let log = fs::read_to_string(store.0.join("docker-credential-test.log")).unwrap();
    assert_eq!(log, format!("get {}\n", registry.host));
}

#[test]
fn a_redirect_target_cannot_ask_for_credentials() {
    let registry = Registry::new();
    let other = Registry::new();
    registry.image("team/app", "1", &[tar(&[("a", b"a")])]);
    registry.content.lock().unwrap().password = Some("secret");
    registry.content.lock().unwrap().elsewhere = Some(other.host.clone());
    other.content.lock().unwrap().password = Some("secret");
    let store = Store::new();
    let config = json!({"auths": {&registry.host: {"auth": "bWU6c2VjcmV0"}}});
    let docker = store.0.join("home/.docker");
    fs::create_dir(&docker).unwrap();
    fs::write(docker.join("config.json"), config.to_string()).unwrap();
    store.fails(&["pull", &format!("{}/team/app:1", registry.host), "app"]);
    let asked = other.log();
    assert!(asked.iter().any(|l| l.contains("/blobs/")), "{asked:?}");
    assert!(!asked.iter().any(|l| l.contains("/token")), "{asked:?}");
}

#[test]
fn missing_images_platforms_and_options_have_clear_errors() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("app", "1", &[tar(&[("a", b"b")])]);
    let name = format!("{}/app:1", registry.host);
    for (args, message) in [
        (
            &["pull", &format!("{}/app:2", registry.host)][..],
            "not found",
        ),
        (
            &["pull", "--platform", "linux/riscv64", &name],
            "no matching manifest for linux/riscv64",
        ),
        (
            &["pull", "--platform", "plan9", &name],
            "unsupported platform",
        ),
        (&["pull", "--quick", &name], "usage"),
        (
            &["pull", "https://example.invalid/app"],
            "registry reference",
        ),
        (&["pull", "example.invalid/app"], "example.invalid"),
        (
            &["run", "--pull", "never", &name],
            "cannot read local image",
        ),
        (&["run", "--pull", "sometimes", &name], "--pull"),
    ] {
        let error = store.fails(args);
        assert!(error.contains(message), "{args:?}: {error}");
    }
    assert_eq!(store.ok(&["images"]), "");
}

fn archive(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let files: Vec<_> = files
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    tar(&files)
}

#[test]
fn load_accepts_docker_and_oci_archives_on_standard_input() {
    let store = Store::new();
    let (base, top) = (tar(&[("a", b"1"), ("b", b"1")]), tar(&[("b", b"2")]));
    let config = json!({
        "architecture": ARCH, "os": "linux", "config": {},
        "rootfs": {"diff_ids": [sha(&base), sha(&top)]}
    })
    .to_string()
    .into_bytes();
    let blob = |data: &[u8]| format!("blobs/{}", sha(data).replace(':', "/"));
    let docker = archive(&[
        ("base/layer.tar".into(), base.clone()),
        ("top/layer.tar".into(), top.clone()),
        ("config.json".into(), config.clone()),
        (
            "manifest.json".into(),
            json!([{"Config": "config.json", "RepoTags": ["app:1", "docker.io/library/app:2"],
                    "Layers": ["base/layer.tar", "top/layer.tar"]}])
            .to_string()
            .into_bytes(),
        ),
    ]);
    let packed = gzip(&top);
    let describe = |data: &[u8]| json!({"digest": sha(data), "size": data.len()});
    let manifest = json!({
        "schemaVersion": 2, "config": describe(&config),
        "layers": [describe(&base), describe(&packed)]
    })
    .to_string()
    .into_bytes();
    let mut entry = describe(&manifest);
    entry["annotations"] = json!({"io.containerd.image.name": "docker.io/team/oci:1"});
    let index = json!({"schemaVersion": 2, "manifests": [entry]});
    let oci = archive(&[
        ("index.json".into(), index.to_string().into_bytes()),
        (blob(&base), base.clone()),
        (blob(&packed), packed.clone()),
        (blob(&config), config.clone()),
        (blob(&manifest), manifest.clone()),
    ]);
    let load = |data: &[u8]| {
        let mut child = store
            .command(&["load"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(data);
        child.wait_with_output().unwrap()
    };
    let id = sha(&config);
    let out = load(&gzip(&docker));
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("app:1 {id}\napp:2 {id}\n")
    );
    let layers = store.layers("app:1");
    assert_eq!(layers.len(), 2);
    assert_eq!(fs::read(layers[0].join("b")).unwrap(), b"2");
    assert_eq!(fs::read(layers[1].join("b")).unwrap(), b"1");
    let out = load(&oci);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(store.inspect("team/oci:1")["Id"], id);
    assert_eq!(store.layers("team/oci:1"), layers);
    let names = store.ok(&["images"]);

    // A damaged layer or an unrelated tar changes nothing.
    let mut damaged = docker.clone();
    // The block that holds the content of a file, not a tar header.
    let block = damaged
        .chunks(512)
        .position(|b| b.starts_with(b"1\0\0\0"))
        .unwrap();
    damaged[block * 512] = b'3';
    layers.iter().for_each(|l| fs::remove_dir_all(l).unwrap());
    for (data, message) in [
        (&damaged[..], "does not match"),
        (&base[..], "expected a docker save or OCI"),
        (&docker[..docker.len() / 2], "bolt: "),
    ] {
        let out = load(data);
        assert_eq!(out.status.code(), Some(125));
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains(message), "{error}");
    }
    assert_eq!(store.ok(&["images"]).lines().count(), names.lines().count());
}

#[test]
fn api_pulls_stream_progress_and_use_only_the_given_credentials() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("app", "1", &[tar(&[("a", b"b")])]);
    registry.content.lock().unwrap().password = Some("secret");
    let server = Server::new(&store);
    let url = format!(
        "/v1.44/images/create?fromImage={}%2Fapp&tag=1",
        registry.host
    );
    let reply = server.post(&url, "");
    assert!(reply.starts_with("HTTP/1.1 404 "), "{reply}");
    // {"username":"me","password":"secret"}
    let auth = "X-Registry-Auth: eyJ1c2VybmFtZSI6Im1lIiwicGFzc3dvcmQiOiJzZWNyZXQifQ==\r\n";
    let reply = server.post(&url, auth);
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    for part in [
        "Pull complete",
        "Digest: sha256:",
        "Status: Downloaded newer image",
    ] {
        assert!(reply.contains(part), "{part}: {reply}");
    }
    assert!(server
        .post(&url, auth)
        .contains("Status: Image is up to date"));
    assert!(server.2.ok(&["images"]).contains("/app:1 "));
    assert!(server
        .post("/images/create?fromSrc=-&repo=x", "")
        .starts_with("HTTP/1.1 400 "));
}
