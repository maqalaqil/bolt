//! `bolt import --from` against a stand-in engine that records what it is
//! asked. Nothing here needs a container to run.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::DirBuilderExt,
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
        _ => (404, br#"{"message":"unexpected request"}"#.to_vec()),
    }
}

fn serve(stream: UnixStream, requests: &Requests) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 2 {
            line.clear();
        }
        let mut words = first.split_whitespace();
        let (method, target) = (words.next().unwrap(), words.next().unwrap());
        requests.lock().unwrap().push(format!("{method} {target}"));
        let (status, body) = answer(target);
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
    fn new() -> Self {
        let base = env::temp_dir().join(format!("bolt-migrate-{}", std::process::id()));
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
    let setup = Setup::new();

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
