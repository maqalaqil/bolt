//! Pulls from a small registry on loopback. No namespaces, no internet.
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("bolt-pull-{}-{n}", std::process::id()));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .args(args)
            .env("BOLT_HOME", self.0.join("store"))
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("DOCKER_CONFIG")
            .env_remove("http_proxy")
            .env_remove("HTTP_PROXY");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        String::from_utf8(out.stderr).unwrap()
    }

    fn inspect(&self, name: &str) -> Value {
        serde_json::from_str(&self.ok(&["image", "inspect", name])).unwrap()
    }

    /// The directories of an image, top layer first.
    fn layers(&self, name: &str) -> Vec<PathBuf> {
        let details = self.inspect(name);
        let key = details["BoltRootFSDigest"].as_str().unwrap();
        let key = key.strip_prefix("sha256:").unwrap();
        let images = self.0.join("store/images");
        match fs::read_to_string(images.join(format!("{key}.stack"))) {
            Ok(keys) => keys
                .lines()
                .filter(|line| !line.starts_with("view "))
                .map(|key| images.join(&key[..64]))
                .collect(),
            Err(_) => vec![images.join(key)],
        }
    }

    /// The directory of an image that is one tree.
    fn root(&self, name: &str) -> PathBuf {
        let mut layers = self.layers(name);
        assert_eq!(layers.len(), 1);
        layers.remove(0)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha(data: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(data))
}

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_mtime(1);
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(data).unwrap();
    gzip.finish().unwrap()
}

#[derive(Default)]
struct Content {
    /// Manifests by tag and digest, blobs by digest.
    paths: HashMap<String, (String, Vec<u8>)>,
    log: Vec<String>,
    /// Require this password for user `me`, through a token.
    password: Option<&'static str>,
    /// Cut the first replies with a large blob after this many bytes.
    cut: Option<usize>,
    /// Send requests for blobs to this host.
    elsewhere: Option<String>,
    /// Refuse requests for paths with this text, so many times.
    refuse: Option<Refuse>,
}

struct Refuse {
    path: &'static str,
    times: usize,
    status: &'static str,
    headers: &'static str,
}

#[derive(Clone)]
struct Registry {
    host: String,
    content: Arc<Mutex<Content>>,
}

impl Registry {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = Self {
            host: listener.local_addr().unwrap().to_string(),
            content: Arc::default(),
        };
        let served = registry.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let registry = served.clone();
                thread::spawn(move || registry.serve(stream));
            }
        });
        registry
    }

    fn serve(&self, stream: TcpStream) -> Option<()> {
        let mut stream = BufReader::new(stream);
        loop {
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if stream.read_line(&mut head).ok()? == 0 {
                    return None;
                }
            }
            let reply = self.reply(&head);
            stream.get_mut().write_all(&reply.0).ok()?;
            if reply.1 {
                return None;
            }
        }
    }

    fn reply(&self, head: &str) -> (Vec<u8>, bool) {
        let mut content = self.content.lock().unwrap();
        let path = head.split(' ').nth(1).unwrap().to_owned();
        let field = |name: &str| {
            head.lines()
                .find_map(|l| l.strip_prefix(name))
                .map(str::to_owned)
        };
        content
            .log
            .push(format!("{path} {}", field("Range: ").unwrap_or_default()));
        let simple = |status: &str, extra: &str, body: &str| {
            let size = body.len();
            let text = format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {size}\r\n\r\n{body}");
            (text.into_bytes(), false)
        };
        if let Some(refuse) = content
            .refuse
            .as_mut()
            .filter(|r| r.times > 0 && path.contains(r.path))
        {
            refuse.times -= 1;
            let body = "{\"errors\":[{\"message\":\"Slow down.\"}]}";
            return simple(refuse.status, refuse.headers, body);
        }
        let auth = field("Authorization: ").unwrap_or_default();
        if let Some(password) = content.password {
            if path.starts_with("/token?") {
                // "me:secret" and "me:wrong" in base64.
                let sent = match auth.as_str() {
                    "Basic bWU6c2VjcmV0" => "secret",
                    _ => "",
                };
                return if sent == password {
                    simple("200 OK", "", "{\"token\":\"granted\"}")
                } else {
                    simple("401 Unauthorized", "", "{}")
                };
            }
            if auth != "Bearer granted" {
                let challenge = format!(
                    "WWW-Authenticate: Bearer realm=\"http://{}/token\",service=\"test\"\r\n",
                    self.host
                );
                return simple("401 Unauthorized", &challenge, "{}");
            }
        }
        if let Some(host) = content
            .elsewhere
            .as_ref()
            .filter(|_| path.contains("/blobs/"))
        {
            let target = format!("Location: http://{host}{path}\r\n");
            return simple("307 Temporary Redirect", &target, "");
        }
        let Some((kind, data)) = content.paths.get(&path).cloned() else {
            return simple(
                "404 Not Found",
                "",
                "{\"errors\":[{\"message\":\"unknown\"}]}",
            );
        };
        let from = field("Range: bytes=")
            .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
            .unwrap_or(0);
        let part = &data[from..];
        let status = if from > 0 {
            format!(
                "206 Partial Content\r\nContent-Range: bytes {from}-{}/{}",
                data.len() - 1,
                data.len()
            )
        } else {
            "200 OK".into()
        };
        let mut reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            part.len()
        )
        .into_bytes();
        match content.cut {
            Some(limit) if path.contains("/blobs/") && part.len() > limit => {
                content.cut = None;
                reply.extend_from_slice(&part[..limit]);
                (reply, true)
            }
            _ => {
                reply.extend_from_slice(part);
                (reply, false)
            }
        }
    }

    fn put(&self, path: String, kind: &str, data: &[u8]) {
        let mut content = self.content.lock().unwrap();
        content.paths.insert(path, (kind.into(), data.to_vec()));
    }

    fn blob(&self, repository: &str, data: &[u8]) -> Value {
        self.put(
            format!("/v2/{repository}/blobs/{}", sha(data)),
            "application/octet-stream",
            data,
        );
        json!({"digest": sha(data), "size": data.len()})
    }

    fn manifest(&self, repository: &str, tag: &str, document: &Value) -> Value {
        let bytes = document.to_string().into_bytes();
        let kind = document["mediaType"].as_str().unwrap();
        for reference in [tag, &sha(&bytes)] {
            let path = format!("/v2/{repository}/manifests/{reference}");
            self.put(path, kind, &bytes);
        }
        json!({"mediaType": kind, "digest": sha(&bytes), "size": bytes.len()})
    }

    /// Publish layers, each as uncompressed tar, below a two-platform index.
    fn image(&self, repository: &str, tag: &str, layers: &[Vec<u8>]) -> String {
        let config = json!({
            "architecture": ARCH, "os": "linux", "created": "2024-01-02T03:04:05Z",
            "config": {
                "Cmd": ["/bin/hello"], "Env": ["A=b"], "StopSignal": "SIGQUIT",
                "Volumes": {"/data": {}}, "ExposedPorts": {"80/tcp": {}},
                "Labels": {"tier": "web"},
                "Healthcheck": {"Test": ["CMD", "/bin/hello"], "Interval": 5_000_000_000u64}
            },
            "rootfs": {
                "type": "layers",
                "diff_ids": layers.iter().map(|l| sha(l)).collect::<Vec<_>>()
            }
        });
        let layers: Vec<_> = layers
            .iter()
            .map(|layer| self.blob(repository, &gzip(layer)))
            .collect();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": self.blob(repository, config.to_string().as_bytes()),
            "layers": layers,
        });
        let mut entry = self.manifest(repository, "native", &manifest);
        entry["platform"] = json!({"os": "linux", "architecture": ARCH});
        let other = json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": sha(b"missing"), "size": 7,
            "platform": {"os": "linux", "architecture": "s390x"}
        });
        let index = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [other, entry]
        });
        self.manifest(repository, tag, &index);
        sha(config.to_string().as_bytes())
    }

    fn refuse(
        &self,
        path: &'static str,
        times: usize,
        status: &'static str,
        headers: &'static str,
    ) {
        self.content.lock().unwrap().refuse = Some(Refuse {
            path,
            times,
            status,
            headers,
        });
    }

    fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.content.lock().unwrap().log)
    }
}

/// Data that does not compress, so that sizes are predictable.
fn noise(size: usize) -> Vec<u8> {
    let mut state = 1u32;
    (0..size)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (state >> 16) as u8
        })
        .collect()
}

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
    let declared = [
        ("StopSignal", json!("SIGQUIT")),
        ("Volumes", json!({"/data": {}})),
        ("ExposedPorts", json!({"80/tcp": {}})),
        ("Labels", json!({"tier": "web"})),
        (
            "Healthcheck",
            json!({"Test": ["CMD", "/bin/hello"], "Interval": 5_000_000_000u64}),
        ),
    ];
    for (key, value) in declared {
        assert_eq!(details["Config"][key], value, "{key}");
    }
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

struct Server<'a>(std::process::Child, PathBuf, &'a Store);

impl<'a> Server<'a> {
    fn new(store: &'a Store) -> Self {
        let socket = store.0.join("api.sock");
        let child = store
            .command(&[
                "serve",
                "--socket",
                socket.to_str().unwrap(),
                "--no-standby",
            ])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        // The file appears shortly before the server listens on it.
        while UnixStream::connect(&socket).is_err() {
            assert!(Instant::now() < end, "API did not start");
            thread::sleep(Duration::from_millis(10));
        }
        Self(child, socket, store)
    }

    fn post(&self, url: &str, header: &str) -> String {
        let mut stream = UnixStream::connect(&self.1).unwrap();
        write!(stream, "POST {url} HTTP/1.1\r\nHost: x\r\n{header}\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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

#[test]
fn refused_requests_are_repeated_after_a_pause() {
    let registry = Registry::new();
    registry.image("app", "1", &[tar(&[("a", b"b")]), tar(&[("c", b"d")])]);
    let name = format!("{}/app:1", registry.host);
    Store::new().ok(&["pull", &name]);
    let usual = registry.log().len();
    let reasons = [
        ("429 Too Many Requests", "allows no more requests"),
        ("503 Service Unavailable", "is not available"),
    ];
    for path in ["/manifests/1", "/manifests/sha256", "/blobs/"] {
        for (status, _) in reasons {
            let store = Store::new();
            registry.refuse(path, 1, status, "");
            store.ok(&["pull", &name]);
            // Nothing is asked for twice except the refused request.
            assert_eq!(registry.log().len(), usual + 1, "{path}");
        }
    }

    // A longer pause has an explanation.
    for (status, text) in reasons {
        registry.refuse("/manifests/1", 3, status, "");
        let out = Store::new().run(&["pull", &name]);
        let lines = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{lines}");
        let wait = lines.lines().find(|line| line.contains("waiting"));
        assert!(wait.is_some_and(|w| w.contains(text)), "{lines}");
    }
    registry.log();

    // The token server has limits too.
    let store = Store::new();
    registry.content.lock().unwrap().password = Some("secret");
    fs::create_dir(store.0.join("home/.docker")).unwrap();
    let config = json!({"auths": {registry.host.clone(): {"auth": "bWU6c2VjcmV0"}}});
    fs::write(store.0.join("home/.docker/config.json"), config.to_string()).unwrap();
    registry.refuse("/token", 2, "429 Too Many Requests", "");
    store.ok(&["pull", &name]);
    let tokens = registry.log();
    let tokens = tokens.iter().filter(|line| line.starts_with("/token"));
    assert_eq!(tokens.count(), 3);
}

#[test]
fn a_registry_chooses_the_pause_unless_it_is_very_long() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("app", "1", &[tar(&[("a", b"b")])]);
    let name = format!("{}/app:1", registry.host);
    let limited = "429 Too Many Requests";
    for (header, hint) in [
        ("Retry-After: 7200\r\n", "2 hours"),
        ("Retry-After: Fri, 01 Jan 2100 00:00:00 GMT\r\n", "hours"),
        ("RateLimit-Remaining: 0;w=21600\r\n", "6 hours"),
    ] {
        registry.refuse("/manifests/", 99, limited, header);
        let start = Instant::now();
        let error = store.fails(&["pull", &name]);
        assert!(start.elapsed() < Duration::from_secs(2), "{header}");
        for part in [&registry.host, "Slow down", hint, "docker login"] {
            assert!(error.contains(part), "{part}: {error}");
        }
        assert_eq!(registry.log().len(), 1, "{header}");
    }

    registry.refuse("/manifests/", 1, limited, "Retry-After: 2\r\n");
    let start = Instant::now();
    store.ok(&["pull", &name]);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[test]
fn final_answers_are_not_asked_for_again() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("app", "1", &[tar(&[("a", b"b")])]);
    let name = format!("{}/app:1", registry.host);
    for status in ["401 Unauthorized", "403 Forbidden", "404 Not Found"] {
        registry.refuse("/manifests/", 99, status, "Retry-After: 1\r\n");
        store.fails(&["pull", &name]);
        assert_eq!(registry.log().len(), 1, "{status}");
    }
}

#[test]
fn a_waiting_api_pull_informs_its_client_and_ends_with_it() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("app", "1", &[tar(&[("a", b"b")])]);
    let server = Server::new(&store);
    let limited = "429 Too Many Requests";
    registry.refuse("/manifests/", 1, limited, "Retry-After: 2\r\n");
    let mut stream = BufReader::new(UnixStream::connect(&server.1).unwrap());
    let host = &registry.host;
    let request = format!(
        "POST /v1.44/images/create?fromImage={host}%2Fapp&tag=1 HTTP/1.1\r\nHost: x\r\n\r\n"
    );
    stream.get_mut().write_all(request.as_bytes()).unwrap();
    let mut line = String::new();
    while !line.contains("waiting") {
        line.clear();
        assert_ne!(stream.read_line(&mut line).unwrap(), 0, "no explanation");
    }
    drop(stream);
    thread::sleep(Duration::from_secs(4));
    assert_eq!(registry.log().len(), 1);
}
