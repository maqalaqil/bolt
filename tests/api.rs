//! The socket tests run without user namespaces. The lifecycle test additionally
//! needs BOLT_TEST_ROOTFS and support for launching rootless containers.
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{fs::DirBuilderExt, fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Server {
    base: PathBuf,
    process: Child,
}

impl Server {
    fn start(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-api-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let socket = base.join("api.sock");
        let process = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &base)
            .env_remove("BOLT_CGROUP_PARENT")
            .args(["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Server { base, process };
        let deadline = Instant::now() + TIMEOUT;
        while UnixStream::connect(&socket).is_err() {
            assert!(
                server.process.try_wait().unwrap().is_none(),
                "daemon exited early"
            );
            assert!(Instant::now() < deadline, "daemon did not start");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fs::metadata(socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        server
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.base.join("api.sock")).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        stream
    }

    fn request(&self, method: &str, path: &str, body: &str) -> UnixStream {
        let mut stream = self.connect();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        stream
    }

    fn call(&self, method: &str, path: &str, code: u16) -> Value {
        read_reply(self.request(method, path, ""), code)
    }

    fn launch(&self, argv: &[&str]) -> String {
        let path = self.create(argv, json!({"NetworkMode":"none"}));
        self.call("POST", &format!("{path}/start"), 204);
        path
    }

    fn create(&self, argv: &[&str], host: Value) -> String {
        let body = json!({"Image":"demo","Cmd":argv,"HostConfig":host});
        let create = self.request("POST", "/v1.44/containers/create", &body.to_string());
        let result = read_reply(create, 201);
        format!("/containers/{}", result["Id"].as_str().unwrap())
    }

    fn shutdown(&mut self) {
        // SAFETY: the server child remains ours until try_wait below.
        assert_eq!(
            unsafe { libc::kill(self.process.id() as _, libc::SIGTERM) },
            0
        );
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(Instant::now() < deadline, "daemon did not shut down");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn read_reply(mut stream: UnixStream, status: u16) -> Value {
    let mut data = String::new();
    stream.read_to_string(&mut data).unwrap();
    assert!(data.starts_with(&format!("HTTP/1.1 {status} ")), "{data}");
    let (_, body) = data.split_once("\r\n\r\n").unwrap();
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    }
}

#[test]
fn partial_clients_do_not_block_keep_alive_or_shutdown() {
    let mut server = Server::start("partial");
    let mut slow = server.connect();
    slow.write_all(
        b"POST /containers/create HTTP/1.1\r\nContent-Length: 10\r\nConnection: close\r\n\r\n{",
    )
    .unwrap();
    let mut pipeline = server.connect();
    pipeline.write_all(b"GET /version HTTP/1.1\r\n\r\nGET /v1.44/version HTTP/1.1\r\nConnection: close\r\n\r\n").unwrap();
    let mut data = String::new();
    pipeline.read_to_string(&mut data).unwrap();
    assert_eq!(data.matches("HTTP/1.1 200 OK").count(), 2, "{data}");
    assert_eq!(
        server.call("GET", "/version", 200)["Platform"]["Name"],
        "Bolt"
    );
    slow.write_all(b"         ").unwrap();
    read_reply(slow, 400);
    let mut bad = server.connect();
    bad.write_all(b"GET /version HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    read_reply(bad, 400);
    server.shutdown();
    assert!(!server.base.join("api.sock").exists());
}

#[test]
fn shutdown_preserves_replaced_socket_path() {
    let mut server = Server::start("replace");
    let path = server.base.join("api.sock");
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    server.shutdown();
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn concurrent_wait_stop_and_remove() {
    let mut server = Server::start("runtime");
    let status = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["import", "demo"])
        .arg(env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS"))
        .status()
        .unwrap();
    assert!(status.success());

    let readonly = server.create(
        &["/bin/sh", "-c", "if touch /tmp/marker; then exit 7; fi"],
        json!({"NetworkMode":"none", "ReadonlyRootfs":true}),
    );
    server.call("POST", &format!("{readonly}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{readonly}/wait"), 200)["StatusCode"],
        0
    );
    server.call("DELETE", &readonly, 204);

    // Missing cgroup delegation must fail the start, never run without a quota.
    let limited = server.create(
        &["/bin/true"],
        json!({"NetworkMode":"none", "Memory":67_108_864}),
    );
    server.call("POST", &format!("{limited}/start"), 500);
    server.call("DELETE", &limited, 204);

    for force in [false, true] {
        let long = server.launch(&["/bin/sleep", "30"]);
        // A requested alternate signal or timeout must never turn into SIGKILL.
        server.call("POST", &format!("{long}/kill?signal=HUP"), 400);
        server.call("POST", &format!("{long}/stop?t=9"), 400);
        server.call("DELETE", &format!("{long}?unknown=1"), 400);
        read_reply(server.request("POST", &format!("{long}/stop"), "{}"), 400);
        let wait = format!("{long}/wait?condition=not-running");
        let waiters = [
            server.request("POST", &wait, ""),
            server.request("POST", &wait, ""),
        ];
        // A second job must finish while both clients await the first one.
        let short = server.launch(&["/bin/sh", "-c", "exit 23"]);
        assert_eq!(
            server.call("POST", &format!("{short}/wait"), 200)["StatusCode"],
            23
        );
        server.call("DELETE", &short, 204);
        server.call("DELETE", &long, 409);
        if force {
            server.call("DELETE", &format!("{long}?force=1"), 204);
        } else {
            server.call("POST", &format!("{long}/stop"), 204);
            assert_eq!(server.call("POST", &wait, 200)["StatusCode"], 137);
            server.call("DELETE", &long, 204);
        }
        for waiter in waiters {
            assert_eq!(read_reply(waiter, 200)["StatusCode"], 137);
        }
        server.call("POST", &wait, 404);
    }
    // A flood of pending waits must not starve the control connection.
    let long = server.launch(&["/bin/sleep", "30"]);
    let path = format!("{long}/wait");
    let waiters = (0..96)
        .map(|_| server.request("POST", &path, ""))
        .collect::<Vec<_>>();
    // A version response fences the earlier connections before the next wait.
    server.call("GET", "/version", 200);
    server.call("POST", &path, 503);
    server.call("POST", &format!("{long}/stop"), 204);
    for waiter in waiters {
        assert_eq!(read_reply(waiter, 200)["StatusCode"], 137);
    }
    server.launch(&["/bin/sleep", "30"]);
    server.shutdown();
}

// Block a first use on the same advisory tag lock held by a real importer.
// The intentionally incomplete source will fail locally if we release the
// lock without publishing. This exercises both paths without crane or a VM.
fn block_pull(server: &Server, tag: &str) -> fs::File {
    use std::os::fd::AsRawFd;
    let locks = server.base.join("pull-locks");
    let pending = server.base.join("pending");
    fs::create_dir_all(&locks).unwrap();
    fs::create_dir_all(&pending).unwrap();
    let lock = fs::File::create_new(locks.join(tag)).unwrap();
    // SAFETY: keep the descriptor alive until the test publishes or aborts.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    fs::write(pending.join(tag), "docker-archive:").unwrap();
    lock
}

fn pending_pulls(server: &Server) -> usize {
    fs::read_dir(&server.base)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".pull-")
        })
        .count()
}

#[test]
fn deferred_pulls_are_bounded_shared_and_cancellable() {
    let mut server = Server::start("pulls");
    let demo = block_pull(&server, "demo");
    let broken = block_pull(&server, "broken");
    let _third = block_pull(&server, "third");
    let _fourth = block_pull(&server, "fourth");
    let _fifth = block_pull(&server, "fifth");

    // An invalid job must never start the deferred pull.
    let bad = r#"{"Image":"demo","Cmd":[""],"HostConfig":{"NetworkMode":"none"}}"#;
    read_reply(server.request("POST", "/containers/create", bad), 400);
    assert_eq!(pending_pulls(&server), 0);

    let inspect = server.request("GET", "/images/demo/json", "");
    let mut pipeline = server.connect();
    let job = r#"{"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}}"#;
    write!(pipeline, "POST /containers/create HTTP/1.1\r\nContent-Length: {}\r\n\r\n{job}GET /version HTTP/1.1\r\nConnection: close\r\n\r\n", job.len()).unwrap();
    server.call("GET", "/version", 200);
    assert_eq!(pending_pulls(&server), 1, "same tag should share one pull");

    let failure = server.request("GET", "/images/broken/json", "");
    let _third_client = server.request("GET", "/images/third/json", "");
    let _fourth_client = server.request("GET", "/images/fourth/json", "");
    server.call("GET", "/version", 200);
    assert_eq!(pending_pulls(&server), 4);
    server.call("GET", "/images/fifth/json", 503);

    // Model another writer completing its atomic import while holding the lock.
    let digest = "a".repeat(64);
    fs::create_dir_all(server.base.join("images").join(&digest)).unwrap();
    fs::create_dir(server.base.join("layers")).unwrap();
    fs::create_dir(server.base.join("tags")).unwrap();
    fs::write(server.base.join("layers").join(&digest), &digest).unwrap();
    fs::write(server.base.join("tags/demo"), &digest).unwrap();
    fs::remove_file(server.base.join("pending/demo")).unwrap();
    drop(demo);
    assert_eq!(read_reply(inspect, 200)["Id"], format!("sha256:{digest}"));
    let mut responses = String::new();
    pipeline.read_to_string(&mut responses).unwrap();
    assert!(responses.starts_with("HTTP/1.1 201 Created"), "{responses}");
    assert_eq!(responses.matches("HTTP/1.1 201 Created").count(), 1);
    assert_eq!(responses.matches("HTTP/1.1 200 OK").count(), 1);

    fs::write(server.base.join("layers").join(&digest), "bad").unwrap();
    server.call("GET", "/images/demo/json", 500);
    drop(broken);
    read_reply(failure, 500);
    assert!(server.base.join("pending/broken").exists());
    server.call("GET", "/images/broken/json", 500);
    assert_eq!(pending_pulls(&server), 2);
    server.shutdown();
    assert_eq!(pending_pulls(&server), 0);
    assert!(!server.base.join("api.sock").exists());
}
