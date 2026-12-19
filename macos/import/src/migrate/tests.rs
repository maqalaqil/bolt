//! `bolt-import` between a stand-in engine and a stand-in Bolt that record
//! what they are asked.
use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

type Seen = Arc<Mutex<Vec<(String, usize)>>>;
type Answer = fn(&str, &str, &[u8]) -> (u16, Vec<u8>);

/// One request: method, target and the body, plain or chunked.
fn request(stream: &mut BufReader<UnixStream>) -> Option<(String, String, Vec<u8>)> {
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        head.push(line.trim_end().to_owned());
    }
    let mut first = head.first()?.split(' ');
    let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
    let field = |name: &str| {
        head.iter()
            .find_map(|l| {
                l.split_once(": ")
                    .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            })
            .map(|(_, v)| v.to_owned())
    };
    let mut body = Vec::new();
    if field("transfer-encoding").is_some() {
        loop {
            let mut size = String::new();
            stream.read_line(&mut size).ok()?;
            let size = usize::from_str_radix(size.trim(), 16).ok()?;
            let start = body.len();
            body.resize(start + size, 0);
            stream.read_exact(&mut body[start..]).ok()?;
            let mut end = String::new();
            stream.read_line(&mut end).ok()?;
            if size == 0 {
                break;
            }
        }
    } else if let Some(length) = field("content-length") {
        body.resize(length.parse().ok()?, 0);
        stream.read_exact(&mut body).ok()?;
    }
    Some((method, target, body))
}

fn serve(path: &Path, answer: Answer) -> Seen {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).unwrap();
    let seen = Seen::default();
    let record = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let record = record.clone();
            thread::spawn(move || {
                let mut stream = BufReader::new(stream.unwrap());
                while let Some((method, target, body)) = request(&mut stream) {
                    record
                        .lock()
                        .unwrap()
                        .push((format!("{method} {target}"), body.len()));
                    let (status, data) = answer(&method, &target, &body);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        data.len()
                    );
                    let socket = stream.get_mut();
                    if socket
                        .write_all(head.as_bytes())
                        .and_then(|()| socket.write_all(&data))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    seen
}

fn engine(method: &str, target: &str, _: &[u8]) -> (u16, Vec<u8>) {
    let text = match (method, target) {
        ("GET", "/version") => json!({"Platform": {"Name": "Docker Desktop"}}),
        ("GET", "/images/json") => json!([
            {"Id": "sha256:1", "Size": 1_000, "RepoTags": ["app:1", "kept:1"]},
            {"Id": "sha256:2", "Size": 2_000, "RepoTags": ["registry.test/team/web:2"]},
            {"Id": "sha256:3", "Size": 5, "RepoTags": ["<none>:<none>"]}
        ]),
        ("GET", "/images/app%3A1/get") => return (200, vec![1; 300_000]),
        ("GET", "/images/registry.test%2Fteam%2Fweb%3A2/get") => {
            return (500, br#"{"message":"layer is missing"}"#.to_vec())
        }
        ("GET", "/volumes") => json!({"Volumes": [
            {"Name": "data", "Driver": "local"},
            {"Name": "busy", "Driver": "local"},
            {"Name": "present", "Driver": "local"}
        ]}),
        ("GET", "/containers/json") => {
            json!([{"Names": ["/db"], "Mounts": [{"Type": "volume", "Name": "busy"}]}])
        }
        ("POST", "/containers/create") => json!({"Id": "abc123"}),
        ("GET", "/containers/abc123/archive?path=/bolt-import/.") => return (200, vec![2; 4096]),
        ("DELETE", "/containers/abc123") => return (204, Vec::new()),
        _ => return (404, br#"{"message":"no such thing"}"#.to_vec()),
    };
    (200, text.to_string().into_bytes())
}

fn bolt(method: &str, target: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let text = match (method, target) {
        ("GET", "/version") => json!({"Platform": {"Name": "Bolt"}}),
        ("GET", "/images/kept%3A1/json") | ("GET", "/volumes/present") => json!({}),
        ("POST", "/bolt/import/space") => {
            json!({"Free": 1_000_000_000u64, "Total": 2_000_000_000u64})
        }
        ("POST", t) if t.starts_with("/bolt/import/image?name=") => {
            json!({"Id": format!("sha256:{}", body.len())})
        }
        ("POST", t) if t.starts_with("/bolt/import/volume?name=") => json!({"Name": "x"}),
        _ => return (404, br#"{"message":"no such thing"}"#.to_vec()),
    };
    (200, text.to_string().into_bytes())
}

struct Pair {
    dir: PathBuf,
    engine: Seen,
    bolt: Seen,
}

impl Pair {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bolt-import-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = serve(&dir.join("engine.sock"), engine);
        let bolt = serve(&dir.join("bolt.sock"), bolt);
        Self { dir, engine, bolt }
    }

    fn run(&self, extra: &[&str]) -> Result<u8> {
        let mut args = vec![
            format!("--from={}", self.dir.join("engine.sock").display()),
            "--to".into(),
            self.dir.join("bolt.sock").display().to_string(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        execute(&args)
    }

    fn seen(seen: &Seen) -> Vec<(String, usize)> {
        seen.lock().unwrap().clone()
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn images_stream_into_bolt_and_one_failure_does_not_stop_the_others() {
    let pair = Pair::new("images");
    // The web image fails in the engine; app arrives whole; kept stays.
    assert_eq!(pair.run(&[]).unwrap(), 1);
    let bolt = Pair::seen(&pair.bolt);
    assert!(
        bolt.contains(&("POST /bolt/import/image?name=app%3A1".into(), 300_000)),
        "{bolt:?}"
    );
    assert!(
        !bolt.iter().any(|(r, _)| r.contains("name=kept")),
        "{bolt:?}"
    );
    let engine = Pair::seen(&pair.engine);
    // The engine was only read.
    assert!(
        engine.iter().all(|(r, _)| r.starts_with("GET ")),
        "{engine:?}"
    );
}

#[test]
fn volumes_are_read_through_a_helper_that_is_removed() {
    let pair = Pair::new("volumes");
    // busy is in use and fails; present stays; data arrives.
    assert_eq!(pair.run(&["--volumes", "--image", "app:1"]).unwrap(), 1);
    let bolt = Pair::seen(&pair.bolt);
    assert!(
        bolt.contains(&("POST /bolt/import/volume?name=data".into(), 4096)),
        "{bolt:?}"
    );
    assert!(!bolt
        .iter()
        .any(|(r, _)| r.contains("volume?name=busy") || r.contains("volume?name=present")));
    let engine = Pair::seen(&pair.engine);
    let creates = engine
        .iter()
        .filter(|(r, _)| r == "POST /containers/create")
        .count();
    let removes = engine
        .iter()
        .filter(|(r, _)| r == "DELETE /containers/abc123")
        .count();
    assert_eq!((creates, removes), (1, 1), "{engine:?}");
    assert!(!engine
        .iter()
        .any(|(r, _)| r.contains("/start") || r.contains("/stop")));
}

#[test]
fn a_dry_run_changes_nothing() {
    let pair = Pair::new("dry");
    assert_eq!(pair.run(&["--dry-run", "--volumes"]).unwrap(), 0);
    let changes = |seen: &Seen| {
        Pair::seen(seen)
            .into_iter()
            .filter(|(r, _)| !r.starts_with("GET "))
            .count()
    };
    assert_eq!((changes(&pair.engine), changes(&pair.bolt)), (0, 0));
}

#[test]
fn bolt_is_required_on_the_other_end_and_options_are_checked() {
    let pair = Pair::new("checks");
    let wrong = execute(&[
        format!("--from={}", pair.dir.join("engine.sock").display()),
        format!("--to={}", pair.dir.join("engine.sock").display()),
    ]);
    assert!(format!("{:#}", wrong.unwrap_err()).contains("is not Bolt's engine"));
    assert!(parse(&["--image".into()]).is_err());
    assert!(parse(&["--from=docker".into(), "--volumes=1".into()]).is_err());
    assert!(parse(&[]).is_err());
    let options = parse(&[
        "--from".into(),
        "orbstack".into(),
        "--image=a".into(),
        "--replace".into(),
    ])
    .unwrap();
    assert_eq!(
        (
            options.from.as_str(),
            options.images.as_slice(),
            options.replace
        ),
        ("orbstack", &["a".to_owned()][..], true)
    );
    assert_eq!(escape("registry.test/a:1"), "registry.test%2Fa%3A1");
    let listed = json!([{"Size": 3, "RepoTags": ["web:latest"]}]);
    assert_eq!(
        images(&listed, &["web".into()]).unwrap(),
        [("web:latest".to_owned(), 3)]
    );
    assert!(images(&listed, &["missing".into()]).is_err());
}
