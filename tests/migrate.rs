//! `bolt import --from` against a stand-in engine that records what it is
//! asked. Nothing here needs a container to run.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        out.append_data(&mut header, name, *data).unwrap();
    }
    out.into_inner().unwrap()
}

/// What `docker save` writes for one image with one layer.
fn archive(name: &str, content: &str) -> Vec<u8> {
    let layer = tar(&[("hello.txt", content.as_bytes())]);
    let digest: String = Sha256::digest(&layer)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let config = json!({
        "architecture": arch, "os": "linux", "config": {"Cmd": ["/hello"]},
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{digest}")]}
    })
    .to_string();
    let manifest =
        json!([{"Config": "config.json", "RepoTags": [name], "Layers": ["layer.tar"]}]).to_string();
    tar(&[
        ("config.json", config.as_bytes()),
        ("layer.tar", &layer),
        ("manifest.json", manifest.as_bytes()),
    ])
}

type Requests = Arc<Mutex<Vec<String>>>;

fn answer(target: &str) -> (u16, Vec<u8>) {
    match target {
        "/version" => (200, br#"{"Platform":{"Name":"Other Engine"}}"#.to_vec()),
        "/images/json" => (
            200,
            json!([
                {"Id": "sha256:1", "Size": 1_500_000, "RepoTags": ["app:1"]},
                {"Id": "sha256:2", "Size": 2_000_000, "RepoTags": ["registry.test/team/web:2"]},
                {"Id": "sha256:3", "Size": 5, "RepoTags": ["broken:1"]},
                {"Id": "sha256:4", "Size": 5, "RepoTags": ["<none>:<none>"]}
            ])
            .to_string()
            .into_bytes(),
        ),
        "/images/app%3A1/get" => (200, archive("app:1", "app")),
        "/images/registry.test%2Fteam%2Fweb%3A2/get" => {
            (200, archive("registry.test/team/web:2", "web"))
        }
        "/images/broken%3A1/get" => (500, br#"{"message":"layer is missing"}"#.to_vec()),
        "/volumes" => (
            200,
            json!({"Volumes": [
                {"Name": "data", "Driver": "local"},
                {"Name": "busy", "Driver": "local"},
                {"Name": "evil", "Driver": "local"}
            ]})
            .to_string()
            .into_bytes(),
        ),
        "/containers/json" => (
            200,
            br#"[{"Names":["/db"],"Mounts":[{"Type":"volume","Name":"busy"}]}]"#.to_vec(),
        ),
        "/containers/abc1/archive?path=/bolt-import/." => (200, volume("./site/index.html")),
        "/containers/abc2/archive?path=/bolt-import/." => (200, volume("../escaped")),
        "/containers/abc1" | "/containers/abc2" => (204, Vec::new()),
        _ => (404, br#"{"message":"unexpected request"}"#.to_vec()),
    }
}

/// A volume with one private directory, a link and one file called `name`.
fn volume(name: &str) -> Vec<u8> {
    let mut out = tar::Builder::new(Vec::new());
    let mut add = |name: &str, kind, mode, data: &[u8]| {
        let mut header = tar::Header::new_ustar();
        // Write the name as it is. The library refuses names that escape.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(1_000_000_000);
        header.set_size(data.len() as u64);
        if kind == tar::EntryType::Symlink {
            header.set_link_name("/etc").unwrap();
        }
        header.set_cksum();
        out.append(&header, data).unwrap();
    };
    add("./", tar::EntryType::Directory, 0o750, b"");
    add("./site/", tar::EntryType::Directory, 0o500, b"");
    add("./outside", tar::EntryType::Symlink, 0o777, b"");
    add("./pipe", tar::EntryType::Fifo, 0o600, b"");
    add(name, tar::EntryType::Regular, 0o640, b"hello\n");
    out.into_inner().unwrap()
}

fn serve(stream: UnixStream, requests: &Requests) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut line = String::new();
        let mut length = 0;
        while reader.read_line(&mut line).unwrap() > 2 {
            if let Some(value) = line.strip_prefix("Content-Length: ") {
                length = value.trim().parse().unwrap();
            }
            line.clear();
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let mut words = first.split_whitespace();
        let (method, target) = (words.next().unwrap(), words.next().unwrap());
        requests.lock().unwrap().push(format!("{method} {target}"));
        let (status, body) = match method {
            "POST" => {
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let mount = &body["HostConfig"]["Mounts"][0];
                assert_eq!(mount["ReadOnly"], true);
                let id = if mount["Source"] == "data" {
                    "abc1"
                } else {
                    "abc2"
                };
                (201, json!({"Id": id}).to_string().into_bytes())
            }
            _ => answer(target),
        };
        if status == 204 {
            let head = b"HTTP/1.1 204 X\r\n\r\n";
            reader.get_mut().write_all(head).unwrap();
            continue;
        }
        let head = format!("HTTP/1.1 {status} X\r\nTransfer-Encoding: chunked\r\n\r\n");
        reader.get_mut().write_all(head.as_bytes()).unwrap();
        for chunk in body.chunks(1000) {
            let size = format!("{:x}\r\n", chunk.len());
            reader.get_mut().write_all(size.as_bytes()).unwrap();
            reader.get_mut().write_all(chunk).unwrap();
            reader.get_mut().write_all(b"\r\n").unwrap();
        }
        reader.get_mut().write_all(b"0\r\n\r\n").unwrap();
    }
}

struct Setup {
    base: PathBuf,
    requests: Requests,
}

impl Setup {
    fn new(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-migrate-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let listener = UnixListener::bind(base.join("engine.sock")).unwrap();
        let requests = Requests::default();
        let seen = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let seen = seen.clone();
                thread::spawn(move || serve(stream.unwrap(), &seen));
            }
        });
        Self { base, requests }
    }

    fn bolt(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .args(args)
            .env("BOLT_HOME", self.base.join("store"))
            .output()
            .unwrap()
    }

    fn import(&self, options: &[&str]) -> (Option<i32>, String, String) {
        let engine = format!("--from=unix://{}", self.base.join("engine.sock").display());
        let mut args = vec!["import", &engine];
        args.extend(options);
        let out = self.bolt(&args);
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn images_are_copied_and_the_engine_is_only_read() {
    let setup = Setup::new("images");

    let (code, out, _) = setup.import(&["--dry-run"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("app:1  would copy, 1.5 MB"), "{out}");
    assert!(setup.bolt(&["images"]).stdout.is_empty());

    // One damaged image is reported and does not stop the others.
    let (code, out, err) = setup.import(&[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(out.contains("app:1  copied, sha256:"), "{out}");
    assert!(
        out.contains("registry.test/team/web:2  copied, sha256:"),
        "{out}"
    );
    assert!(err.contains("broken:1: layer is missing"), "{err}");
    let images = String::from_utf8(setup.bolt(&["images"]).stdout).unwrap();
    assert!(
        images.contains("app:1") && images.contains("registry.test/team/web:2"),
        "{images}"
    );

    let (code, out, _) = setup.import(&["--image", "app:1"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("app:1  kept"), "{out}");
    let (code, out, _) = setup.import(&["--image", "app:1", "--replace"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("app:1  copied"), "{out}");

    let (code, _, err) = setup.import(&["--image", "missing:1"]);
    assert_eq!(code, Some(125));
    assert!(err.contains("the engine has no image missing:1"), "{err}");

    let requests = setup.requests.lock().unwrap();
    assert!(
        requests.iter().all(|r| r.starts_with("GET ")),
        "{requests:?}"
    );
}

#[test]
fn volumes_are_copied_through_a_container_that_never_runs() {
    let setup = Setup::new("volumes");
    let (code, out, _) = setup.import(&["--volume", "data", "--dry-run"]);
    assert_eq!((code, out.as_str()), (Some(0), "volume data  would copy\n"));

    let (code, out, err) = setup.import(&["--volume=data", "--volume=busy", "--volume=evil"]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert_eq!(out, "volume data  copied\n", "{err}");
    assert!(
        err.contains("volume busy: container db is using it"),
        "{err}"
    );
    assert!(err.contains("skipped the special file ./pipe"), "{err}");
    assert!(err.contains("../escaped leaves the volume"), "{err}");

    let volumes = setup.base.join("store/volumes");
    let data = volumes.join("data");
    let root = data.metadata().unwrap();
    assert_eq!((root.mode() & 0o7777, root.mtime()), (0o750, 1_000_000_000));
    let site = data.join("site").metadata().unwrap();
    assert_eq!((site.mode() & 0o7777, site.mtime()), (0o500, 1_000_000_000));
    assert_eq!(
        fs::read_to_string(data.join("site/index.html")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_link(data.join("outside")).unwrap(),
        PathBuf::from("/etc")
    );
    assert!(!volumes.join("evil").exists() && !volumes.join("escaped").exists());
    assert!(!volumes.join("busy").exists());

    let (code, out, _) = setup.import(&["--volume", "data"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("volume data  kept"), "{out}");
    let (code, _, err) = setup.import(&["--volume", "missing"]);
    assert_eq!(code, Some(125));
    assert!(err.contains("no local volume missing"), "{err}");

    // Both helpers are gone and nothing was started.
    let requests = setup.requests.lock().unwrap();
    let count = |start: &str| requests.iter().filter(|r| r.starts_with(start)).count();
    assert_eq!(count("POST /containers/create"), 2);
    assert_eq!(count("DELETE /containers/abc"), 2);
    assert_eq!(count("POST"), 2);

    // Let the cleanup enter the read-only directory.
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(data.join("site"), mode).unwrap();
}
