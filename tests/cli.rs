//! Docker-style `bolt` commands against a live `bolt serve`, created through
//! the API: BOLT_TEST_ROOTFS=/path/alpine.tgz cargo test --test cli -- --ignored
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::sleep,
    time::Duration,
};

struct Server {
    base: PathBuf,
    process: Option<Child>,
}

impl Server {
    fn new(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        Self {
            base,
            process: None,
        }
    }

    fn start(name: &str) -> Self {
        let mut server = Self::new(name);
        let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let out = server
            .command(&["import", "test:alpine"])
            .arg(rootfs)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let run = server.base.join("run");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&run)
            .unwrap();
        let socket = run.join("bolt.sock");
        let process = server
            .command(&["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        server.process = Some(process);
        for _ in 0..500 {
            if UnixStream::connect(&socket).is_ok() {
                return server;
            }
            sleep(Duration::from_millis(10));
        }
        panic!("the server did not start");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.args(args).env("BOLT_HOME", &self.base);
        command
    }

    fn bolt(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.bolt(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn create(&self, name: &str, command: &[&str]) {
        let body = json!({
            "Image": "test:alpine", "Cmd": command, "HostConfig": {"NetworkMode": "none"}
        })
        .to_string();
        let mut stream = UnixStream::connect(self.base.join("run/bolt.sock")).unwrap();
        write!(
            stream,
            "POST /v1.44/containers/create?name={name} HTTP/1.1\r\nHost: x\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 201"), "{reply}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            // SAFETY: the unreaped child owns this PID.
            unsafe { libc::kill(process.id() as i32, libc::SIGTERM) };
            let _ = process.wait();
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn manages_the_whole_life_of_a_container() {
    let server = Server::start("cli-life");
    server.create("web", &["/bin/sh", "-c", "exit 7"]);
    server.create("idle", &["/bin/sleep", "300"]);
    let status = |name| server.ok(&["inspect", "-f", "{{.State.Status}}", name]);
    assert_eq!(status("web").trim(), "created");

    assert_eq!(server.ok(&["start", "web", "idle"]), "web\nidle\n");
    assert_eq!(server.ok(&["wait", "web"]), "7\n");
    assert_eq!(status("idle").trim(), "running");
    let full: Value = serde_json::from_str(&server.ok(&["inspect", "web", "idle"])).unwrap();
    assert_eq!(full[0]["State"]["ExitCode"], 7);
    assert_eq!(full.as_array().unwrap().len(), 2);

    server.ok(&["rename", "web", "site"]);
    assert_eq!(status("site").trim(), "exited");
    let pid = || server.ok(&["inspect", "--format={{.State.Pid}}", "idle"]);
    let before = pid();
    assert_eq!(server.ok(&["restart", "-t", "0", "idle"]), "idle\n");
    assert_ne!(before, pid());

    // One bad name does not stop the others, and the status reports it.
    let out = server.bolt(&["kill", "-s", "KILL", "missing", "idle"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(out.stdout, b"idle\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing"));
    assert_eq!(server.ok(&["wait", "idle"]), "137\n");

    server.ok(&["start", "idle"]);
    assert_eq!(server.bolt(&["rm", "idle"]).status.code(), Some(1));
    assert_eq!(server.ok(&["rm", "-fv", "idle"]), "idle\n");
    let out = server.bolt(&["container", "prune"]);
    assert_eq!(out.status.code(), Some(125), "pruned without -f: {out:?}");
    assert_eq!(server.ok(&["container", "prune", "-f"]).lines().count(), 1);
    assert_eq!(server.ok(&["info", "-f", "{{.Containers}}"]), "0\n");
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn lists_networks_and_streams_events() {
    let server = Server::start("cli-net");
    let mut events = server
        .command(&[
            "events",
            "--since",
            "0",
            "--format",
            "{{.Action}} {{.Type}}",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    server.create("job", &["/bin/true"]);
    server.ok(&["start", "job"]);
    server.ok(&["wait", "job"]);
    let mut lines = BufReader::new(events.stdout.take().unwrap()).lines();
    for expected in ["create container", "start container", "die container"] {
        assert_eq!(lines.next().unwrap().unwrap(), expected);
    }
    events.kill().unwrap();
    events.wait().unwrap();

    assert!(server.ok(&["network", "ls"]).contains("NETWORK ID"));
    let args = [
        "network",
        "create",
        "--internal",
        "--label",
        "team=a",
        "back",
    ];
    let id = server.ok(&args);
    let listed = server.ok(&["network", "ls", "-q", "--filter", "label=team=a"]);
    assert_eq!(listed.trim(), &id[..12]);
    let driver = server.ok(&["network", "inspect", "-f", "{{.Driver}}", "back"]);
    assert_eq!(driver, "bridge\n");
    assert_eq!(server.ok(&["network", "rm", "back"]), "back\n");
    assert_eq!(
        server.bolt(&["network", "rm", "back"]).status.code(),
        Some(1)
    );
}

#[test]
fn explains_a_server_that_cannot_start_and_bad_usage() {
    let server = Server::new("cli-stopped");
    fs::write(server.base.join("containers"), "").unwrap();
    let out = server.bolt(&["info"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("the server did not start"));
    for args in [
        &["rm"][..],
        &["rm", "--all", "x"],
        &["rename", "x"],
        &["inspect", "-f", "{{range .}}", "x"],
        &["restart", "-t", "soon", "x"],
        &["network"],
        &["network", "connect", "a", "b"],
        &["container", "ls"],
        &["system", "prune"],
    ] {
        let out = server.bolt(args);
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
    }
}
