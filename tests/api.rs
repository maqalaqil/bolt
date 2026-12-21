//! The socket tests run without user namespaces. Lifecycle tests additionally
//! need BOLT_TEST_ROOTFS and support for launching rootless containers.
#[path = "api/addresses.rs"]
mod addresses;
#[path = "api/build.rs"]
mod build;
#[path = "api/clients.rs"]
mod clients;
mod common;
#[path = "api/connect.rs"]
mod connect;
#[path = "api/docker_flow.rs"]
mod docker_flow;
#[path = "api/durable.rs"]
mod durable;
#[path = "api/events.rs"]
mod events;
#[path = "api/files.rs"]
mod files;
#[path = "api/filters.rs"]
mod filters;
#[path = "api/health.rs"]
mod health;
#[path = "api/held.rs"]
mod held;
#[path = "api/image_list.rs"]
mod image_list;
#[path = "api/image_metadata.rs"]
mod image_metadata;
#[path = "api/import.rs"]
mod import;
#[path = "api/info.rs"]
mod info;
#[path = "api/init.rs"]
mod init;
#[path = "api/isolation.rs"]
mod isolation;
#[path = "api/labels.rs"]
mod labels;
#[path = "api/leftover.rs"]
mod leftover;
#[path = "api/limits.rs"]
mod limits;
#[path = "api/log_timestamps.rs"]
mod log_timestamps;
#[path = "api/mounts.rs"]
mod mounts;
#[path = "api/moving.rs"]
mod moving;
#[path = "api/networks.rs"]
mod networks;
#[path = "api/offline.rs"]
mod offline;
#[path = "api/outbound.rs"]
mod outbound;
#[path = "api/policy.rs"]
mod policy;
#[path = "common/port.rs"]
mod port;
#[path = "api/ports.rs"]
mod ports;
#[path = "api/primary.rs"]
mod primary;
#[path = "api/prune.rs"]
mod prune;
#[path = "api/publish.rs"]
mod publish;
#[path = "api/refusal.rs"]
mod refusal;
#[path = "api/relay.rs"]
mod relay;
#[path = "api/restart.rs"]
mod restart;
#[path = "api/security.rs"]
mod security;
#[path = "api/share.rs"]
mod share;
#[path = "api/signals.rs"]
mod signals;
#[path = "api/stored_logs.rs"]
mod stored_logs;
#[path = "api/terminal.rs"]
mod terminal;
#[path = "common/tty.rs"]
mod tty;
#[path = "api/users.rs"]
mod users;
#[path = "api/volume_options.rs"]
mod volume_options;
#[path = "api/volumes.rs"]
mod volumes;

use serde_json::{json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::fd::AsRawFd,
    os::unix::{fs::DirBuilderExt, fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

fn docker_command(server: &Server, args: &[&str]) -> Option<Command> {
    // Force the test socket and an empty home, ignoring any user context,
    // credentials, plugins or daemon settings on this host.
    let mut cli = Command::new(env::var_os("BOLT_TEST_DOCKER_CLI")?);
    cli.env_clear()
        .env("HOME", &server.base)
        .env("PATH", "/usr/bin:/bin")
        .arg("-H")
        .arg(format!("unix://{}", server.base.join("api.sock").display()))
        .args(args);
    Some(cli)
}

/// Tell whether the server or the client, with its plugins, does not go on.
/// The server's own helpers: one writes the container records once there is
/// one to write and then stays, another deletes files and waits for the disk.
/// Neither is a container.
fn server_helper(pid: &str) -> bool {
    let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let command = String::from_utf8_lossy(&command);
    command.contains("__records") || command.contains("__reclaim")
}

fn stalled(server: &Server, client: &Child) -> String {
    let describe = |pid: &str| {
        let read = |name| fs::read_to_string(format!("/proc/{pid}/{name}")).unwrap_or_default();
        let command = read("cmdline").replace('\0', " ");
        format!("{pid} {command}: {} {}\n", read("wchan"), read("syscall"))
    };
    let answers = UnixStream::connect(server.base.join("api.sock")).and_then(|mut stream| {
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.write_all(b"GET /_ping HTTP/1.1\r\n\r\n")?;
        stream.read(&mut [0; 64])
    });
    let mut report = format!(
        "ping: {answers:?}\n{}",
        describe(&server.process.id().to_string())
    );
    let client = client.id().to_string();
    report += &describe(&client);
    for task in fs::read_dir(format!("/proc/{client}/task"))
        .into_iter()
        .flatten()
    {
        let children = task.unwrap().path().join("children");
        for pid in fs::read_to_string(children)
            .unwrap_or_default()
            .split_whitespace()
        {
            report += &describe(pid);
        }
    }
    report
}

// These commands produce only a few lines. Bound the wait so a failed
// foreground attach cannot leave the test runner blocked on Docker.
fn docker(server: &Server, args: &[&str]) -> String {
    let mut child = tty::Client(
        docker_command(server, args)
            .unwrap()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let status = child
        .wait()
        .unwrap_or_else(|| panic!("Docker stalled: {args:?}\n{}", stalled(server, &child.0)));
    let mut err = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert!(status.success(), "{args:?}: {err}");
    let mut out = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    out
}

struct Server {
    base: PathBuf,
    process: Child,
}

impl Server {
    fn start(name: &str) -> Self {
        Self::start_options(name, &[])
    }
    fn start_options(name: &str, options: &[&str]) -> Self {
        Self::start_with(name, options, &[])
    }
    fn start_with(name: &str, options: &[&str], environment: &[(&str, &str)]) -> Self {
        static SWEEP: std::sync::Once = std::sync::Once::new();
        SWEEP.call_once(remove_abandoned_stores);
        let base = env::temp_dir().join(format!("bolt-api-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let mut command = Self::command(&base, options);
        let process = command.envs(environment.iter().copied()).spawn().unwrap();
        let mut server = Server { base, process };
        server.await_socket();
        server
    }

    fn spawn(base: &Path, options: &[&str]) -> Child {
        Self::command(base, options).spawn().unwrap()
    }

    fn command(base: &Path, options: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .env("BOLT_HOME", base)
            .env_remove("BOLT_CGROUP_PARENT")
            .args(["serve", "--socket"])
            .arg(base.join("api.sock"))
            .args(options)
            .stdin(Stdio::null());
        command
    }

    fn await_socket(&mut self) {
        let socket = self.base.join("api.sock");
        let deadline = Instant::now() + TIMEOUT;
        while UnixStream::connect(&socket).is_err() {
            assert!(
                self.process.try_wait().unwrap().is_none(),
                "daemon exited early"
            );
            assert!(Instant::now() < deadline, "daemon did not start");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fs::metadata(socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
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
        // Shown only if the test fails.
        println!("{method} {path}");
        read_reply(self.request(method, path, ""), code)
    }

    fn launch(&self, argv: &[&str]) -> String {
        let path = self.create(argv, json!({"NetworkMode":"none"}));
        self.call("POST", &format!("{path}/start"), 204);
        path
    }

    fn create(&self, argv: &[&str], host: Value) -> String {
        self.create_body(&json!({"Image":"demo","Cmd":argv,"HostConfig":host}))
    }

    fn create_body(&self, body: &Value) -> String {
        let create = self.request("POST", "/v1.44/containers/create", &body.to_string());
        let result = read_reply(create, 201);
        format!("/containers/{}", result["Id"].as_str().unwrap())
    }

    // Receipt of the headers fences the subscription before another client
    // starts, renames or removes the job.
    fn next_exit(&self, job: &str) -> UnixStream {
        self.subscribe(job, "next-exit")
    }

    fn subscribe(&self, job: &str, condition: &str) -> UnixStream {
        let mut waiting = self.request("POST", &format!("{job}/wait?condition={condition}"), "");
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            waiting.read_exact(&mut byte).unwrap();
            header.push(byte[0]);
        }
        assert!(header.starts_with(b"HTTP/1.1 200 OK\r\n"));
        waiting
    }

    fn shutdown(&mut self) {
        let started = Instant::now();
        loop {
            // A repeated signal ends the time that containers have to stop.
            // SAFETY: the server child remains ours until try_wait below.
            assert_eq!(
                unsafe { libc::kill(self.process.id() as _, libc::SIGTERM) },
                0
            );
            if let Some(status) = self.process.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                println!("the daemon stopped after {:?}", started.elapsed());
                break;
            }
            assert!(started.elapsed() < TIMEOUT, "daemon did not shut down");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        remove_store(&self.base);
    }
}

/// Delete a test store, also the parts that only the kernel can read, such
/// as the `work/work` folder of an overlay. Each store holds about 27 MB.
fn remove_store(base: &Path) {
    // A helper of the server may still delete or create files here, so that
    // both come across entries that the other one has just changed.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match fs::remove_dir_all(base) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) if Instant::now() >= deadline => {
                eprintln!("cannot delete {base:?}: {e}");
                return;
            }
            Err(_) => {
                open_folders(base);
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn open_folders(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(path).into_iter().flatten().flatten() {
        open_folders(&entry.path());
    }
}

/// Stores of earlier test runs whose process was killed before it could
/// delete them. The process ID is the last part of the name.
fn remove_abandoned_stores() {
    let Ok(entries) = fs::read_dir(env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|name| name.starts_with("bolt-api-"))
            .and_then(|name| name.rsplit('-').next())
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        let ours = entry.metadata().is_ok_and(|m| {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: getuid has no preconditions.
            m.uid() == unsafe { libc::getuid() }
        });
        if ours && !Path::new(&format!("/proc/{pid}")).exists() {
            remove_store(&entry.path());
        }
    }
}

/// Close a listener and wait until its port is free. A process that another
/// test starts at this moment keeps a copy until its exec.
fn release_port(listener: std::net::TcpListener) {
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let local = format!("0100007F:{port:04X}");
    let deadline = Instant::now() + TIMEOUT;
    let listening = || {
        let sockets = fs::read_to_string("/proc/net/tcp").unwrap();
        sockets.lines().any(|line| {
            let mut fields = line.split_ascii_whitespace().skip(1);
            fields.next() == Some(&local) && fields.nth(1) == Some("0A")
        })
    };
    while listening() {
        assert!(Instant::now() < deadline, "port {port} is still open");
        thread::sleep(Duration::from_millis(1));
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
    // A connect can complete in the kernel before the daemon has recorded
    // its socket inode. Replace the path only after it has served a request.
    server.call("GET", "/version", 200);
    let path = server.base.join("api.sock");
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    server.shutdown();
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn concurrent_wait_stop_and_remove() {
    let mut server = Server::without_cgroups("runtime");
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
        // A malformed signal or timeout must never turn into SIGKILL.
        server.call("POST", &format!("{long}/kill?signal=not-a-signal"), 400);
        server.call("POST", &format!("{long}/stop?t=oops"), 400);
        server.call("DELETE", &format!("{long}?unknown=1"), 400);
        let stop = format!("{long}/stop?t=5");
        read_reply(server.request("POST", &stop, r#"{"t":0}"#), 400);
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
            server.call("POST", &format!("{long}/stop?t=1"), 204);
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
    // No speculative success header may escape for a refused early wait.
    server.call("POST", &format!("{path}?condition=next-exit"), 503);
    // Log followers have a process and a limit of their own.
    drop(server.follow(&long, "stdout=1"));
    server.call("POST", &format!("{long}/stop?t=1"), 204);
    for waiter in waiters {
        assert_eq!(read_reply(waiter, 200)["StatusCode"], 137);
    }
    server.launch(&["/bin/sleep", "30"]);
    server.shutdown();
}

// Block a first use on the same advisory tag lock held by a real importer.
// The intentionally incomplete source will fail locally if we release the
// lock without publishing. This exercises both paths without a network or a VM.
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

// A concurrent test can fork while a lock is held and inherit its open
// file description until exec. Closing our copy alone would then race
// the next request. Unlock explicitly before checking immediate reuse.
fn release_lock(file: fs::File) {
    use std::os::fd::AsRawFd;
    // SAFETY: file owns the descriptor throughout flock.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) }, 0);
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
    let named = "/containers/create?name=deferred";
    let waiting = server.request("POST", named, job);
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
    // A pending create cannot reserve a name or overwrite a record that
    // claimed the name while the shared image pull was blocked.
    fs::write(server.base.join("tags/local"), &digest).unwrap();
    let local = read_reply(
        server.request("POST", named, &job.replace("demo", "local")),
        201,
    );
    fs::write(server.base.join("tags/demo"), &digest).unwrap();
    fs::remove_file(server.base.join("pending/demo")).unwrap();
    release_lock(demo);
    read_reply(waiting, 409);
    assert_eq!(
        server.call("GET", "/containers/deferred/json", 200)["Id"],
        local["Id"]
    );
    assert_eq!(read_reply(inspect, 200)["Id"], format!("sha256:{digest}"));
    let mut responses = String::new();
    pipeline.read_to_string(&mut responses).unwrap();
    assert!(responses.starts_with("HTTP/1.1 201 Created"), "{responses}");
    assert_eq!(responses.matches("HTTP/1.1 201 Created").count(), 1);
    assert_eq!(responses.matches("HTTP/1.1 200 OK").count(), 1);

    fs::write(server.base.join("layers").join(&digest), "bad").unwrap();
    server.call("GET", "/images/demo/json", 500);
    release_lock(broken);
    read_reply(failure, 500);
    assert!(server.base.join("pending/broken").exists());
    server.call("GET", "/images/broken/json", 500);
    assert_eq!(pending_pulls(&server), 2);
    server.shutdown();
    assert_eq!(pending_pulls(&server), 0);
    assert!(!server.base.join("api.sock").exists());
}

impl Server {
    fn with_demo(name: &str) -> Self {
        Self::with_demo_options(name, &[])
    }
    fn with_demo_options(name: &str, options: &[&str]) -> Self {
        Self::start_options(name, options).import_demo()
    }
    /// Every limit fails, because this directory is not a cgroup.
    fn without_cgroups(name: &str) -> Self {
        Self::start_with(name, &[], &[("BOLT_CGROUP_PARENT", "/tmp")]).import_demo()
    }
    fn import_demo(self) -> Self {
        let status = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &self.base)
            .args(["import", "demo"])
            .arg(env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS"))
            .status()
            .unwrap();
        assert!(status.success());
        self
    }

    fn pull_configured(&self, config: Value) {
        let image = self.base.join("configured.tar");
        common::archive(&image, config);
        let status = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &self.base)
            .arg("pull")
            .arg(format!("docker-archive:{}", image.display()))
            .arg("configured")
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn follow(&self, path: &str, flags: &str) -> BufReader<UnixStream> {
        let request = self.request("GET", &format!("{path}/logs?follow=1&{flags}"), "");
        let mut reader = BufReader::new(request);
        let mut header = String::new();
        while !header.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        }
        assert!(header.starts_with("HTTP/1.1 200 OK"), "{header}");
        assert!(header.contains("Transfer-Encoding: chunked"));
        assert!(header.contains("Content-Type: application/vnd.docker.multiplexed-stream"));
        reader
    }

    fn logs(&self, path: &str, flags: &str, truncated: bool) -> [Vec<u8>; 2] {
        let mut raw = Vec::new();
        self.request("GET", &format!("{path}/logs?{flags}"), "")
            .read_to_end(&mut raw)
            .unwrap();
        let split = raw.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
        let header = std::str::from_utf8(&raw[..split]).unwrap();
        let data = &raw[split + 4..];
        assert!(header.starts_with("HTTP/1.1 200 OK"), "{header}");
        assert!(header.contains("Content-Type: application/vnd.docker.multiplexed-stream"));
        assert!(header.contains(&format!("X-Bolt-Logs-Truncated: {truncated}")));
        assert!(header.contains(&format!("Content-Length: {}", data.len())));
        demux(data)
    }
}

impl Server {
    fn exec_create(&self, owner: &str, options: Value) -> String {
        let mut response = String::new();
        self.request("POST", &format!("{owner}/exec"), &options.to_string())
            .read_to_string(&mut response)
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 201 "), "{response}");
        let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        format!("/exec/{}", body["Id"].as_str().unwrap())
    }

    fn exec_start(&self, id: &str) -> UnixStream {
        self.upgrade(
            &format!("{id}/start"),
            r#"{"Detach":false,"Tty":false}"#,
            101,
        )
    }

    fn upgrade(&self, path: &str, body: &str, status: u16) -> UnixStream {
        let mut stream = self.connect();
        write!(stream, "POST /v1.44{path} HTTP/1.1\r\nContent-Length: {}\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n{body}",body.len()).unwrap();
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            header.push(byte[0]);
        }
        let header = String::from_utf8(header).unwrap();
        assert!(
            header.starts_with(&format!("HTTP/1.1 {status} "))
                && (status != 101 || header.contains("Upgrade: tcp")),
            "{header}"
        );
        stream
    }

    fn exec_wait(&self, id: &str) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let result = self.call("GET", &format!("{id}/json"), 200);
            if result["Running"] == false {
                return result;
            }
            assert!(Instant::now() < deadline, "exec did not finish: {result}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn read_chunk(reader: &mut BufReader<UnixStream>) -> Vec<u8> {
    let mut header = String::new();
    reader.read_line(&mut header).unwrap();
    let length = usize::from_str_radix(header.trim_end(), 16).unwrap();
    let mut data = vec![0; length];
    reader.read_exact(&mut data).unwrap();
    let mut end = [0; 2];
    reader.read_exact(&mut end).unwrap();
    assert_eq!(end, *b"\r\n");
    data
}

fn finish_log(mut reader: BufReader<UnixStream>) -> [Vec<u8>; 2] {
    let mut data = Vec::new();
    loop {
        let chunk = read_chunk(&mut reader);
        if chunk.is_empty() {
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
            return demux(&data);
        }
        data.extend(chunk);
    }
}

fn demux(mut data: &[u8]) -> [Vec<u8>; 2] {
    let mut channels = [Vec::new(), Vec::new()];
    while !data.is_empty() {
        assert_eq!(&data[1..4], b"\0\0\0");
        let size = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
        channels[data[0] as usize - 1].extend_from_slice(&data[8..8 + size]);
        data = &data[8 + size..];
    }
    channels
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn api_exec_status_output_reaping_and_cleanup() {
    let mut server = Server::with_demo("exec");
    let owner = server.create_body(&json!({
        "Image":"demo", "Cmd":["/bin/sleep", "60"], "Env":["MSG=base", "KEEP=ok"],
        "WorkingDir":"/tmp", "HostConfig":{"NetworkMode":"none"}
    }));
    let create = format!("{owner}/exec");
    let body = r#"{"Cmd":["/bin/true"]}"#;
    read_reply(server.request("POST", &create, body), 409);
    read_reply(
        server.request("POST", "/containers/missing/exec", body),
        404,
    );
    read_reply(
        server.request("POST", &format!("{create}?tty=1"), body),
        400,
    );
    server.call("POST", &format!("{owner}/start"), 204);
    let id = server.exec_create(&owner, json!({
        "Cmd":["/bin/sh","-ec", r#"printf '%s:%s:%s' "$MSG" "$KEEP" "$PWD" > /tmp/written; cat /tmp/written; echo warning >&2; exit 23"#],
        "Env":["MSG=changed"],"WorkingDir":"/etc", "AttachStdout":true, "AttachStderr":true
    }));
    let inspect = format!("{id}/json");
    let start = format!("{id}/start");
    let created = server.call("GET", &inspect, 200);
    assert_eq!(created["Running"], false);
    assert!(created["ExitCode"].is_null());
    assert_eq!(created["ProcessConfig"]["entrypoint"], "/bin/sh");
    assert_eq!(
        created["ContainerID"],
        owner.strip_prefix("/containers/").unwrap()
    );
    // A start with "Tty":true would only change the framing, as in Docker.
    for bad in [r#"{"Extra":true}"#, r#"{"Detach":"true"}"#] {
        read_reply(server.request("POST", &start, bad), 400);
    }
    let mut data = Vec::new();
    let mut stream = server.exec_start(&id);
    // A client may close its write half while still reading all output.
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    stream.read_to_end(&mut data).unwrap();
    assert_eq!(
        demux(&data),
        [b"changed:ok:/etc".to_vec(), b"warning\n".to_vec()]
    );
    let inspected = server.call("GET", &inspect, 200);
    assert_eq!(inspected["ExitCode"], 23);
    assert_eq!(inspected["Running"], false);
    read_reply(server.request("POST", &start, "{}"), 409);
    let long = server.exec_create(&owner,json!({
        "Cmd":["/bin/sh","-ec",r#"test "$MSG:$PWD" = base:/tmp && test "$(cat written)" = changed:ok:/etc && head -c 1048576 /dev/zero && echo done >&2"#],
        "AttachStdout":true, "AttachStderr":true
    }));
    let mut stream = server.exec_start(&long);
    // A command offering more data than the socket can hold cannot block
    // concurrent inspection, even when its client has not started reading.
    assert_eq!(
        server.call("GET", &format!("{owner}/json"), 200)["State"]["Running"],
        true
    );
    data.clear();
    stream.read_to_end(&mut data).unwrap();
    assert_eq!(demux(&data), [vec![0; 1048576], b"done\n".to_vec()]);
    assert_eq!(server.exec_wait(&long)["ExitCode"], 0);
    // Plain HTTP clients can use an EOF-delimited response without an
    // Upgrade handshake. A descendant keeping stdout open cannot delay EOF.
    let plain = server.exec_create(
        &owner,
        json!({
            "Cmd":["sh", "-ec", "sleep 45 & echo ordinary; echo warning >&2"],
            "AttachStdout":true
        }),
    );
    let mut data = Vec::new();
    server
        .request("POST", &format!("{plain}/start"), "{}")
        .read_to_end(&mut data)
        .unwrap();
    let split = data.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
    let headers = std::str::from_utf8(&data[..split]).unwrap();
    assert!(headers.starts_with("HTTP/1.1 200 OK") && headers.contains("Connection: close"));
    assert_eq!(
        demux(&data[split + 4..]),
        [b"ordinary\n".to_vec(), Vec::new()]
    );
    assert_eq!(server.exec_wait(&plain)["ExitCode"], 0);
    let background = server.exec_create(&owner, json!({"Cmd":["/bin/sh", "-ec", "exit 9"]}));
    read_reply(
        server.request("POST", &format!("{background}/start"), r#"{"Detach":true}"#),
        200,
    );
    assert_eq!(server.exec_wait(&background)["ExitCode"], 9);
    assert_eq!(
        server.logs(&owner, "stdout=1&stderr=1", false),
        [Vec::<u8>::new(), Vec::new()]
    );
    let blocked = || {
        server.exec_create(
            &owner,
            json!({"Cmd":["/bin/sleep","30"],"AttachStdout":true}),
        )
    };
    let abandoned = blocked();
    drop(server.exec_start(&abandoned));
    assert!(server.exec_wait(&abandoned)["ExitCode"].as_i64().unwrap() > 0);
    let busy = blocked();
    let mut waiting = server.exec_start(&busy);
    assert_eq!(
        server.call("GET", &format!("{busy}/json"), 200)["Running"],
        true
    );
    server.call("POST", &format!("{owner}/stop?t=1"), 204);
    assert_eq!(waiting.read(&mut [0]).unwrap(), 0);
    assert!(server.exec_wait(&busy)["ExitCode"].as_i64().unwrap() > 0);
    read_reply(server.request("POST", &create, body), 409);
    server.call("DELETE", &owner, 204);
    server.call("GET", &inspect, 404);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn image_defaults_overrides_and_pinned_identity() {
    let mut server = Server::with_demo("defaults");
    let create = |image: &str, mut options: Value| {
        options["Image"] = json!(image);
        options["HostConfig"] = json!({"NetworkMode":"none"});
        options
    };
    for options in [json!({}), json!({"Cmd":null}), json!({"Cmd":[]})] {
        let body = create("demo", options);
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));

    let defaults = json!({
        "Entrypoint":["/bin/sh","-c"], "Cmd":["echo \"$MESSAGE:$PWD\""],
        "Env":["MESSAGE=image","OTHER=kept"], "WorkingDir":"/tmp"
    });
    server.pull_configured(defaults.clone());
    let image = server.call("GET", "/v1.44/images/configured/json", 200);
    for field in ["Entrypoint", "Cmd", "Env", "WorkingDir"] {
        assert_eq!(image["Config"][field], defaults[field]);
    }
    let run = |path: &str, expected: &[u8]| {
        server.call("POST", &format!("{path}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("{path}/wait"), 200)["StatusCode"],
            0
        );
        assert_eq!(server.logs(path, "stdout=1", false)[0], expected);
        server.call("DELETE", path, 204);
    };
    let configured = |options| server.create_body(&create("configured", options));
    let pinned = configured(json!({}));
    let inspect = server.call("GET", &format!("{pinned}/json"), 200);
    assert_eq!(inspect["Image"], image["Id"]);
    assert_eq!(inspect["Path"], "/bin/sh");
    assert_eq!(inspect["Args"], json!(["-c", "echo \"$MESSAGE:$PWD\""]));
    for field in ["Entrypoint", "Cmd", "Env", "WorkingDir"] {
        assert_eq!(inspect["Config"][field], defaults[field]);
    }
    run(
        &configured(json!({"Cmd":null,"Entrypoint":null})),
        b"image:/tmp\n",
    );
    let changed = configured(json!({
        "Cmd":["echo \"$MESSAGE:$OTHER:$PWD\""], "Env":["MESSAGE=request"], "WorkingDir":"/"
    }));
    let inspect = server.call("GET", &format!("{changed}/json"), 200);
    assert_eq!(inspect["Config"]["Entrypoint"], defaults["Entrypoint"]);
    assert_eq!(
        inspect["Config"]["Env"],
        json!(["MESSAGE=request", "OTHER=kept"])
    );
    assert_eq!(
        inspect["Config"]["Cmd"],
        json!(["echo \"$MESSAGE:$OTHER:$PWD\""])
    );
    assert_eq!(inspect["Config"]["WorkingDir"], "/");
    run(&changed, b"request:kept:/\n");

    let replaced = configured(json!({"Entrypoint":["/bin/echo","replacement"]}));
    let inspect = server.call("GET", &format!("{replaced}/json"), 200);
    assert_eq!(
        inspect["Config"]["Entrypoint"],
        json!(["/bin/echo", "replacement"])
    );
    assert_eq!(inspect["Config"]["Cmd"], Value::Null);
    run(&replaced, b"replacement\n");
    let cleared = configured(json!({"Entrypoint":[""],"Cmd":["/bin/echo","$MESSAGE"]}));
    let inspect = server.call("GET", &format!("{cleared}/json"), 200);
    assert_eq!(inspect["Config"]["Entrypoint"], Value::Null);
    assert_eq!(inspect["Config"]["Cmd"], json!(["/bin/echo", "$MESSAGE"]));
    run(&cleared, b"$MESSAGE\n");

    // Reuse the same filesystem with new defaults before starting the first job.
    server.pull_configured(json!({"Entrypoint":["/bin/echo"],"Cmd":["/bin/echo","new"]}));
    let updated = server.call("GET", "/images/configured/json", 200);
    assert_eq!(updated["RootFS"], image["RootFS"]);
    assert_ne!(updated["Id"], image["Id"]);
    let rows = server.call("GET", "/containers/json?all=1", 200);
    assert_eq!(rows[0]["ImageID"], image["Id"]);
    assert_eq!(
        server.call("GET", &format!("{pinned}/json"), 200)["Image"],
        image["Id"]
    );
    run(&pinned, b"image:/tmp\n");
    run(&configured(json!({"Entrypoint":[]})), b"new\n");

    // A command override must never override the image user's privileges.
    server.pull_configured(json!({"User":"1001","Cmd":["/bin/true"]}));
    let options = json!({"Entrypoint":["/usr/bin/id", "-u"]});
    if env::var("BOLT_TEST_USERMAP").as_deref() == Ok("1") {
        run(&configured(options), b"1001\n");
    }
    server.pull_configured(json!({"User":"a:b:c","Cmd":["/bin/true"]}));
    let body = create("configured", json!({"Entrypoint":["/bin/true"]}));
    let error = read_reply(
        server.request("POST", "/containers/create", &body.to_string()),
        400,
    );
    assert!(error["message"].as_str().unwrap().contains("USER"));
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    server.shutdown();
}

#[test]
fn negotiate_and_reject_unsupported_queries() {
    let mut server = Server::start("ping");
    for (method, expected) in [("HEAD", ""), ("GET", "OK")] {
        let mut response = String::new();
        server
            .request(method, "/_ping", "")
            .read_to_string(&mut response)
            .unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200 OK"));
        assert!(headers.contains("API-Version: 1.44"));
        assert_eq!(body, expected);
    }
    assert_eq!(
        server.call("GET", "/v1.44/containers/json?all=1", 200),
        json!([])
    );
    for path in [
        "/containers/json?all=0&all=1",
        "/containers/json?filters=oops",
        "/containers/json?size=1",
        "/containers/json?limit=x",
        "/containers/json?limit=1.5",
    ] {
        server.call("GET", path, 400);
    }
    // The Python SDK lists with limit=-1, which Docker reads as no limit.
    let python = "/containers/json?limit=-1&all=1&size=0&trunc_cmd=0";
    assert_eq!(server.call("GET", python, 200), json!([]));
    server.shutdown();
}

#[test]
fn validate_container_names_before_image_lookup() {
    let mut server = Server::start("name-query");
    let job = r#"{"Image":"absent","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}}"#;
    let create = |query: &str, status| {
        let path = format!("/v1.44/containers/create?{query}");
        read_reply(server.request("POST", &path, job), status);
    };
    for invalid in [
        "name=x",
        "name=-bad",
        "name=../bad",
        "name=//bad",
        "name=a%2Fb",
        "name=a+b",
        "name=a%00b",
        "name=bad%2",
        "name=bad%zz",
        "name=%252Fdouble",
        "name=left%26name%3Dright",
        "name=left&name=right",
        "name=left&other=right",
        "name=0123456789ab",
        "name=bolt-0123456789ab",
    ] {
        create(invalid, 400);
    }
    create(&format!("name={}", "a".repeat(129)), 400);
    create(&format!("name={}", "z".repeat(128)), 404);
    create("name=xy", 404);
    // Docker generates a name for an empty one.
    create("name=", 404);
    create("name=%2f%41bc", 404);
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn named_container_rename_keeps_waiters_and_exec_bound_to_the_original_id() {
    let mut server = Server::with_demo("name-lifecycle");
    let create = "/v1.44/containers/create?name=Task_1.blue";
    let job = r#"{"Image":"demo","Cmd":["/bin/sleep","60"],"HostConfig":{"NetworkMode":"none"}}"#;
    let created = read_reply(server.request("POST", create, job), 201);
    let id = created["Id"].as_str().unwrap();
    let first = "/containers/Task_1.blue";
    let second = "/containers/Task-2";
    let inspect = server.call("GET", &format!("{first}/json"), 200);
    assert_eq!(inspect["Id"], id);
    assert_eq!(inspect["Name"], "/Task_1.blue");
    assert_eq!(
        server.call("GET", "/containers/json?all=1", 200)[0]["Names"],
        json!(["/Task_1.blue"])
    );
    server.call("GET", "/containers/task_1.blue/json", 404);
    server.call("GET", &format!("/containers/bolt-{}/json", &id[..12]), 404);
    read_reply(
        server.request("POST", "/containers/create?name=%2FTask_1.blue", job),
        409,
    );
    let mut waiter = server.next_exit(first);
    server.call("POST", &format!("{first}/start"), 204);
    let exec = server.exec_create(first, json!({"Cmd":["/bin/sh", "-c", "exit 7"]}));
    server.call("POST", &format!("{first}/rename?name=bad+name"), 400);
    server.call("POST", &format!("{first}/rename?name=Task_1.blue"), 400);
    server.call("POST", &format!("/containers/{id}/rename?name=Task-2"), 204);
    server.call("GET", &format!("{first}/json"), 404);
    assert_eq!(server.call("GET", &format!("{second}/json"), 200)["Id"], id);
    assert_eq!(
        server.call("GET", "/containers/json", 200)[0]["Names"],
        json!(["/Task-2"])
    );

    // Immediately reassign the old name. Existing handles must continue to
    // refer to the sleeping container, including an exec that has yet to start.
    let replacement =
        r#"{"Image":"demo","Cmd":["/bin/echo","reused"],"HostConfig":{"NetworkMode":"none"}}"#;
    let other = read_reply(server.request("POST", create, replacement), 201);
    assert_ne!(other["Id"], id);
    server.call("POST", &format!("{second}/rename?name=Task_1.blue"), 409);
    read_reply(
        server.request("POST", &format!("{exec}/start"), r#"{"Detach":true}"#),
        200,
    );
    let outcome = server.exec_wait(&exec);
    assert_eq!(outcome["ContainerID"], id);
    assert_eq!(outcome["ExitCode"], 7);
    server.call("POST", &format!("{second}/stop?t=1"), 204);
    let mut payload = Vec::new();
    waiter.read_to_end(&mut payload).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["StatusCode"],
        137
    );
    read_reply(
        server.request("POST", "/containers/create?name=Task-2", job),
        409,
    );
    server.call("DELETE", second, 204);
    server.call("GET", &format!("{exec}/json"), 404);
    server.call("GET", &format!("/containers/{id}/json"), 404);
    server.call("POST", &format!("{first}/rename?name=Task-2"), 204);
    server.call("POST", &format!("{second}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{second}/wait"), 200)["StatusCode"],
        0
    );
    assert_eq!(server.logs(second, "stdout=1", false)[0], b"reused\n");
    server.call("DELETE", second, 204);
    server.call("POST", &format!("{second}/rename?name=gone"), 404);
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn list_filters_use_current_names_and_apply_before_limit() {
    let mut server = Server::with_demo("filters");
    let body = r#"{"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}}"#;
    let mut ids = Vec::new();
    for name in ["db-1", "db-2", "worker"] {
        let path = format!("/containers/create?name={name}");
        let reply = read_reply(server.request("POST", &path, body), 201);
        ids.push(reply["Id"].as_str().unwrap().to_owned());
    }
    let list = |q: &str| {
        let path = format!("/containers/json?{q}");
        let rows = server.call("GET", &path, 200);
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["Id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let by_name = "filters=%7B%22name%22%3A%5B%22%5Edb-%22%5D%7D";
    assert!(list(by_name).is_empty());
    assert_eq!(list(&format!("limit=1&{by_name}")), ids[1..2]);
    let created = "filters=%7B%22status%22%3A%5B%22created%22%5D%7D";
    assert_eq!(
        list(created),
        [ids[2].clone(), ids[1].clone(), ids[0].clone()]
    );
    server.call("POST", "/containers/db-2/rename?name=renamed", 204);
    assert_eq!(list(&format!("all=1&{by_name}")), ids[..1]);
    let id = format!(
        "all=1&filters=%7B%22id%22%3A%5B%22{}%22%5D%7D",
        &ids[1][..12]
    );
    assert_eq!(list(&id), ids[1..2]);
    for q in [
        "filters=%7B%22label%22%3A%5B%22%3Dbad%22%5D%7D",
        "filters=%7B%7D&filters=%7B%7D",
        "filters=%7B%22name%22%3A%5B%22.*%22%5D%7D",
    ] {
        server.call("GET", &format!("/containers/json?{q}"), 400);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn monitor_created_running_and_exited_jobs() {
    let mut server = Server::with_demo("monitor");
    let first = server.create(
        &["/bin/sleep", "30"],
        json!({"NetworkMode":"none","ReadonlyRootfs":true}),
    );
    let id = first.rsplit('/').next().unwrap();
    let short = &id[..12];
    let inspect = server.call("GET", &format!("/v1.44/containers/{short}/json"), 200);
    assert_eq!(inspect["Id"], id);
    assert_eq!(inspect["Name"], format!("/bolt-{short}"));
    assert_eq!(inspect["Config"]["Image"], "demo");
    assert_eq!(inspect["HostConfig"]["ReadonlyRootfs"], true);
    assert_eq!(inspect["State"]["Status"], "created");
    assert_eq!(server.call("GET", "/containers/json", 200), json!([]));
    server.call("POST", &format!("/containers/{short}/start"), 204);
    let rows = server.call("GET", "/containers/json", 200);
    assert_eq!(rows[0]["Id"], id);
    assert_eq!(rows[0]["State"], "running");
    let running = server.call("GET", &format!("/containers/bolt-{short}/json"), 200);
    assert!(running["State"]["Pid"].as_i64().unwrap() > 0);

    let second = server.launch(&[
        "/bin/sh",
        "-c",
        "printf 'one\ntwo\n'; printf 'message\n' >&2; exit 7",
    ]);
    assert_eq!(
        server.call("POST", &format!("{second}/wait"), 200)["StatusCode"],
        7
    );
    let inspect = server.call("GET", &format!("{second}/json"), 200);
    assert_eq!(inspect["State"]["Status"], "exited");
    assert_eq!(inspect["State"]["ExitCode"], 7);
    assert_eq!(inspect["State"]["Pid"], 0);
    assert_eq!(inspect["BoltLogsTruncated"], false);
    let latest = server.call("GET", "/containers/json?all=1&limit=1", 200);
    assert_eq!(latest.as_array().unwrap().len(), 1);
    assert_eq!(latest[0]["Id"], inspect["Id"]);
    assert_eq!(
        server.logs(&second, "stdout=1&stderr=1", false),
        [b"one\ntwo\n".to_vec(), b"message\n".to_vec()]
    );
    assert_eq!(
        server.logs(&second, "stdout=1&tail=1", false),
        [b"two\n".to_vec(), Vec::new()]
    );
    assert_eq!(
        server.logs(&second, "follow=1&stdout=1", false),
        [b"one\ntwo\n".to_vec(), Vec::new()]
    );
    server.call("GET", &format!("{second}/logs?follow=bad&stdout=1"), 400);
    server.call(
        "GET",
        &format!("{second}/logs?stderr=1&timestamps=bad"),
        400,
    );
    server.call("GET", &format!("{second}/json?size=1"), 400);
    server.call("DELETE", &second, 204);
    server.call("GET", &format!("{second}/logs?stdout=1"), 404);
    server.call("DELETE", &format!("/containers/{short}?force=1"), 204);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn early_wait_headers_preserve_pipelined_requests() {
    let mut server = Server::with_demo("pipelined-wait");
    let job = server.launch(&["/bin/sleep", "30"]);
    let mut conn = server.connect();
    write!(conn, "POST {job}/wait HTTP/1.1\r\nContent-Length: 0\r\n\r\nGET /version HTTP/1.1\r\nConnection: close\r\n\r\n").unwrap();
    let mut reader = BufReader::new(conn);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
    }
    assert!(headers.contains("Transfer-Encoding: chunked"));
    // A graceful stop can return 143 before escalation. Use a known signal
    // so the pipelined wait must report exactly 128 + SIGKILL.
    server.call("POST", &format!("{job}/kill?signal=KILL"), 204);
    let status: Value = serde_json::from_slice(&read_chunk(&mut reader)).unwrap();
    assert_eq!(status["StatusCode"], 137);
    assert!(read_chunk(&mut reader).is_empty());
    let mut next = String::new();
    reader.read_to_string(&mut next).unwrap();
    assert!(next.starts_with("HTTP/1.1 200 OK") && next.contains("BoltVersion"));
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn auto_remove_releases_waiters_and_names_on_exit_cancel_and_failed_start() {
    let mut server = Server::without_cgroups("auto-remove");
    let name = "/containers/reusable";
    for (action, expected) in [("fail", 125), ("run", 13), ("cancel", 125), ("run", 13)] {
        let mut host = json!({"NetworkMode":"none","AutoRemove":true});
        if action == "fail" {
            // This daemon deliberately has no delegated cgroup.
            host["Memory"] = json!(67_108_864);
        }
        let job = server.create(
            &["/bin/sh", "-ec", "printf out; printf err >&2; exit 13"],
            host,
        );
        server.call("POST", &format!("{job}/rename?name=reusable"), 204);
        assert_eq!(
            server.call("GET", &format!("{job}/json"), 200)["HostConfig"]["AutoRemove"],
            true
        );
        let mut waiters = [server.next_exit(&job), server.subscribe(name, "removed")];
        let mut output = server.upgrade(&format!("{name}/attach?stdout=1&stream=1"), "", 101);
        // Reject unsupported modes without switching protocols or starting.
        for flags in [
            "stdout=1",
            "stdout=1&stream=1&stdin=1",
            "stream=1",
            "stream=1&stdout=1&logs=1",
        ] {
            server.upgrade(&format!("{name}/attach?{flags}"), "", 400);
        }
        server.call("POST", &format!("{name}/attach?stream=1&stdout=1"), 400);
        match action {
            "fail" => {
                server.call("POST", &format!("{job}/start"), 500);
            }
            "cancel" => {
                server.call("DELETE", &job, 204);
            }
            _ => {
                server.call("POST", &format!("{job}/start"), 204);
            }
        }
        for waiter in &mut waiters {
            let status: Value = serde_json::from_reader(waiter).unwrap();
            assert_eq!(status["StatusCode"], expected);
        }
        server.call("GET", &format!("{job}/json"), 404);
        server.call("GET", &format!("{name}/json"), 404);
        let mut raw = Vec::new();
        output.read_to_end(&mut raw).unwrap();
        let expected = if action == "run" {
            b"out".to_vec()
        } else {
            vec![]
        };
        assert_eq!(demux(&raw), [expected, vec![]]);
    }
    // A removal waiter on a regular record lasts past process exit.
    let regular = server.launch(&["/bin/sh", "-ec", "exit 8"]);
    let removed = server.subscribe(&regular, "removed");
    assert_eq!(
        server.call("POST", &format!("{regular}/wait"), 200)["StatusCode"],
        8
    );
    server.upgrade(&format!("{regular}/attach?stream=1&stdout=1"), "", 409);
    server.call("DELETE", &regular, 204);
    let status: Value = serde_json::from_reader(removed).unwrap();
    assert_eq!(status["StatusCode"], 8);
    server.shutdown();
}

const LOG_PROBE: &str = r#"
    printf 'old\nready\n'
    while ! test -f /tmp/release; do sleep 0.01; done
    printf 'final\000\377'
    printf 'warning\n' >&2
"#;

fn log_probe(server: &Server) -> String {
    let job = server.launch(&["/bin/sh", "-ec", LOG_PROBE]);
    // Fence the snapshot before starting a follow with an initial tail.
    let deadline = Instant::now() + TIMEOUT;
    while server.logs(&job, "stdout=1", false)[0] != b"old\nready\n" {
        assert!(Instant::now() < deadline, "missing initial output");
        thread::sleep(Duration::from_millis(5));
    }
    job
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn live_logs_select_streams_across_rename_exit_and_removal() {
    let mut server = Server::with_demo("follow");
    let job = log_probe(&server);
    server.call("POST", &format!("{job}/rename?name=original"), 204);
    let mut out = server.follow("/containers/original", "stdout=true&tail=1");
    assert_eq!(demux(&read_chunk(&mut out)), [b"ready\n".to_vec(), vec![]]);
    let err = server.follow(&job, "stderr=1&tail=0");
    let both = server.follow(&job, "stdout=1&stderr=1&tail=0");
    drop(server.follow(&job, "stdout=1&tail=0"));
    server.call("POST", &format!("{job}/rename?name=changed"), 204);
    let release = server.exec_create(&job, json!({"Cmd":["/bin/touch", "/tmp/release"]}));
    read_reply(
        server.request("POST", &format!("{release}/start"), r#"{"Detach":true}"#),
        200,
    );
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        0
    );
    server.call("DELETE", &job, 204);
    let expected = [b"final\0\xff".to_vec(), b"warning\n".to_vec()];
    assert_eq!(finish_log(both), expected);
    assert_eq!(finish_log(out), [expected[0].clone(), vec![]]);
    assert_eq!(finish_log(err), [vec![], expected[1].clone()]);
    let job = server.launch(&["/bin/sleep", "30"]);
    let live = server.follow(&job, "stdout=1");
    server.call("DELETE", &format!("{job}?force=1"), 204);
    assert_eq!(finish_log(live), [Vec::<u8>::new(), vec![]]);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn output_larger_than_a_pipe_drains_without_a_log_client() {
    let mut server = Server::with_demo("overflow");
    for (redirect, stream) in [("", 0), (">&2", 1)] {
        let script = format!("head -c 1048576 /dev/zero {redirect} && echo end {redirect}");
        let job = server.launch(&["/bin/sh", "-c", &script]);
        let wait = server.request("POST", &format!("{job}/wait"), "");
        let extra = server.launch(&["/bin/true"]);
        assert_eq!(
            server.call("POST", &format!("{extra}/wait"), 200)["StatusCode"],
            0
        );
        assert_eq!(read_reply(wait, 200)["StatusCode"], 0);
        // Nothing is lost, although memory holds only a part of it.
        let data = server.history(&job, "stdout=1&stderr=1");
        assert_eq!(data[stream].len(), 1024 * 1024 + 4);
        assert!(data[stream].ends_with("end\n"));
        assert!(data[1 - stream].is_empty());
        assert_eq!(
            server.call("GET", &format!("{job}/json"), 200)["BoltLogsTruncated"],
            false
        );
    }
    server.shutdown();
}

fn read_live(child: &mut Child, mut bytes: &mut [u8]) {
    let stdout = child.stdout.as_mut().unwrap();
    let mut fd = libc::pollfd {
        fd: stdout.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while !bytes.is_empty() {
        // SAFETY: stdout owns the descriptor and fd is one writable poll entry.
        assert_eq!(
            unsafe { libc::poll(&mut fd, 1, TIMEOUT.as_millis() as i32) },
            1
        );
        let n = stdout.read(bytes).unwrap();
        assert_ne!(n, 0, "Docker closed stdout early");
        bytes = &mut bytes[n..];
    }
}

fn finish_live(mut child: Child) -> std::process::Output {
    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "Docker output stream did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    result
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, BOLT_TEST_DOCKER_CLI and Linux user namespaces"]
fn docker_client_monitoring() {
    let Some(executable) = env::var_os("BOLT_TEST_DOCKER_CLI") else {
        return;
    };
    let mut server = Server::with_demo("docker");
    let job = server.launch(&[
        "/bin/sh",
        "-c",
        "printf 'one\ntwo\n'; printf 'problem\n' >&2; exit 9",
    ]);
    let id = job.rsplit('/').next().unwrap();
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        9
    );
    let command = |args: &[&str]| docker_command(&server, args).unwrap();
    let docker = |args: &[&str]| {
        let output = command(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    assert_eq!(
        docker(&["ps", "-aq"]).stdout,
        format!("{}\n", &id[..12]).as_bytes()
    );
    assert_eq!(
        docker(&["inspect", "--format", "{{.State.ExitCode}}", &id[..12]]).stdout,
        b"9\n"
    );
    let output = docker(&["logs", id]);
    assert_eq!(output.stdout, b"one\ntwo\n");
    assert_eq!(output.stderr, b"problem\n");
    let detached = docker(&[
        "run",
        "-d",
        "--name",
        "bolt-ClientA_7",
        "--network",
        "none",
        "--pull",
        "never",
        "--read-only",
        "--env",
        "MESSAGE=done",
        "--workdir",
        "/tmp",
        "demo",
        "/bin/sh",
        "-ec",
        r#"test "$PWD" = /tmp && echo "$MESSAGE""#,
    ]);
    assert!(
        detached.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&detached.stderr)
    );
    let full_id = std::str::from_utf8(&detached.stdout).unwrap().trim();
    assert_eq!(full_id.len(), 64);
    assert_eq!(docker(&["wait", "bolt-ClientA_7"]).stdout, b"0\n");
    assert_eq!(
        docker(&[
            "ps",
            "-a",
            "--filter",
            "name=ClientA",
            "--filter",
            "status=exited",
            "--format",
            "{{.Names}}"
        ])
        .stdout,
        b"bolt-ClientA_7\n"
    );
    docker(&["rename", "bolt-ClientA_7", "bolt-done"]);
    assert_eq!(
        docker(&["inspect", "--format", "{{.Id}}", "bolt-done"]).stdout,
        detached.stdout
    );
    assert_eq!(
        docker(&["logs", "--tail", "1", "bolt-done"]).stdout,
        b"done\n"
    );
    docker(&["rm", "bolt-done"]);

    let foreground = command(&[
        "run",
        "--name",
        "foreground",
        "--pull",
        "never",
        "--network",
        "none",
        "demo",
        "/bin/sh",
        "-ec",
        "printf 'out'; printf 'err' >&2; exit 17",
    ])
    .output()
    .unwrap();
    assert_eq!(foreground.status.code(), Some(17), "{foreground:?}");
    assert_eq!(foreground.stdout, b"out");
    assert_eq!(foreground.stderr, b"err");
    docker(&["rm", "foreground"]);

    for _ in 0..2 {
        let auto = command(&[
            "run",
            "--rm",
            "--name",
            "foreground",
            "--pull",
            "never",
            "--network",
            "none",
            "demo",
            "/bin/sh",
            "-ec",
            "printf 'fast'; printf 'last' >&2; exit 7",
        ])
        .output()
        .unwrap();
        assert_eq!(auto.status.code(), Some(7), "{auto:?}");
        assert_eq!(auto.stdout, b"fast");
        assert_eq!(auto.stderr, b"last");
        server.call("GET", "/containers/foreground/json", 404);
    }
    let detached = docker(&[
        "run", "-d", "--rm", "--name", "foreground", "--pull", "never", "--network", "none",
        "demo", "/bin/sh", "-ec", "while ! test -f /tmp/release; do echo live; sleep 0.02; done; printf final; echo warning >&2",
    ]);
    let id = std::str::from_utf8(&detached.stdout).unwrap().trim();
    let mut observer = command(&["attach", "--no-stdin", id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut live = [0; 5];
    read_live(&mut observer, &mut live);
    assert_eq!(&live, b"live\n");
    docker(&["exec", "-d", id, "/bin/touch", "/tmp/release"]);
    let observed = finish_live(observer);
    assert!(observed.stdout.ends_with(b"final"));
    assert_eq!(observed.stderr, b"warning\n");
    server.call("GET", "/containers/foreground/json", 404);

    let probe = log_probe(&server);
    let id = probe.strip_prefix("/containers/").unwrap();
    let mut follower = command(&["logs", "--follow", "--tail", "1", id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The Docker CLI must actually receive data before the container exits.
    let mut ready = [0; 6];
    read_live(&mut follower, &mut ready);
    assert_eq!(&ready, b"ready\n");
    docker(&["exec", "-d", id, "/bin/touch", "/tmp/release"]);
    let result = finish_live(follower);
    assert_eq!(result.stdout, b"final\0\xff");
    assert_eq!(result.stderr, b"warning\n");
    docker(&["rm", id]);

    server.pull_configured(json!({
        "Entrypoint":["/bin/sh","-c"], "Cmd":["echo \"$MESSAGE:$PWD\""],
        "Env":["MESSAGE=image"], "WorkingDir":"/tmp"
    }));
    let image = docker(&[
        "image",
        "inspect",
        "--format",
        "{{json .Config.Cmd}}",
        "configured",
    ]);
    assert_eq!(
        serde_json::from_slice::<Value>(&image.stdout).unwrap(),
        json!(["echo \"$MESSAGE:$PWD\""])
    );
    for (options, expected) in [
        (vec!["configured"], "image:/tmp\n"),
        (vec!["configured", "echo override"], "override\n"),
        (vec!["--entrypoint", "/bin/echo", "configured"], "\n"),
        (
            vec!["--entrypoint", "", "configured", "/bin/echo", "clear"],
            "clear\n",
        ),
    ] {
        let mut args = vec!["run", "-d", "--network", "none", "--pull", "never"];
        args.extend(options);
        let detached = docker(&args);
        let id = std::str::from_utf8(&detached.stdout).unwrap().trim();
        assert_eq!(docker(&["wait", id]).stdout, b"0\n");
        assert_eq!(
            docker(&["logs", id]).stdout,
            expected.as_bytes(),
            "{args:?}"
        );
        docker(&["rm", id]);
    }
    let owner = server.launch(&["/bin/sleep", "60"]);
    let id = owner.strip_prefix("/containers/").unwrap();
    let probe = server.exec_create(&owner, json!({"Cmd":["/bin/true"]}));
    read_reply(
        server.request("POST", &format!("{probe}/start"), r#"{"Detach":true}"#),
        200,
    );
    assert_eq!(server.exec_wait(&probe)["ExitCode"], 0);
    let attached = docker(&[
        "exec",
        "-w",
        "/tmp",
        "-e",
        "MSG=live",
        &id[..12],
        "sh",
        "-ec",
        r#"echo "$MSG:$PWD"; echo warning >&2"#,
    ]);
    assert_eq!(attached.stdout, b"live:/tmp\n");
    assert_eq!(attached.stderr, b"warning\n");
    let detached = docker(&["exec", "-d", id, "sh", "-ec", "echo saved > /tmp/written"]);
    assert!(detached.stdout.is_empty() && detached.stderr.is_empty());
    let output = docker(&["exec", id, "sh", "-ec", "for i in 1 2 3 4 5; do if test -s /tmp/written; then cat /tmp/written; exit; fi; sleep 0.1; done; exit 1"]);
    assert_eq!(output.stdout, b"saved\n");
    let mut interactive = Command::new(&executable)
        .env_clear()
        .env("HOME", &server.base)
        .env("PATH", "/usr/bin:/bin")
        .arg("-H")
        .arg(format!("unix://{}", server.base.join("api.sock").display()))
        .args([
            "exec",
            "-i",
            id,
            "/bin/sh",
            "-ec",
            "cat; echo eof >&2; exit 19",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let binary = b"\0\xffhello\nbinary\x01\0";
    interactive.stdin.take().unwrap().write_all(binary).unwrap();
    let result = interactive.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(19), "{result:?}");
    assert_eq!(result.stdout, binary);
    assert_eq!(result.stderr, b"eof\n");
    docker(&["rm", "-f", id]);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn next_exit_subscribers_receive_headers_before_start_and_finish_on_cancel() {
    let mut server = Server::with_demo("next-exit");
    for (failed, expected) in [(false, 4), (true, 125)] {
        let job = server.create(&["/bin/sh", "-c", "exit 4"], json!({"NetworkMode":"none"}));
        let mut waiting = server.next_exit(&job);
        if failed {
            server.call("DELETE", &job, 204);
        } else {
            server.call("POST", &format!("{job}/start"), 204);
        }
        let mut payload = Vec::new();
        waiting.read_to_end(&mut payload).unwrap();
        let result: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(result["StatusCode"], expected);
        if !failed {
            server.call("POST", &format!("{job}/wait?condition=next-exit"), 409);
            server.call("DELETE", &job, 204);
        }
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn api_exec_ends_with_its_namespace_and_daemon() {
    let mut server = Server::with_demo("exec-teardown");
    let owner = server.launch(&[
        "/bin/sh",
        "-ec",
        "while ! test -e /tmp/exit; do sleep 0.05; done; exit 17",
    ]);
    let id = server.exec_create(
        &owner,
        json!({
            "Cmd":["/bin/sh","-ec","touch /tmp/exit; exec sleep 60"],
            "AttachStdout":true
        }),
    );
    let mut stream = server.exec_start(&id);
    assert_eq!(
        server.call("POST", &format!("{owner}/wait"), 200)["StatusCode"],
        17
    );
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    assert!(server.exec_wait(&id)["ExitCode"].as_i64().unwrap() > 0);
    server.call("DELETE", &owner, 204);
    // An attached exec must see EOF even when its owner's record and
    // exec metadata vanish in the same turn as the owner's exit.
    let owner = server.create(
        &[
            "/bin/sh",
            "-ec",
            "while ! test -e /tmp/exit; do sleep 0.01; done; exit 17",
        ],
        json!({"NetworkMode":"none","AutoRemove":true}),
    );
    let removed = server.subscribe(&owner, "removed");
    server.call("POST", &format!("{owner}/start"), 204);
    let id = server.exec_create(
        &owner,
        json!({"Cmd":["/bin/sh","-ec","touch /tmp/exit; exec sleep 60"],"AttachStdout":true}),
    );
    let mut stream = server.exec_start(&id);
    let status: Value = serde_json::from_reader(removed).unwrap();
    assert_eq!(status["StatusCode"], 17);
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    server.call("GET", &format!("{id}/json"), 404);
    for stop_daemon in [false, true] {
        let owner = server.launch(&["/bin/sleep", "60"]);
        let id = server.exec_create(
            &owner,
            json!({"Cmd":["/bin/sleep","60"],"AttachStdout":true}),
        );
        let mut stream = server.exec_start(&id);
        if stop_daemon {
            server.shutdown();
        } else {
            server.call("DELETE", &format!("{owner}?force=1"), 204);
            server.call("GET", &format!("{id}/json"), 404);
        }
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn api_exec_forwards_binary_input_and_output_concurrently() {
    let mut server = Server::with_demo("exec-stdio");
    let owner = server.launch(&["/bin/sleep", "60"]);
    // Emit more than a socket's worth of output before reading stdin. The
    // client writes independently, so both sides must keep draining output.
    let id = server.exec_create(
        &owner,
        json!({
            "Cmd":["/bin/sh", "-ec", "head -c 1048576 /dev/zero; cat; echo eof >&2"],
            "AttachStdin":true, "AttachStdout":true, "AttachStderr":true,
        }),
    );
    for body in ["{}", r#"{"Detach":true}"#] {
        read_reply(server.request("POST", &format!("{id}/start"), body), 400);
    }
    let mut stream = server.exec_start(&id);
    let mut writer = stream.try_clone().unwrap();
    let write = thread::spawn(move || {
        let binary = (0..=255u8).collect::<Vec<_>>().repeat(4096);
        writer.write_all(&binary).unwrap();
        writer.shutdown(std::net::Shutdown::Write).unwrap();
        binary
    });
    assert_eq!(
        server.call("GET", &format!("{owner}/json"), 200)["State"]["Running"],
        true
    );
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let [out, err] = demux(&raw);
    assert_eq!(out.len(), 2 * 1048576);
    assert!(out[..1048576].iter().all(|b| *b == 0));
    assert!(out[1048576..] == write.join().unwrap());
    assert_eq!(err, b"eof\n");
    assert_eq!(server.exec_wait(&id)["ExitCode"], 0);
    // No input or output from the command reaches the primary process.
    assert_eq!(
        server.logs(&owner, "stdout=1&stderr=1", false),
        [Vec::<u8>::new(), Vec::new()]
    );
    let abandoned = server.exec_create(
        &owner,
        json!({
            "Cmd":["/bin/sleep","60"],"AttachStdin":true, "AttachStdout":true
        }),
    );
    let mut blocked = server.exec_start(&abandoned);
    blocked.write_all(&vec![0; 64 * 1024]).unwrap();
    drop(blocked);
    assert!(server.exec_wait(&abandoned)["ExitCode"].as_i64().unwrap() > 0);
    server.call("DELETE", &format!("{owner}?force=1"), 204);
    server.shutdown();
}
