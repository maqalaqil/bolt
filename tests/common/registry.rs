//! A private store and a small registry on loopback. No namespaces, no
//! internet.
#![allow(dead_code)] // Each test file uses a part of it.
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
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
pub const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

pub struct Store(pub PathBuf);

impl Store {
    pub fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("bolt-pull-{}-{n}", std::process::id()));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .args(args)
            .env("BOLT_HOME", self.0.join("store"))
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("DOCKER_CONFIG")
            .env_remove("http_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("https_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("no_proxy")
            .env_remove("NO_PROXY");
        command
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        String::from_utf8(out.stderr).unwrap()
    }

    pub fn inspect(&self, name: &str) -> Value {
        serde_json::from_str(&self.ok(&["image", "inspect", name])).unwrap()
    }

    /// The directories of an image, top layer first.
    pub fn layers(&self, name: &str) -> Vec<PathBuf> {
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
    pub fn root(&self, name: &str) -> PathBuf {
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

pub fn sha(data: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(data))
}

pub fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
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

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(data).unwrap();
    gzip.finish().unwrap()
}

#[derive(Default)]
pub struct Content {
    /// Manifests by tag and digest, blobs by digest.
    pub paths: HashMap<String, (String, Vec<u8>)>,
    pub log: Vec<String>,
    /// Require this password for user `me`, through a token.
    pub password: Option<&'static str>,
    /// Cut the first replies with a large blob after this many bytes.
    pub cut: Option<usize>,
    /// Send requests for blobs to this host.
    pub elsewhere: Option<String>,
    /// Refuse this many uploads with a server error.
    pub busy: usize,
    uploads: HashMap<String, Vec<u8>>,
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
pub struct Registry {
    pub host: String,
    pub content: Arc<Mutex<Content>>,
    /// Connections that began with a TLS handshake.
    pub handshakes: Arc<AtomicUsize>,
}

impl Registry {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = Self {
            host: listener.local_addr().unwrap().to_string(),
            content: Arc::default(),
            handshakes: Arc::default(),
        };
        let served = registry.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let registry = served.clone();
                thread::spawn(move || {
                    let mut first = [0];
                    if stream.peek(&mut first).ok() == Some(1) && first[0] == 0x16 {
                        registry.handshakes.fetch_add(1, Ordering::Relaxed);
                    }
                    registry.serve(stream)
                });
            }
        });
        registry
    }

    /// Answer requests until the client closes the connection.
    pub fn serve(&self, stream: impl Read + Write) -> Option<()> {
        let mut stream = BufReader::new(stream);
        loop {
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if stream.read_line(&mut head).ok()? == 0 {
                    return None;
                }
            }
            let size = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .map_or(0, |size| size.parse().unwrap());
            let mut body = vec![0; size];
            stream.read_exact(&mut body).ok()?;
            let mut reply = self.reply(&head, &body);
            if head.starts_with("HEAD ") {
                let end = reply.0.windows(4).position(|w| w == b"\r\n\r\n")?;
                reply.0.truncate(end + 4);
            }
            stream.get_mut().write_all(&reply.0).ok()?;
            if reply.1 {
                return None;
            }
        }
    }

    fn reply(&self, head: &str, body: &[u8]) -> (Vec<u8>, bool) {
        let mut content = self.content.lock().unwrap();
        let path = head.split(' ').nth(1).unwrap().to_owned();
        let method = match head.split(' ').next().unwrap() {
            "GET" => String::new(),
            other => format!("{other} "),
        };
        let field = |name: &str| {
            head.lines()
                .find_map(|l| l.strip_prefix(name))
                .map(str::to_owned)
        };
        content.log.push(format!(
            "{method}{path} {}",
            field("Range: ").unwrap_or_default()
        ));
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
        if path == "/v2/" {
            return simple("200 OK", "", "{}");
        }
        match method.trim_end() {
            "POST" if path.ends_with("/blobs/uploads/") => {
                if content.busy > 0 {
                    content.busy -= 1;
                    return simple("503 Service Unavailable", "", "{}");
                }
                let next = format!("{path}{}", content.log.len());
                content.uploads.insert(next.clone(), Vec::new());
                return simple("202 Accepted", &format!("Location: {next}?state=a\r\n"), "");
            }
            "PATCH" => {
                let upload = path.split('?').next().unwrap();
                content.uploads.get_mut(upload).unwrap().extend(body);
                return simple("202 Accepted", &format!("Location: {path}b\r\n"), "");
            }
            "PUT" if path.contains("/uploads/") => {
                let (upload, query) = path.split_once('?').unwrap();
                // Bolt sends the whole blob with this request.
                let mut data = content.uploads.remove(upload).unwrap();
                data.extend(body);
                assert_eq!(
                    query,
                    format!("state=a&digest={}", sha(&data).replace(':', "%3A"))
                );
                let blobs = upload.split("uploads/").next().unwrap();
                let entry = ("application/octet-stream".into(), data.clone());
                content
                    .paths
                    .insert(format!("{blobs}{}", sha(&data)), entry);
                return simple("201 Created", "", "");
            }
            "PUT" => {
                let kind = field("Content-Type: ").unwrap();
                let (manifests, _) = path.rsplit_once('/').unwrap();
                let digest = format!("{manifests}/{}", sha(body));
                for name in [path.clone(), digest] {
                    content.paths.insert(name, (kind.clone(), body.to_vec()));
                }
                return simple("201 Created", "", "");
            }
            _ => {}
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

    pub fn put(&self, path: String, kind: &str, data: &[u8]) {
        let mut content = self.content.lock().unwrap();
        content.paths.insert(path, (kind.into(), data.to_vec()));
    }

    pub fn blob(&self, repository: &str, data: &[u8]) -> Value {
        self.put(
            format!("/v2/{repository}/blobs/{}", sha(data)),
            "application/octet-stream",
            data,
        );
        json!({"digest": sha(data), "size": data.len()})
    }

    pub fn manifest(&self, repository: &str, tag: &str, document: &Value) -> Value {
        let bytes = document.to_string().into_bytes();
        let kind = document["mediaType"].as_str().unwrap();
        for reference in [tag, &sha(&bytes)] {
            let path = format!("/v2/{repository}/manifests/{reference}");
            self.put(path, kind, &bytes);
        }
        json!({"mediaType": kind, "digest": sha(&bytes), "size": bytes.len()})
    }

    /// Publish layers, each as uncompressed tar, below a two-platform index.
    pub fn image(&self, repository: &str, tag: &str, layers: &[Vec<u8>]) -> String {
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

    pub fn refuse(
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

    pub fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.content.lock().unwrap().log)
    }
}

/// Data that does not compress, so that sizes are predictable.
pub fn noise(size: usize) -> Vec<u8> {
    let mut state = 1u32;
    (0..size)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (state >> 16) as u8
        })
        .collect()
}

pub struct Server<'a>(std::process::Child, pub PathBuf, pub &'a Store);

impl<'a> Server<'a> {
    pub fn new(store: &'a Store) -> Self {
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

    pub fn post(&self, url: &str, header: &str) -> String {
        String::from_utf8(self.send("POST", url, header, &[])).unwrap()
    }

    /// The whole reply. `body` goes out in pieces, as from a pipe.
    pub fn send(&self, method: &str, url: &str, header: &str, body: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(&self.1).unwrap();
        let close = "Connection: close\r\n";
        write!(
            stream,
            "{method} {url} HTTP/1.1\r\nHost: x\r\n{close}{header}\r\n"
        )
        .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reply = Vec::new();
        thread::scope(|scope| {
            scope.spawn(move || {
                for part in body.chunks(100_000) {
                    if writer.write_all(part).is_err() {
                        return;
                    }
                }
            });
            stream.read_to_end(&mut reply).unwrap();
        });
        reply
    }

    /// The status and the JSON document of a reply.
    pub fn json(&self, method: &str, url: &str) -> (u16, Value) {
        let reply = String::from_utf8(self.send(method, url, "", &[])).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap())
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
