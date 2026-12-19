//! Copying files in and out of containers, listing changes and exporting.
//! The expected answers were recorded from Docker Engine 29.10.2.
use super::*;
use std::{
    collections::BTreeMap,
    io::{Cursor, ErrorKind},
};
use tar::{Archive, Builder, EntryType, Header};

pub(super) struct Reply {
    pub(super) status: u16,
    head: String,
    pub(super) body: Vec<u8>,
}

fn unchunk(mut data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&data[..end]).unwrap(), 16).unwrap();
        data = &data[end + 2..];
        if size == 0 {
            assert_eq!(data, b"\r\n", "incomplete response");
            return body;
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

pub(super) fn response(mut stream: UnixStream) -> Reply {
    let mut data = Vec::new();
    stream.read_to_end(&mut data).unwrap();
    let end = data.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(data[..end].to_vec()).unwrap();
    let body = &data[end + 4..];
    let chunked = head.contains("Transfer-Encoding: chunked");
    Reply {
        status: head[9..12].parse().unwrap(),
        body: if chunked {
            unchunk(body)
        } else {
            body.to_vec()
        },
        head,
    }
}

impl Reply {
    fn message(&self) -> String {
        let body: Value = serde_json::from_slice(&self.body).unwrap();
        body["message"].as_str().unwrap().to_owned()
    }

    /// Name, type, link target and size of every entry.
    fn entries(&self) -> Vec<(String, char, String, u64)> {
        assert_eq!(self.status, 200, "{}", String::from_utf8_lossy(&self.body));
        Archive::new(Cursor::new(&self.body))
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let text = |path: Option<std::borrow::Cow<Path>>| {
                    path.map(|p| p.to_str().unwrap().to_owned())
                        .unwrap_or_default()
                };
                let kind = entry.header().entry_type().as_byte() as char;
                (
                    text(entry.path().ok()),
                    kind,
                    text(entry.link_name().unwrap()),
                    entry.size(),
                )
            })
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.entries().into_iter().map(|e| e.0).collect()
    }
}

fn archive(entries: &[(&str, EntryType, &str)]) -> Vec<u8> {
    let mut tar = Builder::new(Vec::new());
    for (name, kind, content) in entries {
        let mut header = Header::new_gnu();
        // The library refuses to write names that a hostile client can send.
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(*kind);
        header.set_mode(if kind.is_dir() { 0o755 } else { 0o640 });
        header.set_uid(501);
        header.set_gid(20);
        header.set_mtime(1_700_000_000);
        let data = if kind.is_file() { *content } else { "" };
        header.set_size(data.len() as u64);
        if matches!(kind, EntryType::Symlink | EntryType::Link) {
            header.set_link_name(content).unwrap();
        }
        header.set_cksum();
        tar.append(&header, data.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap()
}

const FILE: EntryType = EntryType::Regular;
const DIR: EntryType = EntryType::Directory;

impl Server {
    fn read_files(&self, job: &str, path: &str) -> Reply {
        response(self.request("GET", &format!("{job}/archive?path={path}"), ""))
    }

    fn write_files(&self, job: &str, query: &str, tar: &[u8]) -> Reply {
        let mut stream = self.connect();
        write!(
            stream,
            "PUT /v1.44{job}/archive?path={query} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
        )
        .unwrap();
        let mut send = || {
            for part in tar.chunks(700).filter(|part| !part.is_empty()) {
                write!(stream, "{:x}\r\n", part.len())?;
                stream.write_all(part)?;
                stream.write_all(b"\r\n")?;
            }
            stream.write_all(b"0\r\n\r\n")
        };
        // The server refuses a request without reading the rest of it. The
        // client must still get the reason.
        match send() {
            Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
            sent => sent.unwrap(),
        }
        response(stream)
    }

    fn run_script(&self, script: &str, host: Value) -> String {
        let job = self.create(&["sh", "-ec", script], host);
        self.call("POST", &format!("{job}/start"), 204);
        let exit = self.call("POST", &format!("{job}/wait"), 200);
        assert_eq!(exit["StatusCode"], 0);
        job
    }

    /// Whether the server has a helper process for any file request.
    fn copying(&self) -> bool {
        self.file_helper().is_some()
    }

    /// The process of a file request.
    pub(super) fn file_helper(&self) -> Option<i32> {
        let pid = self.process.id();
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
        let found = children.split_whitespace().find(|child| {
            fs::read(format!("/proc/{child}/cmdline"))
                .is_ok_and(|line| String::from_utf8_lossy(&line).contains("__files"))
        });
        found.map(|child| child.parse().unwrap())
    }

    fn diff(&self, job: &str) -> BTreeMap<String, u64> {
        let found = self.call("GET", &format!("{job}/changes"), 200);
        let entry = |c: &Value| {
            let path = c["Path"].as_str().unwrap().to_owned();
            (path, c["Kind"].as_u64().unwrap())
        };
        found.as_array().unwrap().iter().map(entry).collect()
    }
}

fn offline() -> Value {
    json!({"NetworkMode":"none"})
}

const TREE: &str = "mkdir /w; cd /w; echo hi >f; ln -s f l; ln -s /w/d dl; ln -s nope broken
    mkdir -p d/e; echo x >d/e/x; ln d/e/x d/hard; mkfifo p";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn archives_have_the_names_and_facts_that_docker_sends() {
    let server = Server::with_demo("files-read");
    let job = server.run_script(TREE, offline());
    let x = |dir: &str| {
        vec![
            (format!("{dir}/"), '5', String::new(), 0),
            (format!("{dir}/e/"), '5', String::new(), 0),
            (format!("{dir}/e/x"), '0', String::new(), 2),
            (format!("{dir}/hard"), '1', format!("{dir}/e/x"), 0),
        ]
    };
    let one =
        |name: &str, kind, link: &str, size| vec![(name.to_owned(), kind, link.to_owned(), size)];
    const LINK: u64 = 1 << 27 | 0o777;
    const FOLDER: u64 = 1 << 31 | 0o755;
    for (path, name, mode, target, entries) in [
        ("/w/f", "f", 0o644, "", one("f", '0', "", 3)),
        ("w/f", "f", 0o644, "", one("f", '0', "", 3)),
        ("/../w/f", "f", 0o644, "", one("f", '0', "", 3)),
        ("%2Fw%2Ff", "f", 0o644, "", one("f", '0', "", 3)),
        ("/w/l", "l", LINK, "/w/f", one("l", '2', "f", 0)),
        (
            "/w/broken",
            "broken",
            LINK,
            "/w/nope",
            one("broken", '2', "nope", 0),
        ),
        ("/w/dl", "dl", LINK, "/w/d", one("dl", '2', "/w/d", 0)),
        ("/w/p", "p", 1 << 25 | 0o644, "", one("p", '6', "", 0)),
        ("/w/d", "d", FOLDER, "", x("d")),
        ("/w/d/", "d", FOLDER, "", x("d")),
        ("/w/dl/", "dl", FOLDER, "", x("dl")),
        ("/w/d/.", ".", FOLDER, "", x(".")),
        ("/w/dl/.", ".", FOLDER, "", x(".")),
    ] {
        let reply = server.read_files(&job, path);
        assert_eq!(reply.entries(), entries, "{path}");
        assert!(reply.head.contains("Content-Type: application/x-tar"));
        let url = format!("{job}/archive?path={path}");
        let head = response(server.request("HEAD", &url, ""));
        assert!(head.status == 200 && head.body.is_empty(), "{path}");
        let stat = |reply: &Reply| {
            let line = reply
                .head
                .lines()
                .find_map(|l| l.strip_prefix("X-Docker-Container-Path-Stat: "));
            serde_json::from_slice::<Value>(&decode(line.unwrap())).unwrap()
        };
        let found = stat(&head);
        assert_eq!(found, stat(&reply));
        assert_eq!(
            (&found["name"], &found["mode"], &found["linkTarget"]),
            (&json!(name), &json!(mode), &json!(target)),
            "{path}"
        );
    }
    for (path, status, message) in [
        (
            "/w/none",
            404,
            "Could not find the file /w/none in container",
        ),
        (
            "/none/x",
            404,
            "Could not find the file /none/x in container",
        ),
        ("/w/f/", 500, "ot a directory"),
        ("/w/l/", 500, "ot a directory"),
        ("/w/f/x", 500, "ot a directory"),
        ("", 400, "path cannot be empty"),
        ("/w/f&x=1", 400, "unsupported query option"),
    ] {
        let reply = server.read_files(&job, path);
        assert_eq!(reply.status, status, "{path}");
        assert!(reply.message().contains(message), "{}", reply.message());
    }
    let root = server.read_files(&job, "/.").names();
    assert!(root.contains(&"./etc/passwd".into()) && root.contains(&"./w/f".into()));
    assert_eq!(server.read_files("/containers/none", "/w").status, 404);
}

fn decode(text: &str) -> Vec<u8> {
    let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut data = Vec::new();
    let (mut bits, mut count) = (0u32, 0);
    for byte in text.bytes().filter(|b| *b != b'=') {
        bits = bits << 6 | digits.iter().position(|d| *d == byte).unwrap() as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            data.push((bits >> count) as u8);
        }
    }
    data
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn uploads_reach_created_running_and_stopped_containers() {
    let mut server = Server::with_demo("files-write");
    let script =
        "cat /srv/in/a; stat -c '%a %Y' /srv/in/a; stat -c %Y /srv/in; cat /srv/h; readlink /srv/s
        while ! test -s /srv/go; do sleep 0.01; done; cat /srv/go";
    let tar = archive(&[
        ("in/", DIR, ""),
        ("in/a", FILE, "first\n"),
        ("s", EntryType::Symlink, "in/a"),
        ("h", EntryType::Link, "in/a"),
    ]);
    let job = server.create(&["sh", "-ec", script], offline());
    let reply = server.write_files(&job, "/srv", &tar);
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    // The files of a container that never ran survive the server, too.
    server.shutdown();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    assert_eq!(server.read_files(&job, "/srv/in").names(), ["in/", "in/a"]);

    server.call("POST", &format!("{job}/start"), 204);
    let go = archive(&[("go", FILE, "second\n")]);
    assert_eq!(server.write_files(&job, "/srv", &go).status, 200);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(
        exit["StatusCode"],
        0,
        "{out} {}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(
        out,
        "first\n640 1700000000\n1700000000\nfirst\nin/a\nsecond\n"
    );
    // Replace a file and a directory of the stopped container, then start it.
    let tar = archive(&[
        ("in", FILE, "x"),
        ("in/", DIR, ""),
        ("in/a", FILE, "third\n"),
        ("h", FILE, "own\n"),
    ]);
    assert_eq!(server.write_files(&job, "/srv", &tar).status, 200);
    server.call("POST", &format!("{job}/start"), 204);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    assert_eq!(exit["StatusCode"], 0);
    let [out, _] = server.logs(&job, "stdout=1&stderr=1", false);
    assert!(String::from_utf8(out)
        .unwrap()
        .ends_with("third\n640 1700000000\n1700000000\nown\nin/a\nsecond\n"));
    server.call("DELETE", &job, 204);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn uploads_never_leave_the_target_and_follow_docker_on_conflicts() {
    let server = Server::with_demo("files-conflicts");
    let job = server.run_script(TREE, offline());
    let put = |query: &str, tar: &[u8]| {
        let reply = server.write_files(&job, query, tar);
        let message = if reply.body.is_empty() {
            String::new()
        } else {
            reply.message()
        };
        (reply.status, message)
    };
    let file = |name| archive(&[(name, FILE, "1")]);
    let folder = |name| archive(&[(name, DIR, "")]);
    let strict = "/w&noOverwriteDirNonDir=1";
    for (query, tar, status, text) in [
        ("/w/none", file("a"), 404, "Could not find the file /w/none"),
        (
            "/w/f",
            file("a"),
            400,
            "extraction point is not a directory",
        ),
        ("", file("a"), 400, "path cannot be empty"),
        (
            strict,
            file("d"),
            500,
            "cannot overwrite directory \"d\" with non-directory",
        ),
        (
            strict,
            folder("f"),
            500,
            "cannot overwrite non-directory \"f\" with directory",
        ),
        ("/w", file("../escaped"), 500, "invalid entry name"),
        ("/w", b"garbage".repeat(200), 500, "archive"),
        ("/w", Vec::new(), 200, ""),
        ("/w", file("/absolute"), 200, ""),
        ("/w/dl", file("through"), 200, ""),
        ("/w", folder("f"), 200, ""),
        ("/w", file("new/parent/a"), 200, ""),
    ] {
        let (code, message) = put(query, &tar);
        assert_eq!(code, status, "{query}: {message}");
        assert!(message.contains(text), "{message}");
    }
    let names = server.read_files(&job, "/w").names();
    for name in ["w/absolute", "w/d/through", "w/f/", "w/new/parent/a"] {
        assert!(names.contains(&name.into()), "{name} missing in {names:?}");
    }
    // A link made by the archive itself must not lead to the host either.
    let secret = server.base.join("secret");
    fs::write(&secret, "host").unwrap();
    let base = server.base.to_str().unwrap();
    let tar = archive(&[
        ("out", EntryType::Symlink, base),
        ("out/secret", FILE, "guest"),
    ]);
    put("/w", &tar);
    assert_eq!(fs::read_to_string(&secret).unwrap(), "host");
    let reply = server.read_files(&job, &format!("/w/out/../../../../../..{base}/api.sock"));
    assert_eq!(reply.status, 404);

    let locked = server.create(
        &["true"],
        json!({"NetworkMode":"none","ReadonlyRootfs":true}),
    );
    let reply = server.write_files(&locked, "/tmp", &file("a"));
    assert_eq!(
        (reply.status, reply.message().as_str()),
        (400, "container rootfs is marked read-only")
    );
    // The reason arrives complete even if the client sends the rest later.
    for path in ["/containers/none", locked.as_str()] {
        let mut stream = server.connect();
        let head = "Content-Length: 300000\r\n\r\n";
        write!(
            stream,
            "PUT /v1.44{path}/archive?path=/tmp HTTP/1.1\r\n{head}"
        )
        .unwrap();
        thread::sleep(Duration::from_millis(50));
        stream.write_all(&[0; 300_000]).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let reply = response(stream);
        assert!([400, 404].contains(&reply.status), "{}", reply.status);
        assert!(!reply.message().is_empty());
    }
    let digest = server.read_files(&locked, "/etc/passwd");
    assert_eq!(digest.names(), ["passwd"]);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn volumes_are_part_of_copies_but_not_of_exports() {
    let server = Server::with_demo("files-volumes");
    let shared = server.base.join("../shared-files");
    let host = json!({"NetworkMode":"none","Binds":["data:/vol"]});
    let job = server.run_script("echo v >/vol/in; echo o >/out", host);
    let file = archive(&[("a", FILE, "1")]);
    assert_eq!(server.write_files(&job, "/vol", &file).status, 200);
    assert_eq!(
        server.read_files(&job, "/vol").names(),
        ["vol/", "vol/a", "vol/in"]
    );
    assert!(server.base.join("volumes/data/a").exists());
    let export = response(server.request("GET", &format!("{job}/export"), ""));
    let names = export.names();
    assert!(names.contains(&"vol/".into()) && names.contains(&"out".into()));
    assert!(names.contains(&"etc/passwd".into()) && !names.contains(&"vol/in".into()));
    assert_eq!(
        server.diff(&job),
        BTreeMap::from([("/out".into(), 1), ("/vol".into(), 1)])
    );

    let host = json!({"NetworkMode":"none","Binds":["data:/vol:ro"]});
    let reader = server.create(&["true"], host);
    for (path, name) in [("/vol", "b"), ("/", "vol/b")] {
        let reply = server.write_files(&reader, path, &archive(&[(name, FILE, "1")]));
        assert!(
            reply.status >= 400 && reply.message().contains("read-only"),
            "{path}"
        );
    }
    assert!(!server.base.join("volumes/data/b").exists() && !shared.exists());
}

/// Docker fills a volume when it creates the container.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn copies_of_a_container_that_never_ran_see_what_the_image_puts_into_volumes() {
    let server = Server::with_demo("files-fresh");
    let host = |volume: &str| json!({"NetworkMode":"none","Binds":[format!("{volume}:/etc/apk")],"Tmpfs":{"/run":""}});
    let reader = server.create(&["true"], host("first"));
    let names = server.read_files(&reader, "/etc/apk").names();
    assert!(names.contains(&"apk/arch".into()), "{names:?}");

    let script = "test -s /etc/apk/arch; test ! -e /etc/apk/world; cat /etc/apk/own /etc/note";
    let job = server.create(&["sh", "-ec", script], host("second"));
    let files = archive(&[("apk/own", FILE, "a"), ("note", FILE, "b")]);
    assert_eq!(server.write_files(&job, "/etc", &files).status, 200);
    // What is deleted before the first start stays deleted.
    fs::remove_file(server.base.join("volumes/second/world")).unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(server.finish(&job), 0);
    let [out, _] = server.logs(&job, "stdout=1", false);
    assert_eq!(out, b"ab");
    // Files in memory end with the process and are not part of copies.
    assert_eq!(server.read_files(&job, "/run").status, 200);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn changes_match_docker() {
    let server = Server::with_demo("files-changes");
    let script = format!(
        "{TREE}; rm -rf /etc/apk/keys /etc/motd; echo more >>/etc/passwd; chmod 700 /srv
         mv /etc/shadow /etc/shadow2; rm -rf /media; mkdir /media; mkdir /media/usb; echo 1 >/opt/a; rm /opt/a"
    );
    let job = server.run_script(&script, offline());
    let expected = [
        ("/etc", 0),
        ("/etc/apk", 0),
        ("/etc/apk/keys", 2),
        ("/etc/motd", 2),
        ("/etc/passwd", 0),
        ("/etc/shadow", 2),
        ("/etc/shadow2", 1),
        ("/media", 0),
        ("/media/cdrom", 2),
        ("/media/floppy", 2),
        ("/srv", 0),
        ("/w", 1),
        ("/w/broken", 1),
        ("/w/d", 1),
        ("/w/d/e", 1),
        ("/w/d/e/x", 1),
        ("/w/d/hard", 1),
        ("/w/dl", 1),
        ("/w/f", 1),
        ("/w/l", 1),
        ("/w/p", 1),
    ];
    let expected: BTreeMap<_, _> = expected.map(|(p, k)| (p.to_owned(), k)).into();
    assert_eq!(server.diff(&job), expected);
    let idle = server.create(&["true"], offline());
    assert_eq!(server.diff(&idle), BTreeMap::new());

    // Nothing on disk records the changes of a container that removes itself.
    let body = json!({"Image":"demo","Cmd":["sh","-ec",format!("{script}; : >/ready; sleep 60")],
        "HostConfig":{"NetworkMode":"none","AutoRemove":true}});
    let running = server.create_body(&body);
    server.call("POST", &format!("{running}/start"), 204);
    let deadline = Instant::now() + TIMEOUT;
    while server.read_files(&running, "/ready").status != 200 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    let mut live = server.diff(&running);
    assert_eq!(live.remove("/ready"), Some(1));
    assert_eq!(live, expected);
    let names = response(server.request("GET", &format!("{running}/export"), "")).names();
    assert!(names.contains(&"w/d/e/x".into()) && names.contains(&"proc/".into()));
    assert!(!names.iter().any(|n| n.starts_with("proc/1")));
    server.call("DELETE", &format!("{running}?force=1"), 204);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn slow_and_lost_clients_never_hold_up_the_server() {
    let mut server = Server::with_demo("files-slow");
    let job = server.run_script(
        "dd if=/dev/zero of=/big bs=1M count=32 2>/dev/null",
        offline(),
    );
    let idle = server.create(&["true"], offline());
    // One client never reads, the other never finishes its upload.
    let reader = server.request("GET", &format!("{job}/archive?path=/big"), "");
    let mut writer = server.connect();
    write!(
        writer,
        "PUT {idle}/archive?path=/ HTTP/1.1\r\nContent-Length: 99999\r\n\r\nabc"
    )
    .unwrap();
    for _ in 0..50 {
        let start = Instant::now();
        read_reply(server.request("GET", "/version", ""), 200);
        assert!(start.elapsed() < Duration::from_millis(500));
        thread::sleep(Duration::from_millis(2));
    }
    // Nobody else may use the files that are being written.
    server.call("POST", &format!("{idle}/start"), 409);
    drop((reader, writer));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let start = server.request("POST", &format!("{idle}/start"), "");
        if response(start).status == 204 {
            break;
        }
        assert!(Instant::now() < deadline, "the helper did not finish");
        thread::sleep(Duration::from_millis(10));
    }
    while server.copying() {
        assert!(Instant::now() < deadline, "a helper is left");
        thread::sleep(Duration::from_millis(10));
    }
    // Removal during a copy, and a copy during shutdown.
    let pinned = server.request("GET", &format!("{job}/archive?path=/big"), "");
    server.call("DELETE", &job, 204);
    let other = server.create(&["true"], offline());
    let mut writer = server.connect();
    write!(
        writer,
        "PUT {other}/archive?path=/ HTTP/1.1\r\nContent-Length: 9\r\n\r\n"
    )
    .unwrap();
    server.call("GET", "/version", 200);
    server.shutdown();
    drop(pinned);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_removal_never_turns_a_copy_into_a_shorter_archive() {
    const SIZE: usize = 64 << 20;
    let mut server = Server::with_demo("files-removed");
    let script = "head -c 67108864 /dev/zero >/big; touch /done; exec sleep 60";
    for running in [false, true] {
        for path in ["archive?path=/big", "archive?path=/", "export"] {
            let job = server.launch(&["sh", "-c", script]);
            let deadline = Instant::now() + TIMEOUT;
            while server.read_files(&job, "/done").status != 200 {
                assert!(Instant::now() < deadline, "the file is not ready");
                thread::sleep(Duration::from_millis(10));
            }
            if !running {
                server.call("POST", &format!("{job}/kill"), 204);
                server.call("POST", &format!("{job}/wait"), 200);
            }
            let mut reader = server.request("GET", &format!("{job}/{path}"), "");
            let mut data = vec![0; 100_000];
            reader.read_exact(&mut data).unwrap();
            assert!(data.starts_with(b"HTTP/1.1 200 "));
            server.call("DELETE", &format!("{job}?force=1"), 204);
            let _ = reader.read_to_end(&mut data);
            assert!(data.len() < SIZE, "the copy was not interrupted");
            assert!(!data.ends_with(b"\r\n0\r\n\r\n"), "{path} looks complete");
        }
    }
    server.eventually_empty("writable");
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_some() {
        let job = server.run_script("head -c 67108864 /dev/zero >/big", offline());
        let id = job.rsplit('/').next().unwrap();
        for args in [vec!["export", id], vec!["cp", &format!("{id}:/big"), "-"]] {
            let mut client = docker_command(&server, &args)
                .unwrap()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut out = client.stdout.take().unwrap();
            out.read_exact(&mut [0; 1000]).unwrap();
            if args[0] == "cp" {
                server.call("DELETE", &job, 204);
            }
            let read = std::io::copy(&mut out, &mut std::io::sink()).unwrap();
            let complete = args[0] == "export";
            assert_eq!(read > SIZE as u64, complete);
            assert_eq!(client.wait().unwrap().success(), complete);
        }
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_copy_that_waits_for_the_files_ends_with_its_client_or_container() {
    let mut server = Server::with_demo("files-held");
    let script = "echo old >/file; touch /done; exec sleep 60";
    let jobs = [(); 2].map(|()| server.launch(&["sh", "-c", script]));
    let deadline = Instant::now() + TIMEOUT;
    for job in &jobs {
        while server.read_files(job, "/done").status != 200 {
            assert!(Instant::now() < deadline, "the file is not ready");
            thread::sleep(Duration::from_millis(5));
        }
    }
    let held = jobs.each_ref().map(|job| durable::hold_files(&server, job));
    server.records_settle();
    server.replace(false, &[]);
    let upload = |job: &str| {
        let mut client = server.connect();
        let data = archive(&[("file", FILE, "new")]);
        write!(
            client,
            "PUT {job}/archive?path=/ HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            data.len()
        )
        .unwrap();
        client.write_all(&data).unwrap();
        client
    };
    let ended = || {
        let deadline = Instant::now() + Duration::from_secs(2);
        while server.copying() {
            assert!(Instant::now() < deadline, "the copy still waits");
            thread::sleep(Duration::from_millis(5));
        }
    };
    let [kept, removed] = &jobs;
    // Everything else goes on while both copies wait.
    let lost = upload(kept);
    let refused = upload(removed);
    let other = server.launch(&["true"]);
    assert_eq!(server.finish(&other), 0);
    assert!(server.copying());
    drop(lost);
    server.call("DELETE", removed, 204);
    // No answer, or an error. Never a success.
    let mut answer = String::new();
    let _ = { refused }.read_to_string(&mut answer);
    assert!(!answer.contains(" 200 "), "{answer}");
    ended();
    drop(held);
    assert_eq!(server.read_files(kept, "/file").entries()[0].3, 4);
    assert_eq!(response(upload(kept)).status, 200);
    assert_eq!(server.read_files(kept, "/file").entries()[0].3, 3);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_container_accepts_files_as_soon_as_its_start_returns() {
    let server = Server::with_demo("files-started");
    let file = archive(&[("go", FILE, "1")]);
    for remove in [false, true] {
        for _ in 0..40 {
            let host = json!({"NetworkMode":"none","AutoRemove":remove});
            let script = "while ! test -e /tmp/go; do sleep 0.01; done; exit 9";
            let job = server.launch_with(&["sh", "-c", script], host);
            let waiter = server.next_exit(&job);
            let reply = server.write_files(&job, "/tmp", &file);
            assert_eq!(
                reply.status,
                200,
                "{}",
                String::from_utf8_lossy(&reply.body)
            );
            let exit: Value = serde_json::from_reader(waiter).unwrap();
            assert_eq!(exit["StatusCode"], 9);
        }
    }
}

impl Server {
    fn launch_with(&self, argv: &[&str], host: Value) -> String {
        let job = self.create(argv, host);
        self.call("POST", &format!("{job}/start"), 204);
        job
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, BOLT_TEST_DOCKER_CLI and Linux user namespaces"]
fn docker_client_copies_compares_and_exports() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let server = Server::with_demo("files-docker");
    let local = server.base.join("local");
    fs::create_dir_all(local.join("site/sub")).unwrap();
    fs::write(local.join("site/index.html"), "hello").unwrap();
    fs::write(local.join("site/sub/large"), vec![7; 5 << 20]).unwrap();
    let path = |name: &str| local.join(name).to_str().unwrap().to_owned();
    let script = "cat /srv/site/index.html; stat -c %s /srv/site/sub/large; cat /srv/renamed; echo done >/srv/out";
    docker(
        &server,
        &[
            "create",
            "--name",
            "web",
            "--network",
            "none",
            "demo",
            "sh",
            "-ec",
            script,
        ],
    );
    docker(&server, &["cp", &path("site"), "web:/srv"]);
    docker(
        &server,
        &["cp", &path("site/index.html"), "web:/srv/renamed"],
    );
    docker(&server, &["start", "web"]);
    assert_eq!(docker(&server, &["wait", "web"]), "0\n");
    assert_eq!(docker(&server, &["logs", "web"]), "hello5242880\nhello");
    docker(&server, &["cp", "web:/srv/site", &path("back")]);
    assert_eq!(
        fs::read(local.join("back/sub/large")).unwrap(),
        vec![7; 5 << 20]
    );
    docker(&server, &["cp", "web:/srv/out", &path("out")]);
    assert_eq!(fs::read_to_string(local.join("out")).unwrap(), "done\n");
    docker(&server, &["cp", "web:/srv/site/.", &path("site/sub")]);
    assert!(local.join("site/sub/sub/large").exists());
    let diff = docker(&server, &["diff", "web"]);
    assert_eq!(
        diff.lines().take(4).collect::<Vec<_>>(),
        ["C /srv", "A /srv/out", "A /srv/renamed", "A /srv/site"]
    );
    docker(&server, &["export", "-o", &path("all.tar"), "web"]);
    let names = Archive::new(fs::File::open(local.join("all.tar")).unwrap())
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().into_owned())
        .collect::<Vec<_>>();
    assert!(names.contains(&"srv/site/index.html".into()) && names.contains(&"bin/busybox".into()));
    docker(&server, &["rm", "web"]);
}

/// A copy writes through a volatile mount, which marks the layer until its
/// helper removes the mark. A helper that was cut off leaves the mark, and the
/// kernel refuses to mount such a layer. The container still has to start.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_cut_off_copy_never_keeps_a_container_from_starting() {
    let server = Server::with_demo("files-volatile");
    let job = server.create(&["cat", "/srv/a"], offline());
    let tar = archive(&[("a", FILE, "kept\n")]);
    assert_eq!(server.write_files(&job, "/srv", &tar).status, 200);
    let layers = server.entries("writable");
    assert_eq!(layers.len(), 1, "{layers:?}");
    let mark = server
        .base
        .join("writable")
        .join(&layers[0])
        .join("work/work/incompat");
    assert!(!mark.exists(), "a finished copy keeps its mark");
    // The kernel makes its work directory inaccessible.
    use std::os::unix::fs::PermissionsExt;
    let work = mark.parent().unwrap();
    let mode = std::fs::metadata(work).unwrap().permissions();
    std::fs::set_permissions(work, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(mark.join("volatile")).unwrap();
    std::fs::set_permissions(work, mode).unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
    assert_eq!(exit["StatusCode"], 0, "{}", String::from_utf8_lossy(&err));
    assert_eq!(out, b"kept\n");
    server.call("DELETE", &job, 204);
}

/// The kernel makes the work directory of a layer inaccessible.
fn volatile_mark(layer: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let work = layer.join("work/work");
    let mode = fs::metadata(&work).unwrap().permissions();
    fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
    // The kernel makes the mark inaccessible, too.
    let marked = fs::read_dir(&work)
        .unwrap()
        .any(|entry| entry.unwrap().file_name() == "incompat");
    fs::set_permissions(&work, mode).unwrap();
    marked
}

/// Killed in the middle of a copy into a stopped container whose files no
/// server holds mounted, its helper leaves a marked volatile mount. The container starts again with its own files.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_copy_killed_midway_leaves_the_container_and_its_files_intact() {
    let mut server = Server::with_demo("files-killed");
    let script = "test -e /srv/e || { mkdir -p /srv; echo earlier >/srv/e; exit 0; }; cat /srv/e";
    let job = server.run_script(script, offline());
    // A new server holds no mount of the stopped container, so the copy
    // mounts its files itself.
    server.shutdown();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    let layers = server.entries("writable");
    assert_eq!(layers.len(), 1, "{layers:?}");
    let layer = server.base.join("writable").join(&layers[0]);
    let data = archive(&[("big", FILE, &"x".repeat(8 << 20))]);
    let mut client = server.connect();
    write!(
        client,
        "PUT {job}/archive?path=/srv HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        data.len()
    )
    .unwrap();
    client.write_all(&data[..1 << 20]).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let helper = loop {
        // Some of the file has reached the layer.
        let written = fs::metadata(layer.join("upper/srv/big")).is_ok_and(|m| m.len() > 0);
        if let (Some(helper), true) = (server.file_helper(), written) {
            break helper;
        }
        assert!(Instant::now() < deadline, "the copy never started");
        thread::sleep(Duration::from_millis(5));
    };
    // SAFETY: a plain signal to a child of the test's server.
    assert_eq!(unsafe { libc::kill(helper, libc::SIGKILL) }, 0);
    // Until its server collects it, the helper counts as a copy.
    while Path::new(&format!("/proc/{helper}")).exists() {
        assert!(Instant::now() < deadline, "the helper was never collected");
        thread::sleep(Duration::from_millis(5));
    }
    drop(client);
    assert!(
        volatile_mark(&layer),
        "the copy did not use a volatile mount"
    );
    server.call("POST", &format!("{job}/start"), 204);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
    assert_eq!(exit["StatusCode"], 0, "{}", String::from_utf8_lossy(&err));
    assert_eq!(out, b"earlier\n");
    assert!(!volatile_mark(&layer));
    server.call("DELETE", &job, 204);
}

/// Only stopped and created containers get a volatile mount for a copy, and
/// only while no server holds their files mounted. A copy into a running
/// container goes through its own mount, which is not volatile.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_running_container_never_gets_a_volatile_mount() {
    let server = Server::with_demo("files-running");
    let script = "while ! test -s /srv/go; do sleep 0.01; done
        printf '%s\n%s\n' \"$(cat /srv/go)\" \"$(grep ' / / ' /proc/self/mountinfo)\"";
    let job = server.create(
        &["sh", "-ec", &format!("mkdir -p /srv; {script}")],
        offline(),
    );
    server.call("POST", &format!("{job}/start"), 204);
    let go = archive(&[("go", FILE, "go\n")]);
    assert_eq!(server.write_files(&job, "/srv", &go).status, 200);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(exit["StatusCode"], 0, "{}", String::from_utf8_lossy(&err));
    let (copied, root) = out.split_once('\n').unwrap();
    assert_eq!(copied, "go");
    assert!(
        root.contains(" overlay ") && !root.contains("volatile"),
        "{root}"
    );
    let layers = server.entries("writable");
    let layer = server.base.join("writable").join(&layers[0]);
    assert!(!volatile_mark(&layer));
    server.call("DELETE", &job, 204);
}
